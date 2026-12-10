//! Connections with the host: virtio-net devices, a TCP/IP stack
//! (smoltcp) on each, and a bridge from each TCP connection to a
//! [`Stream`] in the [`Net`]. The program listening on a port accepts a
//! connection from the host like one from another program.
//!
//! Up to two cards ("links"):
//! - The network out (10.0.2.15, through gvproxy on the host, which xtask
//!   starts): outbound connections and DNS, only to declared
//!   destinations. Nothing comes in this way.
//! - The kernel's own address on a network only the host reaches (vmnet,
//!   through vmnet-helper), when xtask sets one up: incoming connections
//!   to the declared ports, at their own numbers. Nothing goes out through
//!   it (no route, no DNS). xtask names its MAC address and the address in
//!   fw_cfg (`opt/purebin/net`).
//!
//! The stack runs when the kernel polls the devices: after a card's
//! interrupt, after a program used a bridged connection, at the stack's
//! own deadlines (`poll_at`: retransmissions, delayed acknowledgements),
//! and whenever no thread can run.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{array, str};

use purebin_machine::subsystem::Subsystem;
use purebin_machine::virtio::{Hal, Slot};
use purebin_machine::{Errno, clock, kernel_args, subsystem, virtio};
use purebin_posix::fd;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::socket::{dns, tcp};
use smoltcp::time::Instant;
use smoltcp::wire::{
    DnsQueryType, EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address,
};
use virtio_drivers::device::net::{RxBuffer, VirtIONet};
use virtio_drivers::transport::DeviceType;
use virtio_drivers::transport::mmio::MmioTransport;

use super::{Addr, CAPACITY, Net, Stream};

/// The kernel's address on the network out, and its gateway.
const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
/// The DNS server on the network out: gvproxy's, at the gateway.
const DNS_IP: [u8; 4] = GATEWAY_IP;
/// Listening TCP sockets kept per port reachable from the host. Each
/// accepts one connection, and a browser opens several at once.
const SPARE_LISTENERS: usize = 8;
/// smoltcp's buffers per connection and direction.
const TCP_BUFFER: usize = 64 << 10;

/// Receive buffers in a card's queue. That's more than a full TCP window of
/// segments (`TCP_BUFFER` / MSS, ~45), so the window is never capped below
/// the buffer for fear of the queue overflowing (`max_burst_size`).
const QUEUE: usize = 64;
type Nic = VirtIONet<Hal, MmioTransport<'static>, QUEUE>;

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
        // smoltcp caps every TCP window at this many segments. One, as in
        // virtio-drivers' example, held each round trip to one or two
        // segments.
        caps.max_burst_size = Some(QUEUE);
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
/// connection in the [`Net`]. `bridge` is the host's end of the stream.
struct Conn {
    handle: SocketHandle,
    port: u16,
    bridge: Option<Stream>,
}

/// A network card with its stack and the TCP connections on it.
struct Link {
    device: NicDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    conns: Vec<Conn>,
    /// The kernel's address on it, and its card's MAC.
    ip: [u8; 4],
    mac: [u8; 6],
}

struct Inner {
    /// The network out: outbound connections and DNS.
    out: Option<Link>,
    /// The kernel's own address, for incoming connections only.
    own: Option<Link>,
    ports: Vec<u16>,
    /// Connections from the host so far, for the summary.
    accepted: usize,
    /// Outbound connections made so far, for the summary.
    outbound: usize,
    /// The DNS socket, and the queries in flight by index into
    /// `Net::outbound`.
    dns: Option<SocketHandle>,
    queries: Vec<(usize, dns::QueryHandle)>,
    next_local_port: u16,
}

/// The host network of a [`Net`].
pub(super) struct HostNet {
    net: &'static Net,
    inner: RefCell<Inner>,
}

fn now() -> Instant {
    Instant::from_micros((clock::uptime_ns() / 1000) as i64)
}

/// The kernel's own address and its card's MAC, if xtask set one up
/// (`opt/purebin/net`: `mac=..` and `address=a.b.c.d/prefix` lines).
fn own_address() -> Option<([u8; 6], [u8; 4], u8)> {
    let text = kernel_args::from_host(b"opt/purebin/net")?;
    let text = str::from_utf8(&text).ok()?;
    let (mut mac, mut addr) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("mac", m)) => {
                let mut out = [0u8; 6];
                let mut parts = m.split(':');
                for b in out.iter_mut() {
                    *b = u8::from_str_radix(parts.next()?, 16).ok()?;
                }
                mac = Some(out);
            }
            Some(("address", a)) => {
                let (ip, prefix) = a.split_once('/')?;
                addr = Some((ip.parse::<Ipv4Addr>().ok()?.octets(), prefix.parse().ok()?));
            }
            _ => {}
        }
    }
    let (ip, prefix) = addr?;
    Some((mac?, ip, prefix))
}

