//! Connections from the host: a virtio-net device (QEMU's user-mode
//! network, which forwards `127.0.0.1:<port>` on the host into the guest
//! and lets nothing out), a TCP/IP stack (smoltcp) at 10.0.2.15, and a
//! bridge from each accepted TCP connection to a [`Stream`] in the
//! [`Net`]: the program listening on that port accepts it like a
//! connection from another program.
//!
//! The stack runs only when the kernel polls devices (no interrupts):
//! whenever no thread can run, and continually while the CPU waits.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};
use virtio_drivers::device::net::{RxBuffer, VirtIONet};
use virtio_drivers::transport::DeviceType;
use virtio_drivers::transport::mmio::MmioTransport;

use super::{Addr, CAPACITY, Net, Stream};
use crate::kernel::Subsystem;

/// The guest's address on QEMU's user-mode network, and its gateway.
const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
/// Listening TCP sockets kept per forwarded port (each accepts one
/// connection; a browser opens several at once).
const SPARE_LISTENERS: usize = 8;
/// smoltcp's buffers per connection and direction.
const TCP_BUFFER: usize = 64 << 10;

type Nic = VirtIONet<crate::virtio::Hal, MmioTransport<'static>, 16>;

/// The network card as a smoltcp device.
struct NicDevice(Rc<RefCell<Nic>>);

struct Rx(Rc<RefCell<Nic>>, RxBuffer);
struct Tx(Rc<RefCell<Nic>>);

impl Device for NicDevice {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx;

    fn receive(&mut self, _now: Instant) -> Option<(Rx, Tx)> {
        let buf = self.0.borrow_mut().receive().ok()?;
        Some((Rx(self.0.clone(), buf), Tx(self.0.clone())))
    }

    fn transmit(&mut self, _now: Instant) -> Option<Tx> {
        self.0.borrow().can_send().then(|| Tx(self.0.clone()))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps.max_burst_size = Some(1);
        caps
    }
}

impl smoltcp::phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        let r = f(self.1.packet());
        let _ = self.0.borrow_mut().recycle_rx_buffer(self.1);
        r
    }
}

impl smoltcp::phy::TxToken for Tx {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut nic = self.0.borrow_mut();
        let mut buf = nic.new_tx_buffer(len);
        let r = f(buf.packet_mut());
        let _ = nic.send(buf);
        r
    }
}

/// A TCP socket of the stack: listening on `port`, or bridged to a
/// connection in the [`Net`] (`bridge`: the host's end of the stream).
struct Conn {
    handle: SocketHandle,
    port: u16,
    bridge: Option<Stream>,
}

struct Inner {
    device: NicDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    conns: Vec<Conn>,
    ports: Vec<u16>,
    /// Connections forwarded so far, for the summary.
    forwarded: usize,
}

/// The host network of a [`Net`] (see the [module docs](self)).
pub(super) struct HostNet {
    net: &'static Net,
    inner: RefCell<Inner>,
}

fn now() -> Instant {
    Instant::from_micros((crate::sys::time::uptime_ns() / 1000) as i64)
}

impl HostNet {
    /// Sets up the network card. Panics if QEMU has none (the kernel
    /// wasn't started by xtask, which adds it for `host_port!`).
    pub(super) fn new(net: &'static Net) -> &'static HostNet {
        let transport = crate::virtio::devices(DeviceType::Network)
            .next()
            .expect("no network device: forwarded ports need the kernel started by xtask")
            .transport();
        let nic: Nic = VirtIONet::new(transport, 2048).expect("virtio-net: device setup failed");
        let mac = nic.mac_address();
        let mut device = NicDevice(Rc::new(RefCell::new(nic)));
        let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        config.random_seed = 1;
        let mut iface = Interface::new(config, &mut device, now());
        iface.update_ip_addrs(|addrs| {
            let [a, b, c, d] = GUEST_IP;
            let _ = addrs.push(IpCidr::new(IpAddress::v4(a, b, c, d), 24));
        });
        let [a, b, c, d] = GATEWAY_IP;
        iface.routes_mut().add_default_ipv4_route(Ipv4Address::new(a, b, c, d)).expect("route table full");
        let host: &'static HostNet = Box::leak(Box::new(HostNet {
            net,
            inner: RefCell::new(Inner { device, iface, sockets: SocketSet::new(Vec::new()), conns: Vec::new(), ports: Vec::new(), forwarded: 0 }),
        }));
        crate::kernel::register_subsystem(host);
        host
    }

    /// Accepts connections to `port` from the host.
    pub(super) fn add_port(&self, port: u16) {
        let mut inner = self.inner.borrow_mut();
        if !inner.ports.contains(&port) {
            inner.ports.push(port);
            inner.keep_listening(port);
        }
    }
}

