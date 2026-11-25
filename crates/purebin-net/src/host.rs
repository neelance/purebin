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
use smoltcp::socket::{dns, tcp};
use smoltcp::time::Instant;
use smoltcp::wire::{DnsQueryType, EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};
use virtio_drivers::device::net::{RxBuffer, VirtIONet};
use virtio_drivers::transport::DeviceType;
use virtio_drivers::transport::mmio::MmioTransport;

use super::{Addr, CAPACITY, Net, Stream};
use purebin::kernel::Subsystem;

/// The guest's address on QEMU's user-mode network, and its gateway.
const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
/// QEMU's DNS forwarder on the user-mode network.
const DNS_IP: [u8; 4] = [10, 0, 2, 3];
/// Listening TCP sockets kept per forwarded port (each accepts one
/// connection; a browser opens several at once).
const SPARE_LISTENERS: usize = 8;
/// smoltcp's buffers per connection and direction.
const TCP_BUFFER: usize = 64 << 10;

type Nic = VirtIONet<purebin::virtio::Hal, MmioTransport<'static>, 16>;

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
    /// Outbound connections made so far, for the summary.
    outbound: usize,
    /// The DNS socket and queries in flight (index into `Net::outbound`).
    dns: Option<SocketHandle>,
    queries: Vec<(usize, dns::QueryHandle)>,
    next_local_port: u16,
}

/// The host network of a [`Net`] (see the [module docs](self)).
pub(super) struct HostNet {
    net: &'static Net,
    inner: RefCell<Inner>,
}

fn now() -> Instant {
    Instant::from_micros((purebin_posix::time::uptime_ns() / 1000) as i64)
}

impl HostNet {
    /// Sets up the network card (for one `Net` per kernel). Panics if QEMU has none (the kernel
    /// wasn't started by xtask, which adds it for `host_port!`).
    pub(super) fn new(net: &'static Net) -> &'static HostNet {
        // The one network card: two `Net`s on it would take each other's packets.
        static TAKEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        assert!(!TAKEN.swap(true, core::sync::atomic::Ordering::Relaxed), "a second purebin_net::Net reaches the host: use one Net for every outbound destination and forwarded port");
        let transport = purebin::virtio::devices(DeviceType::Network)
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
            inner: RefCell::new(Inner { device, iface, sockets: SocketSet::new(Vec::new()), conns: Vec::new(), ports: Vec::new(), forwarded: 0, outbound: 0, dns: None, queries: Vec::new(), next_local_port: 49152 }),
        }));
        purebin::kernel::register_subsystem(host);
        host
    }

    /// Opens a connection to `to` (outside the VM): the program's end of a
    /// stream; data written before it's established waits in the stream.
    pub(super) fn connect(&self, to: Addr) -> Result<Stream, purebin::Errno> {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        let port = inner.next_local_port;
        inner.next_local_port = if port == 65535 { 49152 } else { port + 1 };
        let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; TCP_BUFFER]), tcp::SocketBuffer::new(vec![0; TCP_BUFFER]));
        s.set_ack_delay(None);
        let [a, b, c, d] = to.ip;
        s.connect(inner.iface.context(), (IpAddress::v4(a, b, c, d), to.port), port).map_err(|_| purebin::Errno::EINVAL)?;
        let handle = inner.sockets.add(s);
        let (mut program_end, host_end) = Stream::pair(Addr { ip: GUEST_IP, port }, to);
        program_end.host = true;
        inner.conns.push(Conn { handle, port, bridge: Some(host_end) });
        inner.outbound += 1;
        Ok(program_end)
    }

    /// Starts DNS queries for allowed hosts not resolved yet, and takes
    /// the answers that came.
    fn resolve(&self, inner: &mut Inner) {
        let mut out = self.net.outbound.borrow_mut();
        if out.iter().all(|o| o.ips.is_some()) {
            return;
        }
        let dns_handle = *inner.dns.get_or_insert_with(|| {
            let [a, b, c, d] = DNS_IP;
            inner.sockets.add(dns::Socket::new(&[IpAddress::v4(a, b, c, d)], Vec::new()))
        });
        for (i, o) in out.iter().enumerate() {
            if o.ips.is_none() && !inner.queries.iter().any(|(q, _)| *q == i) {
                let sock = inner.sockets.get_mut::<dns::Socket>(dns_handle);
                if let Ok(q) = sock.start_query(inner.iface.context(), o.host, DnsQueryType::A) {
                    inner.queries.push((i, q));
                }
            }
        }
        let sockets = &mut inner.sockets;
        inner.queries.retain(|&(i, q)| match sockets.get_mut::<dns::Socket>(dns_handle).get_query_result(q) {
            Err(dns::GetQueryResultError::Pending) => true,
            result => {
                let ips: Vec<[u8; 4]> = result.into_iter().flatten().map(|a| match a { IpAddress::Ipv4(ip) => ip.octets() }).collect();
                match ips.first() {
                    Some(ip) => purebin::klog!("network: {} is {}.{}.{}.{}", out[i].host, ip[0], ip[1], ip[2], ip[3]),
                    None => purebin::klog!("network: {} didn't resolve", out[i].host),
                }
                out[i].ips = Some(ips);
                false
            }
        });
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
        self.resolve(inner);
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
                            let (host_end, mut program_end) = Stream::pair(peer, Addr { ip: GUEST_IP, port: c.port });
                            program_end.host = true;
                            listener.queue.borrow_mut().push_back((program_end, peer));
                            purebin_posix::fd::readiness_changed();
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
            let remote_closed = matches!(state, tcp::State::CloseWait | tcp::State::LastAck | tcp::State::Closing | tcp::State::TimeWait | tcp::State::Closed);
            if remote_closed && !sock.can_recv() && h.send.writing.get() {
                h.shutdown_write(); // the other side closed: end of file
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
        // Connections may come to forwarded ports. (A program waiting on
        // an open connection says so itself: `Ctx::block_for_host`.)
        !self.inner.borrow().ports.is_empty()
    }

    fn summary(&self) {
        let inner = self.inner.borrow();
        purebin::klog!("  host network: {} connections forwarded from 127.0.0.1 (ports {:?}), {} made outbound", inner.forwarded, inner.ports, inner.outbound);
    }
}