impl Link {
    /// The card in `slot` at `ip`/`prefix`, routed through `gateway` if any.
    fn new(slot: Slot, ip: [u8; 4], prefix: u8, gateway: Option<[u8; 4]>) -> Link {
        let nic: Nic =
            VirtIONet::new(slot.transport(), 2048).expect("virtio-net: device setup failed");
        let mac = nic.mac_address();
        let mut device = NicDevice(Rc::new(RefCell::new(nic)));
        let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        config.random_seed = 1;
        let mut iface = Interface::new(config, &mut device, now());
        iface.update_ip_addrs(|addrs| {
            let [a, b, c, d] = ip;
            let _ = addrs.push(IpCidr::new(IpAddress::v4(a, b, c, d), prefix));
        });
        match gateway {
            Some([a, b, c, d]) => {
                iface
                    .routes_mut()
                    .add_default_ipv4_route(Ipv4Address::new(a, b, c, d))
                    .expect("route table full");
            }
            // The kernel's own address: announce it with a gratuitous ARP,
            // as a machine joining a network does. vmnet-helper also learns
            // from the first packet where to send the host's packets.
            None => announce(&device, mac, ip),
        }
        Link {
            device,
            iface,
            sockets: SocketSet::new(Vec::new()),
            conns: Vec::new(),
            ip,
            mac,
        }
    }

    /// Opens listening sockets on `port` until [`SPARE_LISTENERS`] wait.
    fn keep_listening(&mut self, port: u16) {
        let listening = self
            .conns
            .iter()
            .filter(|c| {
                c.port == port
                    && c.bridge.is_none()
                    && self.sockets.get::<tcp::Socket<'_>>(c.handle).state() == tcp::State::Listen
            })
            .count();
        for _ in listening..SPARE_LISTENERS {
            let mut s = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
                tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
            );
            s.listen(port)
                .expect("listen on a port reachable from the host");
            // Acknowledge at once: the stack only runs when polled, and a
            // delayed ACK throttles the host's sending to the window per 10 ms.
            s.set_ack_delay(None);
            let handle = self.sockets.add(s);
            self.conns.push(Conn {
                handle,
                port,
                bridge: None,
            });
        }
    }

    /// Runs the stack, moves data between its connections and their
    /// streams, and hands new connections to listening programs in `net`.
    fn pump(&mut self, net: &Net, accepted: &mut usize) {
        self.iface.poll(now(), &mut self.device, &mut self.sockets);
        let mut buf = [0u8; 4096];
        for c in self.conns.iter_mut() {
            let sock = self.sockets.get_mut::<tcp::Socket<'_>>(c.handle);
            let state = sock.state();
            let Some(h) = &c.bridge else {
                // A new connection: hand it to the program listening on
                // the port, or refuse it (reset).
                if matches!(state, tcp::State::Established | tcp::State::CloseWait) {
                    let peer = match sock.remote_endpoint() {
                        Some(e) => match e.addr {
                            IpAddress::Ipv4(ip) => Addr {
                                ip: ip.octets(),
                                port: e.port,
                            },
                        },
                        None => Addr {
                            ip: GATEWAY_IP,
                            port: 0,
                        },
                    };
                    match net.port(c.port).filter(|p| p.listening.get()) {
                        Some(listener) => {
                            let (host_end, mut program_end) = Stream::pair(
                                peer,
                                Addr {
                                    ip: self.ip,
                                    port: c.port,
                                },
                            );
                            program_end.host = true;
                            program_end.kernel = true;
                            listener
                                .queue
                                .borrow_mut()
                                .push_back((program_end, peer, None));
                            fd::readiness_changed();
                            c.bridge = Some(host_end);
                            *accepted += 1;
                        }
                        None => sock.abort(),
                    }
                }
                continue;
            };
            // From the host to the program, or dropped if it stopped reading.
            while sock.can_recv() {
                let room = if h.send.reading.get() {
                    CAPACITY - h.send.buf.borrow().len()
                } else {
                    buf.len()
                };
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
                }
            }
            let remote_closed = matches!(
                state,
                tcp::State::CloseWait
                    | tcp::State::LastAck
                    | tcp::State::Closing
                    | tcp::State::TimeWait
                    | tcp::State::Closed
            );
            if remote_closed && !sock.can_recv() && h.send.writing.get() {
                h.shutdown_write(); // the other side closed: end of file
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
            }
            if !h.recv.writing.get() && h.recv.buf.borrow().is_empty() && sock.may_send() {
                sock.close(); // the program closed its side
            }
            if matches!(state, tcp::State::Closed | tcp::State::TimeWait) {
                c.bridge = None; // done: the program sees end of file
            }
        }
        // Sockets whose connection ended (or was refused) go away.
        let sockets = &mut self.sockets;
        self.conns.retain(|c| {
            let ended = c.bridge.is_none()
                && matches!(
                    sockets.get::<tcp::Socket<'_>>(c.handle).state(),
                    tcp::State::Closed | tcp::State::TimeWait
                );
            if ended {
                sockets.remove(c.handle);
            }
            !ended
        });
    }
}