impl Inner {
    /// Opens listening sockets on `port` until [`SPARE_LISTENERS`] wait.
    fn keep_listening(&mut self, port: u16) {
        let listening = self
            .conns
            .iter()
            .filter(|c| c.port == port && c.bridge.is_none() && self.sockets.get::<tcp::Socket>(c.handle).state() == tcp::State::Listen)
            .count();
        for _ in listening..SPARE_LISTENERS {
            let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; TCP_BUFFER]), tcp::SocketBuffer::new(vec![0; TCP_BUFFER]));
            s.listen(port).expect("listen on a forwarded port");
            // Acknowledge at once: the stack only runs when polled, and a
            // delayed ACK throttles the host's sending to the window per 10 ms.
            s.set_ack_delay(None);
            let handle = self.sockets.add(s);
            self.conns.push(Conn { handle, port, bridge: None });
        }
    }
}

impl Subsystem for HostNet {
    fn poll(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        inner.iface.poll(now(), &mut inner.device, &mut inner.sockets);
        let mut woke = false;
        let mut buf = [0u8; 4096];
        for c in inner.conns.iter_mut() {
            let sock = inner.sockets.get_mut::<tcp::Socket>(c.handle);
            let state = sock.state();
            let Some(h) = &c.bridge else {
                // A new connection: hand it to the program listening on
                // the port, or refuse it (reset).
                if matches!(state, tcp::State::Established | tcp::State::CloseWait) {
                    let peer = match sock.remote_endpoint() {
                        Some(e) => match e.addr {
                            IpAddress::Ipv4(ip) => Addr { ip: ip.octets(), port: e.port },
                        },
                        None => Addr { ip: GATEWAY_IP, port: 0 },
                    };
                    match self.net.port(c.port).filter(|p| p.listening.get()) {
                        Some(listener) => {
                            let (host_end, program_end) = Stream::pair(peer, Addr { ip: GUEST_IP, port: c.port });
                            listener.queue.borrow_mut().push_back((program_end, peer));
                            crate::thread::wake(listener.key(), usize::MAX);
                            crate::thread::wake(crate::sys::fd::ready_key(), usize::MAX);
                            c.bridge = Some(host_end);
                            inner.forwarded += 1;
                            woke = true;
                        }
                        None => sock.abort(),
                    }
                }
                continue;
            };
            // From the host to the program (or dropped, if it stopped reading).
            while sock.can_recv() {
                let room = if h.send.reading.get() { CAPACITY - h.send.buf.borrow().len() } else { buf.len() };
                if room == 0 {
                    break;
                }
                let n = sock.recv_slice(&mut buf[..room.min(4096)]).unwrap_or(0);
                if n == 0 {
                    break;
                }
                if h.send.reading.get() {
                    h.send.buf.borrow_mut().extend(&buf[..n]);
                    h.send.changed();
                    woke = true;
                }
            }
            if !sock.may_recv() && h.send.writing.get() {
                h.shutdown_write(); // the host closed its side: end of file
                woke = true;
            }
            // From the program to the host.
            while sock.can_send() && !h.recv.buf.borrow().is_empty() {
                let mut q = h.recv.buf.borrow_mut();
                let n = sock.send_slice(q.as_slices().0).unwrap_or(0);
                if n == 0 {
                    break;
                }
                q.drain(..n);
                drop(q);
                h.recv.changed(); // room for the program's writes
                woke = true;
            }
            if !h.recv.writing.get() && h.recv.buf.borrow().is_empty() && sock.may_send() {
                sock.close(); // the program closed its side
            }
            if matches!(state, tcp::State::Closed | tcp::State::TimeWait) {
                c.bridge = None; // done: the program sees end of file
                woke = true;
            }
        }
        // Sockets whose connection ended (or was refused) go away; keep
        // enough listening.
        let sockets = &mut inner.sockets;
        inner.conns.retain(|c| {
            let ended = c.bridge.is_none() && matches!(sockets.get::<tcp::Socket>(c.handle).state(), tcp::State::Closed | tcp::State::TimeWait);
            if ended {
                sockets.remove(c.handle);
            }
            !ended
        });
        for port in inner.ports.clone() {
            inner.keep_listening(port);
        }
        // Send what the bridge queued.
        inner.iface.poll(now(), &mut inner.device, &mut inner.sockets);
        woke
    }

    fn keeps_alive(&self) -> bool {
        true // connections may come
    }

    fn summary(&self) {
        let inner = self.inner.borrow();
        crate::klog!("  host network: {} connections forwarded from 127.0.0.1 (ports {:?})", inner.forwarded, inner.ports);
    }
}