/// Sends a gratuitous ARP for `ip` at `mac`: an ARP request for its own
/// address, to everyone.
fn announce(device: &NicDevice, mac: [u8; 6], ip: [u8; 4]) {
    arp_request(device, mac, ip, ip);
}

/// Sends an ARP request from `ip` at `mac`: asks everyone on the card's
/// network who has `target`.
fn arp_request(device: &NicDevice, mac: [u8; 6], ip: [u8; 4], target: [u8; 4]) {
    let mut frame = [0u8; 42];
    frame[0..6].copy_from_slice(&[0xff; 6]); // to everyone
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x08, 0x06]); // ARP
    frame[14..22].copy_from_slice(&[0, 1, 0x08, 0x00, 6, 4, 0, 1]); // Ethernet, IPv4, request
    frame[22..28].copy_from_slice(&mac);
    frame[28..32].copy_from_slice(&ip);
    frame[38..42].copy_from_slice(&target);
    let mut nic = device.0.borrow_mut();
    let mut buf = nic.new_tx_buffer(frame.len());
    buf.packet_mut().copy_from_slice(&frame);
    let _ = nic.send(buf);
}

impl HostNet {
    /// Sets up the network cards, for one `Net` per kernel. Panics if QEMU
    /// has none: xtask adds them for `host_port!` and `outbound!`.
    pub(super) fn new(net: &'static Net) -> &'static HostNet {
        // The cards: two `Net`s on them would take each other's packets.
        static TAKEN: AtomicBool = AtomicBool::new(false);
        assert!(
            !TAKEN.swap(true, Ordering::Relaxed),
            "a second purebin_net::Net reaches the host: use one Net for every outbound destination and port reachable from the host"
        );
        let own_address = own_address();
        let (mut out, mut own) = (None, None);
        for slot in virtio::devices(DeviceType::Network) {
            let mac: [u8; 6] = array::from_fn(|i| slot.config(i));
            match own_address {
                Some((own_mac, ip, prefix)) if mac == own_mac && own.is_none() => {
                    // No route: nothing goes out this way.
                    own = Some(Link::new(slot, ip, prefix, None));
                }
                _ if out.is_none() => out = Some(Link::new(slot, GUEST_IP, 24, Some(GATEWAY_IP))),
                _ => {}
            }
        }
        assert!(
            out.is_some() || own.is_some(),
            "no network device: ports reachable from the host and outbound destinations need the kernel started by xtask"
        );
        if let Some((_, [a, b, c, d], _)) = own_address {
            assert!(
                own.is_some(),
                "network: xtask named a card for {a}.{b}.{c}.{d}, but there is none with its MAC address"
            );
            purebin_machine::klog!("network: reachable from the host at {a}.{b}.{c}.{d}");
        }
        let host: &'static HostNet = Box::leak(Box::new(HostNet {
            net,
            inner: RefCell::new(Inner {
                out,
                own,
                ports: Vec::new(),
                accepted: 0,
                outbound: 0,
                dns: None,
                queries: Vec::new(),
                next_local_port: 49152,
            }),
        }));
        subsystem::register_subsystem(host);
        host
    }

    /// Opens a connection to `to`, outside the VM, through the network out.
    /// Returns the program's end of a stream; data written before the
    /// connection is established waits in the stream.
    pub(super) fn connect(&self, to: Addr) -> Result<Stream, Errno> {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        let port = inner.next_local_port;
        let Some(link) = inner.out.as_mut() else {
            return Err(Errno::ENETUNREACH);
        };
        inner.next_local_port = if port == 65535 { 49152 } else { port + 1 };
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        );
        s.set_ack_delay(None);
        let [a, b, c, d] = to.ip;
        s.connect(
            link.iface.context(),
            (IpAddress::v4(a, b, c, d), to.port),
            port,
        )
        .map_err(|_| Errno::EINVAL)?;
        // A destination on the card's own network (the host's 10.0.2.100)
        // is found by ARP, and smoltcp asks at most once a second for the
        // whole card. Having just asked for the gateway, for DNS, it would
        // hold the connection a second. So ask at once; smoltcp learns the
        // answer and sends the SYN at its next poll.
        if link
            .iface
            .ip_addrs()
            .iter()
            .any(|cidr| cidr.contains_addr(&IpAddress::v4(a, b, c, d)))
        {
            arp_request(&link.device, link.mac, link.ip, to.ip);
        }
        let handle = link.sockets.add(s);
        let (mut program_end, host_end) = Stream::pair(Addr { ip: link.ip, port }, to);
        program_end.host = true;
        program_end.kernel = true;
        link.conns.push(Conn {
            handle,
            port,
            bridge: Some(host_end),
        });
        inner.outbound += 1;
        Ok(program_end)
    }

    /// Starts DNS queries on the network out for allowed hosts not resolved
    /// yet, and takes the answers that came.
    fn resolve(&self, inner: &mut Inner) {
        let mut out = self.net.outbound.borrow_mut();
        if out.iter().all(|o| o.ips.is_some()) {
            return;
        }
        let Some(link) = inner.out.as_mut() else {
            for o in out.iter_mut().filter(|o| o.ips.is_none()) {
                purebin_machine::klog!(
                    "network: {} can't be reached: no network for outbound connections",
                    o.host
                );
                o.ips = Some(Vec::new());
            }
            return;
        };
        let dns_handle = *inner.dns.get_or_insert_with(|| {
            let [a, b, c, d] = DNS_IP;
            link.sockets
                .add(dns::Socket::new(&[IpAddress::v4(a, b, c, d)], Vec::new()))
        });
        for (i, o) in out.iter().enumerate() {
            if o.ips.is_none() && !inner.queries.iter().any(|(q, _)| *q == i) {
                let sock = link.sockets.get_mut::<dns::Socket<'_>>(dns_handle);
                if let Ok(q) = sock.start_query(link.iface.context(), o.host, DnsQueryType::A) {
                    inner.queries.push((i, q));
                }
            }
        }
        let sockets = &mut link.sockets;
        inner.queries.retain(|&(i, q)| {
            match sockets
                .get_mut::<dns::Socket<'_>>(dns_handle)
                .get_query_result(q)
            {
                Err(dns::GetQueryResultError::Pending) => true,
                result => {
                    let ips: Vec<[u8; 4]> = result
                        .into_iter()
                        .flatten()
                        .map(|a| match a {
                            IpAddress::Ipv4(ip) => ip.octets(),
                        })
                        .collect();
                    match ips.first() {
                        Some(ip) => purebin_machine::klog!(
                            "network: {} is {}",
                            out[i].host,
                            Ipv4Addr::from(*ip)
                        ),
                        None => purebin_machine::klog!("network: {} didn't resolve", out[i].host),
                    }
                    out[i].ips = Some(ips);
                    false
                }
            }
        });
    }

    /// Accepts connections to `port` from the host.
    pub(super) fn add_port(&self, port: u16) {
        let mut inner = self.inner.borrow_mut();
        let Some(link) = inner.own.as_mut() else {
            panic!(
                "port {port} reachable from the host: the kernel has no address of its own (xtask sets one up with vmnet-helper)"
            );
        };
        link.keep_listening(port);
        if !inner.ports.contains(&port) {
            inner.ports.push(port);
        }
    }
}

impl Subsystem for HostNet {
    fn poll(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        if let Some(link) = inner.out.as_mut() {
            link.pump(self.net, &mut inner.accepted);
        }
        if let Some(link) = inner.own.as_mut() {
            link.pump(self.net, &mut inner.accepted);
        }
        self.resolve(inner);
        // Keep enough listening, then send what the bridges queued.
        let ports = inner.ports.clone();
        if let Some(link) = inner.own.as_mut() {
            for port in ports {
                link.keep_listening(port);
            }
        }
        for link in [inner.out.as_mut(), inner.own.as_mut()]
            .into_iter()
            .flatten()
        {
            link.iface.poll(now(), &mut link.device, &mut link.sockets);
        }
        // What came wakes the programs reading it (their streams'
        // readiness), and the kernel's own ends (the action cache's, a
        // mirror's) are read by their subsystems' polls after this one:
        // nothing here for the subsystems' idle work, so a packet for a
        // program isn't a step of the graph.
        false
    }

    /// The stacks' own next deadline.
    fn poll_at(&self) -> Option<u64> {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        [inner.out.as_mut(), inner.own.as_mut()]
            .into_iter()
            .flatten()
            .filter_map(|link| link.iface.poll_at(now(), &link.sockets))
            .map(|at| at.total_micros().max(0) as u64 * 1000)
            .min()
    }

    fn keeps_alive(&self) -> bool {
        // Connections may come to the ports reachable from the host. A
        // program waiting on an open connection says so itself
        // (`Ctx::block_for_host`).
        !self.inner.borrow().ports.is_empty()
    }

    fn summary(&self) {
        let inner = self.inner.borrow();
        let to = match &inner.own {
            Some(l) => alloc::format!(" to {}", Ipv4Addr::from(l.ip)),
            None => String::new(),
        };
        purebin_machine::klog!(
            "  host network: {} connections{to} (ports {:?}), {} made outbound",
            inner.accepted,
            inner.ports,
            inner.outbound
        );
    }
}
