//! TCP sockets between programs in the kernel (IPv4, loopback): a
//! [`Net`] is a network namespace (its ports), [`Sockets`] binds the
//! socket syscalls to it and to one program's descriptor table.
//!
//! ```ignore
//! let net = sys::net::Net::new();
//! let sockets = sys::net::Sockets::new(net, fds);   // one per program
//! sockets.register(p);                              // all socket syscalls
//! p.syscall(nr::READ, fds.read());                  // data goes through the descriptors
//! ```
//!
//! or only some of them:
//!
//! ```ignore
//! p.syscall(nr::SOCKET, sockets.socket());
//! p.syscall(nr::CONNECT, sockets.connect());
//! ```
//!
//! No TCP/IP is involved: connecting to a port something listens on (in
//! the same `Net`) makes a pair of byte streams, one per direction, and
//! returns at once; the listener's `accept4` takes the other end. A
//! socket is an open file like a pipe: `read`/`write` (and `readv`,
//! `writev`), `epoll`, `fcntl(O_NONBLOCK)`, `close` work through
//! [`Fds`](crate::sys::fd::Fds). Addresses: `127.0.0.0/8` and `0.0.0.0`
//! are local (anything else: `EADDRNOTAVAIL` for `bind`, `ENETUNREACH` for
//! `connect`); ports are per `Net`, whichever local address was bound.
//! Connecting to a port nobody listens on is `ECONNREFUSED`, binding a
//! port in use `EADDRINUSE`; port 0 (or `listen`/`connect` without `bind`)
//! picks a free port from 32768 up. Closing a socket closes both
//! directions: the peer reads end of file, its writes fail with `EPIPE`.
//!
//! Connections from the host: `net.forward_from_host(purebin::host_port!(8080))`
//! makes `127.0.0.1:8080` on the host reach port 8080 of this `Net`
//! (through QEMU's user-mode network, a virtio-net device and a TCP/IP
//! stack in the kernel: see [`host`]). The declaration goes into the
//! kernel image (`.purebin_host_ports`); xtask reads it and adds the
//! network device with that port forwarded, bound to the host's loopback
//! only. The guest can't reach the host or anything else: there are no
//! outgoing connections. A program accepts a host connection like one
//! from another program (its peer is 10.0.2.2, the forwarding gateway).
//!
//! Shortcuts: `AF_INET`/`SOCK_STREAM` only (`AF_INET6`, `AF_UNIX`,
//! netlink: `EAFNOSUPPORT`; datagrams UNSUPPORTED); socket options are
//! stored and read back but change nothing; a closed connection never
//! resets (`ECONNRESET`); the accept queue has no limit (the backlog is
//! ignored); a blocking write that only partly fits returns a short count
//! (as for pipes); `SIGPIPE` isn't delivered.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use crate::args::{FdNum, UserPtr};
use crate::handler;
use crate::sys::fd::{EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, OpenFile, Stat, ready_key};
use crate::syscall::{Ctx, Errno, HandlerFn};
use crate::thread::OnWake;

/// Bytes a connection buffers per direction before writers block.
pub const CAPACITY: usize = 256 << 10;

const AF_INET: u16 = 2;
const SOCK_STREAM: u32 = 1;
const SOCK_NONBLOCK: u32 = O_NONBLOCK;
const SOCK_CLOEXEC: u32 = O_CLOEXEC;
const S_IFSOCK: u32 = 0o140000;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLHUP: u32 = 0x10;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_NOSIGNAL: u32 = 0x4000;
const SOL_SOCKET: u32 = 1;
const SO_TYPE: u32 = 3;
const SO_ERROR: u32 = 4;
const SO_ACCEPTCONN: u32 = 30;
const IPPROTO_TCP: u32 = 6;

const EPIPE: Errno = Errno(32);
const ENOTSOCK: Errno = Errno(88);
const ENOPROTOOPT: Errno = Errno(92);
const EPROTONOSUPPORT: Errno = Errno(93);
const EADDRINUSE: Errno = Errno(98);
const EADDRNOTAVAIL: Errno = Errno(99);
const ENETUNREACH: Errno = Errno(101);
const EISCONN: Errno = Errno(106);
const ENOTCONN: Errno = Errno(107);
const ECONNREFUSED: Errno = Errno(111);

/// An IPv4 address and port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Addr {
    ip: [u8; 4],
    port: u16,
}

impl Addr {
    const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

    /// From a `sockaddr_in` (family, port and address in network order).
    fn parse(b: &[u8]) -> Result<Addr, Errno> {
        if b.len() < 2 {
            return Err(Errno::EINVAL);
        }
        if u16::from_le_bytes([b[0], b[1]]) != AF_INET {
            return Err(Errno::EAFNOSUPPORT);
        }
        if b.len() < 16 {
            return Err(Errno::EINVAL);
        }
        Ok(Addr { ip: [b[4], b[5], b[6], b[7]], port: u16::from_be_bytes([b[2], b[3]]) })
    }

    fn sockaddr(self) -> [u8; 16] {
        let mut s = [0; 16];
        s[..2].copy_from_slice(&AF_INET.to_le_bytes());
        s[2..4].copy_from_slice(&self.port.to_be_bytes());
        s[4..8].copy_from_slice(&self.ip);
        s
    }

    fn is_local(self) -> bool {
        self.ip[0] == 127 || self.ip == [0; 4]
    }
}

mod host;

/// A port forwarded from the host, declared by [`host_port!`](crate::host_port):
/// the record xtask finds in the kernel image.
#[repr(C)]
pub struct HostPort {
    port: u16,
    _pad: [u8; 6],
}

impl HostPort {
    /// The record for `port` (the same number on the host's loopback and here).
    pub const fn new(port: u16) -> HostPort {
        assert!(port != 0, "host_port!: port 0");
        HostPort { port, _pad: [0; 6] }
    }
}

/// Declares a port forwarded from the host for
/// [`Net::forward_from_host`](crate::sys::net::Net::forward_from_host):
/// `host_port!(8080)` makes `127.0.0.1:8080` on the host reach port 8080
/// in the kernel. xtask adds the network device for it.
#[macro_export]
macro_rules! host_port {
    ($port:literal) => {{
        #[used]
        #[unsafe(link_section = ".purebin_host_ports")]
        static RECORD: $crate::sys::net::HostPort = $crate::sys::net::HostPort::new($port);
        &RECORD
    }};
}

/// A host a program may connect to, declared by
/// [`outbound!`](crate::outbound): the record xtask finds in the kernel
/// image (it then lets the VM reach the network at all).
#[repr(C)]
pub struct HostOutbound {
    host: [u8; 64],
    port: u16,
    _pad: [u8; 6],
}

impl HostOutbound {
    pub const fn new(host: &str, port: u16) -> HostOutbound {
        let h = host.as_bytes();
        assert!(!h.is_empty() && h.len() < 64, "outbound!: host name must be 1 to 63 bytes");
        let mut rec = HostOutbound { host: [0; 64], port, _pad: [0; 6] };
        let mut i = 0;
        while i < h.len() {
            rec.host[i] = h[i];
            i += 1;
        }
        rec
    }

    fn host(&self) -> &str {
        let len = self.host.iter().position(|&b| b == 0).unwrap_or(64);
        core::str::from_utf8(&self.host[..len]).unwrap_or("?")
    }
}

/// Declares an outbound destination for
/// [`Sockets::allow_outbound`](crate::sys::net::Sockets::allow_outbound):
/// `outbound!("nodejs.org", 443)`.
#[macro_export]
macro_rules! outbound {
    ($host:literal, $port:literal) => {{
        #[used]
        #[unsafe(link_section = ".purebin_outbound")]
        static RECORD: $crate::sys::net::HostOutbound = $crate::sys::net::HostOutbound::new($host, $port);
        &RECORD
    }};
}

/// A host name programs may connect to and what it resolved to.
pub(crate) struct Outbound {
    pub(crate) host: &'static str,
    /// `None` until the kernel has resolved the name (empty: it failed).
    pub(crate) ips: Option<Vec<[u8; 4]>>,
}

/// A network namespace: which ports are bound (see the [module docs](self)).
pub struct Net {
    ports: RefCell<BTreeMap<u16, Weak<Port>>>,
    next_ephemeral: Cell<u16>,
    /// Hosts programs may connect to (outside the kernel).
    pub(crate) outbound: RefCell<Vec<Outbound>>,
    /// The network card and TCP/IP stack, once a port is forwarded.
    host: OnceCell<&'static host::HostNet>,
}

impl Net {
    /// A namespace with no ports bound. Lives for the rest of the run.
    pub fn new() -> &'static Net {
        Box::leak(Box::new(Net { ports: RefCell::new(BTreeMap::new()), next_ephemeral: Cell::new(32768), outbound: RefCell::default(), host: OnceCell::new() }))
    }

    /// Resolves `dest`'s name (QEMU's DNS, through the network device) for
    /// a program allowed to connect there ([`Sockets::allow_outbound`]).
    fn want_outbound(&'static self, dest: &'static HostOutbound) {
        let mut out = self.outbound.borrow_mut();
        if !out.iter().any(|o| o.host == dest.host()) {
            out.push(Outbound { host: dest.host(), ips: None });
        }
        drop(out);
        self.host.get_or_init(|| host::HostNet::new(self));
    }

    /// True once every allowed host's name was resolved (or failed to).
    pub fn outbound_resolved(&self) -> bool {
        self.outbound.borrow().iter().all(|o| o.ips.is_some())
    }

    /// `/etc/hosts` lines for the allowed hosts that resolved.
    pub fn hosts_file(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for o in self.outbound.borrow().iter() {
            for ip in o.ips.iter().flatten() {
                out.extend_from_slice(alloc::format!("{}.{}.{}.{} {}\n", ip[0], ip[1], ip[2], ip[3], o.host).as_bytes());
            }
        }
        out
    }

    /// True if host `host`'s name resolved to `ip`.
    fn resolves_to(&self, host: &str, ip: [u8; 4]) -> bool {
        self.outbound.borrow().iter().any(|o| o.host == host && o.ips.as_ref().is_some_and(|ips| ips.contains(&ip)))
    }

    /// Lets connections to `port` on the host's loopback (`127.0.0.1`)
    /// reach the same port here, where a program listens (see the
    /// [module docs](self)). Panics if the kernel wasn't started by xtask
    /// (no network device).
    pub fn forward_from_host(&'static self, port: &'static HostPort) -> &'static Net {
        self.host.get_or_init(|| host::HostNet::new(self)).add_port(port.port);
        self
    }

    /// A listening port served by the kernel itself (e.g. the dashboard),
    /// not by a program: connections are taken with [`KernelListener::accept`].
    pub(crate) fn listen_in_kernel(&'static self, port: u16) -> Result<KernelListener, Errno> {
        let port = self.bind(Addr { ip: [0; 4], port })?;
        port.listening.set(true);
        Ok(KernelListener { port })
    }

    fn port(&self, port: u16) -> Option<Rc<Port>> {
        self.ports.borrow().get(&port).and_then(Weak::upgrade)
    }

    /// Binds `addr` (port 0: a free one).
    fn bind(&'static self, mut addr: Addr) -> Result<Rc<Port>, Errno> {
        if !addr.is_local() {
            return Err(EADDRNOTAVAIL);
        }
        if addr.port == 0 {
            addr.port = self.free_port().ok_or(EADDRINUSE)?;
        } else if self.port(addr.port).is_some() {
            return Err(EADDRINUSE);
        }
        let port = Rc::new(Port { net: self, addr, listening: Cell::new(false), queue: RefCell::new(VecDeque::new()) });
        self.ports.borrow_mut().insert(addr.port, Rc::downgrade(&port));
        Ok(port)
    }

    fn free_port(&self) -> Option<u16> {
        for _ in 32768..=60999 {
            let p = self.next_ephemeral.get();
            self.next_ephemeral.set(if p >= 60999 { 32768 } else { p + 1 });
            if self.port(p).is_none() {
                return Some(p);
            }
        }
        None
    }
}

/// A port the kernel listens on itself ([`Net::listen_in_kernel`]).
pub(crate) struct KernelListener {
    port: Rc<Port>,
}

impl KernelListener {
    /// The next waiting connection, if any (never blocks).
    pub(crate) fn accept(&self) -> Option<KernelConn> {
        self.port.queue.borrow_mut().pop_front().map(|(stream, _)| KernelConn { stream })
    }
}

/// A connection the kernel serves itself: non-blocking byte I/O.
pub(crate) struct KernelConn {
    stream: Stream,
}

impl KernelConn {
    /// Moves what the peer sent so far to `out`. False once the peer has
    /// closed its side.
    pub(crate) fn read(&self, out: &mut Vec<u8>) -> bool {
        let c = &self.stream.recv;
        let got = {
            let mut buf = c.buf.borrow_mut();
            let n = buf.len();
            out.extend(buf.drain(..));
            n
        };
        if got > 0 {
            c.changed();
        }
        c.writing.get()
    }

    /// Queues as much of `data` as fits; returns how much. A peer that
    /// stopped reading takes everything (it's dropped).
    pub(crate) fn write(&self, data: &[u8]) -> usize {
        let c = &self.stream.send;
        if !c.reading.get() {
            return data.len();
        }
        let n = {
            let mut buf = c.buf.borrow_mut();
            let n = (CAPACITY - buf.len()).min(data.len());
            buf.extend(&data[..n]);
            n
        };
        if n > 0 {
            c.changed();
        }
        n
    }

    /// Ends what we send: the peer reads end of file after the rest.
    pub(crate) fn close(&self) {
        self.stream.shutdown_write();
    }
}

/// A bound port; with `listening`, connections wait in `queue` for
/// `accept4`. Freed when its socket closes.
struct Port {
    net: &'static Net,
    addr: Addr,
    listening: Cell<bool>,
    /// Accepted ends of new connections, with the peer's address.
    queue: RefCell<VecDeque<(Stream, Addr)>>,
}

impl Port {
    fn key(&self) -> u64 {
        self as *const Port as u64
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let mut ports = self.net.ports.borrow_mut();
        if ports.get(&self.addr.port).is_some_and(|w| w.strong_count() == 0) {
            ports.remove(&self.addr.port);
        }
    }
}

/// One direction of a connection.
struct Chan {
    buf: RefCell<VecDeque<u8>>,
    /// The writing end may still write (not closed, not shut down).
    writing: Cell<bool>,
    /// The reading end may still read.
    reading: Cell<bool>,
}

impl Chan {
    fn new() -> Rc<Chan> {
        Rc::new(Chan { buf: RefCell::new(VecDeque::new()), writing: Cell::new(true), reading: Cell::new(true) })
    }

    fn key(&self) -> u64 {
        self as *const Chan as u64
    }

    fn changed(&self) {
        crate::thread::wake(self.key(), usize::MAX);
        crate::thread::wake(ready_key(), usize::MAX);
    }
}

/// One end of a connection.
struct Stream {
    recv: Rc<Chan>,
    send: Rc<Chan>,
    local: Addr,
    peer: Addr,
    /// The other end is bridged to the host (`net/host.rs`): only the
    /// host's packets end a wait on this one.
    host: bool,
}

impl Stream {
    /// A connection between `a` and `b`: (a's end, b's end).
    fn pair(a: Addr, b: Addr) -> (Stream, Stream) {
        let (ab, ba) = (Chan::new(), Chan::new());
        (Stream { recv: ba.clone(), send: ab.clone(), local: a, peer: b, host: false }, Stream { recv: ab, send: ba, local: b, peer: a, host: false })
    }

    fn shutdown_read(&self) {
        self.recv.reading.set(false);
        self.recv.changed();
    }

    fn shutdown_write(&self) {
        self.send.writing.set(false);
        self.send.changed();
    }

    /// Blocks until `key` (one of its channels) changes.
    fn block(&self, ctx: &mut Ctx, key: u64) {
        if self.host { ctx.block_for_host(key, None, OnWake::Restart) } else { ctx.block(key, None, OnWake::Restart) }
    }

    fn recv(&self, ctx: &mut Ctx, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let c = &self.recv;
        let mut buf = c.buf.borrow_mut();
        if buf.is_empty() {
            if !c.writing.get() || !c.reading.get() || out.is_empty() {
                return Ok(0); // end of file
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            drop(buf);
            self.block(ctx, c.key());
            return Ok(0);
        }
        let n = out.len().min(buf.len());
        for (o, b) in out.iter_mut().zip(buf.drain(..n)) {
            *o = b;
        }
        drop(buf);
        c.changed(); // room for the writer
        Ok(n)
    }

    fn send(&self, ctx: &mut Ctx, data: &[u8], nonblock: bool) -> Result<usize, Errno> {
        let c = &self.send;
        if !c.writing.get() || !c.reading.get() {
            return Err(EPIPE);
        }
        let mut buf = c.buf.borrow_mut();
        let room = CAPACITY - buf.len();
        if room == 0 && !data.is_empty() {
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            drop(buf);
            self.block(ctx, c.key());
            return Ok(0);
        }
        let n = data.len().min(room);
        buf.extend(&data[..n]);
        drop(buf);
        c.changed(); // data for the reader
        Ok(n)
    }

    fn readiness(&self) -> u32 {
        let (r, s) = (&self.recv, &self.send);
        let eof = !r.writing.get();
        let mut ready = 0;
        if !r.buf.borrow().is_empty() || eof || !r.reading.get() {
            ready |= EPOLLIN;
        }
        if eof {
            ready |= EPOLLRDHUP;
        }
        if s.buf.borrow().len() < CAPACITY || !s.reading.get() {
            ready |= EPOLLOUT;
        }
        if eof && !s.writing.get() {
            ready |= EPOLLHUP;
        }
        ready
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shutdown_read();
        self.shutdown_write();
    }
}

enum State {
    /// New, maybe bound.
    Fresh(Option<Rc<Port>>),
    Listening(Rc<Port>),
    /// Connected; the port it connected from stays reserved while it's open.
    Connected(Stream, #[allow(dead_code)] Option<Rc<Port>>),
}

/// A socket: an open file in a descriptor table.
struct Socket {
    state: RefCell<State>,
    nonblock: Cell<bool>,
    /// Options set with `setsockopt`: (level, name) → value bytes.
    options: RefCell<BTreeMap<(u32, u32), Vec<u8>>>,
}

impl Socket {
    fn new(state: State, nonblock: bool) -> Rc<Socket> {
        Rc::new(Socket { state: RefCell::new(state), nonblock: Cell::new(nonblock), options: RefCell::default() })
    }

    fn with_stream<T>(&self, f: impl FnOnce(&Stream) -> Result<T, Errno>) -> Result<T, Errno> {
        match &*self.state.borrow() {
            State::Connected(s, _) => f(s),
            _ => Err(ENOTCONN),
        }
    }
}

impl OpenFile for Socket {
    fn read(&self, ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        self.with_stream(|s| s.recv(ctx, buf, self.nonblock.get()))
    }

    fn write(&self, ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> {
        self.with_stream(|s| s.send(ctx, buf, self.nonblock.get()))
    }

    fn stat(&self) -> Stat {
        let mut st = crate::sys::fd::anon_stat();
        st.mode = S_IFSOCK | 0o777;
        st
    }

    fn status_flags(&self) -> u32 {
        2 | if self.nonblock.get() { O_NONBLOCK } else { 0 } // O_RDWR
    }

    fn set_status_flags(&self, flags: u32) {
        self.nonblock.set(flags & O_NONBLOCK != 0);
    }

    fn readied_by_host(&self) -> bool {
        matches!(&*self.state.borrow(), State::Connected(s, _) if s.host)
    }

    fn readiness(&self) -> Option<u32> {
        Some(match &*self.state.borrow() {
            State::Fresh(_) => EPOLLOUT | EPOLLHUP,
            State::Listening(p) => {
                if p.queue.borrow().is_empty() {
                    0
                } else {
                    EPOLLIN
                }
            }
            State::Connected(s, _) => s.readiness(),
        })
    }
}

/// The socket syscalls of one program: sockets in namespace `net`,
/// descriptors in `fds` (see the [module docs](self)).
pub struct Sockets {
    net: &'static Net,
    fds: &'static Fds,
    /// Destinations outside the VM this program may connect to.
    outbound: RefCell<Vec<&'static HostOutbound>>,
}

#[allow(missing_docs)]
impl Sockets {
    /// Lives for the rest of the run.
    pub fn new(net: &'static Net, fds: &'static Fds) -> &'static Sockets {
        Box::leak(Box::new(Sockets { net, fds, outbound: RefCell::default() }))
    }

    /// Lets this program connect to `dest` (a host name and port, declared
    /// with [`outbound!`](crate::outbound)) outside the VM, and nowhere
    /// else outside. The kernel resolves the name itself; the `Net`'s
    /// [`hosts_file`](Net::hosts_file) has the result, for the program's
    /// `/etc/hosts`. Panics without a network device (start the kernel
    /// with xtask, which lets the VM reach the network for it).
    pub fn allow_outbound(&self, dest: &'static HostOutbound) -> &Self {
        self.net.want_outbound(dest);
        self.outbound.borrow_mut().push(dest);
        self
    }

    /// True if this program may connect to `to` outside the VM.
    fn allows(&self, to: Addr) -> bool {
        self.outbound.borrow().iter().any(|d| d.port == to.port && self.net.resolves_to(d.host(), to.ip))
    }

    /// Registers every socket syscall of program `p` with these sockets:
    /// `socket`, `bind`, `listen`, `accept4`, `accept`, `connect`,
    /// `getsockname`, `getpeername`, `setsockopt`, `getsockopt`,
    /// `shutdown`, `sendto`, `recvfrom`. Reading and writing go through
    /// the descriptor table (`fds.read()`, ...), registered separately.
    #[track_caller]
    pub fn register(&'static self, p: &crate::Program) {
        crate::syscalls!(p, {
            SOCKET      => self.socket(),
            BIND        => self.bind(),
            LISTEN      => self.listen(),
            ACCEPT4     => self.accept4(),
            ACCEPT      => self.accept(),
            CONNECT     => self.connect(),
            GETSOCKNAME => self.getsockname(),
            GETPEERNAME => self.getpeername(),
            SETSOCKOPT  => self.setsockopt(),
            GETSOCKOPT  => self.getsockopt(),
            SHUTDOWN    => self.shutdown(),
            SENDTO      => self.sendto(),
            RECVFROM    => self.recvfrom(),
        });
    }

    pub fn socket(&'static self) -> impl HandlerFn { move |ctx, args| handlers::socket(self, ctx, args) }
    pub fn bind(&'static self) -> impl HandlerFn { move |ctx, args| handlers::bind(self, ctx, args) }
    pub fn listen(&'static self) -> impl HandlerFn { move |ctx, args| handlers::listen(self, ctx, args) }
    pub fn accept4(&'static self) -> impl HandlerFn { move |ctx, args| handlers::accept4(self, ctx, args) }
    pub fn accept(&'static self) -> impl HandlerFn { move |ctx, args| handlers::accept(self, ctx, args) }
    pub fn connect(&'static self) -> impl HandlerFn { move |ctx, args| handlers::connect(self, ctx, args) }
    pub fn getsockname(&'static self) -> impl HandlerFn { move |ctx, args| handlers::getsockname(self, ctx, args) }
    pub fn getpeername(&'static self) -> impl HandlerFn { move |ctx, args| handlers::getpeername(self, ctx, args) }
    pub fn setsockopt(&'static self) -> impl HandlerFn { move |ctx, args| handlers::setsockopt(self, ctx, args) }
    pub fn getsockopt(&'static self) -> impl HandlerFn { move |ctx, args| handlers::getsockopt(self, ctx, args) }
    pub fn shutdown(&'static self) -> impl HandlerFn { move |ctx, args| handlers::shutdown(self, ctx, args) }
    pub fn sendto(&'static self) -> impl HandlerFn { move |ctx, args| handlers::sendto(self, ctx, args) }
    pub fn recvfrom(&'static self) -> impl HandlerFn { move |ctx, args| handlers::recvfrom(self, ctx, args) }

    /// The socket behind `fd`: `EBADF`, or `ENOTSOCK` for another file.
    fn sock(&self, fd: FdNum) -> Result<Rc<Socket>, Errno> {
        let file = self.fds.get(fd.raw())?;
        (file as Rc<dyn core::any::Any>).downcast::<Socket>().map_err(|_| ENOTSOCK)
    }
}

/// Writes `addr` to a `sockaddr` buffer of `*len` bytes (truncated if
/// shorter) and sets `*len` to its full size, as Linux does.
fn put_addr(ctx: &mut Ctx, addr: Addr, out: UserPtr<u8>, len: UserPtr<u32>) -> Result<(), Errno> {
    if out.is_null() {
        return Ok(());
    }
    let room = len.read(ctx)? as usize;
    let s = addr.sockaddr();
    let n = room.min(s.len());
    out.bytes_mut(ctx, n)?.copy_from_slice(&s[..n]);
    len.write(ctx, s.len() as u32)
}

/// The handlers behind [`Sockets`]' methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `socket(domain, type, protocol)`: `AF_INET` + `SOCK_STREAM`
        /// (protocol 0 or TCP), with `SOCK_NONBLOCK`/`SOCK_CLOEXEC`. Other
        /// domains are `EAFNOSUPPORT` (programs fall back from IPv6 and
        /// netlink); datagram and raw sockets are UNSUPPORTED.
        pub fn socket(this: &Sockets, ctx, domain: u32, typ: u32, protocol: u32) -> SysResult {
            if domain != AF_INET as u32 {
                return Err(Errno::EAFNOSUPPORT);
            }
            let kind = typ & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
            if kind != SOCK_STREAM {
                return Err(ctx.unsupported(EPROTONOSUPPORT, format_args!("socket type {kind} (only SOCK_STREAM)")));
            }
            if protocol != 0 && protocol != IPPROTO_TCP {
                return Err(EPROTONOSUPPORT);
            }
            let s = Socket::new(State::Fresh(None), typ & SOCK_NONBLOCK != 0);
            this.fds.install(s, typ & SOCK_CLOEXEC != 0)
        }
    }

    handler! {
        /// `bind(fd, addr, len)`: a local IPv4 address (127.x.x.x or
        /// 0.0.0.0) and a free port (0: one from 32768 up).
        pub fn bind(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: u32) -> SysResult {
            let s = this.sock(fd)?;
            let addr = Addr::parse(addr.bytes(ctx, len as usize)?)?;
            let mut state = s.state.borrow_mut();
            let State::Fresh(bound @ None) = &mut *state else { return Err(Errno::EINVAL) };
            *bound = Some(this.net.bind(addr)?);
            Ok(0)
        }
    }

    handler! {
        /// `listen(fd, backlog)`: connections to the socket's port wait for
        /// `accept4`. Unbound sockets get a free port. The backlog is ignored.
        pub fn listen(this: &Sockets, _ctx, fd: FdNum, _backlog: i32) -> SysResult {
            let s = this.sock(fd)?;
            let mut state = s.state.borrow_mut();
            let port = match &mut *state {
                State::Fresh(bound) => match bound.take() {
                    Some(p) => p,
                    None => this.net.bind(Addr { ip: [0; 4], port: 0 })?,
                },
                State::Listening(_) => return Ok(0),
                State::Connected(..) => return Err(Errno::EINVAL),
            };
            port.listening.set(true);
            *state = State::Listening(port);
            Ok(0)
        }
    }

    handler! {
        /// `accept4(fd, addr, len, flags)`: the next waiting connection as a
        /// new socket (`SOCK_NONBLOCK`, `SOCK_CLOEXEC`); blocks while there
        /// is none (`EAGAIN` if non-blocking). `addr` gets the peer's address.
        pub fn accept4(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: UserPtr<u32>, flags: u32) -> SysResult {
            if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
                return Err(Errno::EINVAL);
            }
            let s = this.sock(fd)?;
            let state = s.state.borrow();
            let State::Listening(port) = &*state else { return Err(Errno::EINVAL) };
            let Some((stream, peer)) = port.queue.borrow_mut().pop_front() else {
                if s.nonblock.get() {
                    return Err(Errno::EAGAIN);
                }
                ctx.block(port.key(), None, OnWake::Restart);
                return Ok(0);
            };
            drop(state);
            put_addr(ctx, peer, addr, len)?;
            let conn = Socket::new(State::Connected(stream, None), flags & SOCK_NONBLOCK != 0);
            this.fds.install(conn, flags & SOCK_CLOEXEC != 0)
        }
    }

    handler! {
        /// `accept(fd, addr, len)`: `accept4` without flags.
        pub fn accept(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: UserPtr<u32>) -> SysResult {
            accept4(this, ctx, [fd.raw(), addr.addr(), len.addr(), 0, 0, 0])
        }
    }

    handler! {
        /// `connect(fd, addr, len)`: to a port something listens on in this
        /// namespace; connected at once (also when non-blocking). Nobody
        /// listening: `ECONNREFUSED`; not a local address: `ENETUNREACH`.
        pub fn connect(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: u32) -> SysResult {
            let s = this.sock(fd)?;
            let to = Addr::parse(addr.bytes(ctx, len as usize)?)?;
            let mut state = s.state.borrow_mut();
            let bound = match &mut *state {
                State::Fresh(bound) => bound.take(),
                State::Listening(_) | State::Connected(..) => return Err(EISCONN),
            };
            if !to.is_local() {
                // Outside the VM: only to an allowed destination.
                let host = this.net.host.get().filter(|_| this.allows(to));
                let Some(host) = host else {
                    *state = State::Fresh(bound);
                    return Err(ENETUNREACH);
                };
                let mine = match host.connect(to) {
                    Ok(m) => m,
                    Err(e) => {
                        *state = State::Fresh(bound);
                        return Err(e);
                    }
                };
                *state = State::Connected(mine, bound);
                return Ok(0);
            }
            let Some(listener) = this.net.port(to.port).filter(|p| p.listening.get()) else {
                *state = State::Fresh(bound);
                return Err(ECONNREFUSED);
            };
            // Our address: the bound one, or 127.0.0.1 and a free port.
            let bound = match bound {
                Some(p) => p,
                None => this.net.bind(Addr { ip: Addr::LOOPBACK, port: 0 })?,
            };
            let mut local = bound.addr;
            if local.ip == [0; 4] {
                local.ip = Addr::LOOPBACK;
            }
            let mut remote = to;
            if remote.ip == [0; 4] {
                remote.ip = Addr::LOOPBACK;
            }
            let (mine, theirs) = Stream::pair(local, remote);
            listener.queue.borrow_mut().push_back((theirs, local));
            crate::thread::wake(listener.key(), usize::MAX);
            crate::thread::wake(ready_key(), usize::MAX);
            *state = State::Connected(mine, Some(bound));
            Ok(0)
        }
    }

    handler! {
        /// `getsockname(fd, addr, len)`: the socket's own address (0.0.0.0:0
        /// if unbound).
        pub fn getsockname(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: UserPtr<u32>) -> SysResult {
            let s = this.sock(fd)?;
            let a = match &*s.state.borrow() {
                State::Fresh(None) => Addr { ip: [0; 4], port: 0 },
                State::Fresh(Some(p)) | State::Listening(p) => p.addr,
                State::Connected(st, _) => st.local,
            };
            put_addr(ctx, a, addr, len)?;
            Ok(0)
        }
    }

    handler! {
        /// `getpeername(fd, addr, len)`: the connected peer's address
        /// (`ENOTCONN` if not connected).
        pub fn getpeername(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: UserPtr<u32>) -> SysResult {
            let s = this.sock(fd)?;
            let peer = s.with_stream(|st| Ok(st.peer))?;
            put_addr(ctx, peer, addr, len)?;
            Ok(0)
        }
    }

    handler! {
        /// `setsockopt(fd, level, name, value, len)`: `SOL_SOCKET` and
        /// `IPPROTO_TCP` options are stored (read back by `getsockopt`) and
        /// change nothing; other levels are UNSUPPORTED.
        pub fn setsockopt(this: &Sockets, ctx, fd: FdNum, level: u32, name: u32, value: UserPtr<u8>, len: u32) -> SysResult {
            let s = this.sock(fd)?;
            if level != SOL_SOCKET && level != IPPROTO_TCP {
                return Err(ctx.unsupported(ENOPROTOOPT, format_args!("setsockopt level {level} option {name}")));
            }
            let v = value.bytes(ctx, (len as usize).min(64))?.to_vec();
            s.options.borrow_mut().insert((level, name), v);
            Ok(0)
        }
    }

    handler! {
        /// `getsockopt(fd, level, name, value, len)`: `SO_TYPE`, `SO_ERROR`
        /// (always 0), `SO_ACCEPTCONN`, or what `setsockopt` stored (an int
        /// 0 for other `SOL_SOCKET`/`IPPROTO_TCP` options).
        pub fn getsockopt(this: &Sockets, ctx, fd: FdNum, level: u32, name: u32, value: UserPtr<u8>, len: UserPtr<u32>) -> SysResult {
            let s = this.sock(fd)?;
            if level != SOL_SOCKET && level != IPPROTO_TCP {
                return Err(ctx.unsupported(ENOPROTOOPT, format_args!("getsockopt level {level} option {name}")));
            }
            let int = |v: u32| v.to_le_bytes().to_vec();
            let v = match (level, name) {
                (SOL_SOCKET, SO_TYPE) => int(SOCK_STREAM),
                (SOL_SOCKET, SO_ERROR) => int(0),
                (SOL_SOCKET, SO_ACCEPTCONN) => int(matches!(&*s.state.borrow(), State::Listening(_)) as u32),
                key => s.options.borrow().get(&key).cloned().unwrap_or_else(|| int(0)),
            };
            let room = len.read(ctx)? as usize;
            let n = room.min(v.len());
            value.bytes_mut(ctx, n)?.copy_from_slice(&v[..n]);
            len.write(ctx, n as u32)?;
            Ok(0)
        }
    }

    handler! {
        /// `shutdown(fd, how)`: stop reading (`SHUT_RD`), writing (`SHUT_WR`:
        /// the peer reads end of file) or both.
        pub fn shutdown(this: &Sockets, _ctx, fd: FdNum, how: u32) -> SysResult {
            let s = this.sock(fd)?;
            if how > 2 {
                return Err(Errno::EINVAL);
            }
            s.with_stream(|st| {
                if how != 1 {
                    st.shutdown_read();
                }
                if how != 0 {
                    st.shutdown_write();
                }
                Ok(0)
            })
        }
    }

    handler! {
        /// `sendto(fd, buf, len, flags, addr, addrlen)`: `write` on a
        /// connected socket (`addr` must be null); flags `MSG_DONTWAIT`,
        /// `MSG_NOSIGNAL`; others UNSUPPORTED.
        pub fn sendto(this: &Sockets, ctx, fd: FdNum, buf: UserPtr<u8>, len: usize, flags: u32, addr: UserPtr<u8>, _addrlen: u32) -> SysResult {
            let s = this.sock(fd)?;
            if flags & !(MSG_DONTWAIT | MSG_NOSIGNAL) != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("sendto flags {flags:#x}")));
            }
            if !addr.is_null() {
                return Err(EISCONN);
            }
            let data = buf.bytes(ctx, len)?;
            let nonblock = s.nonblock.get() || flags & MSG_DONTWAIT != 0;
            s.with_stream(|st| st.send(ctx, data, nonblock)).map(|n| n as u64)
        }
    }

    handler! {
        /// `recvfrom(fd, buf, len, flags, addr, addrlen)`: `read` on a
        /// connected socket (`addr`, if given, gets the peer's address);
        /// flag `MSG_DONTWAIT`; others (`MSG_PEEK`, ...) UNSUPPORTED.
        pub fn recvfrom(this: &Sockets, ctx, fd: FdNum, buf: UserPtr<u8>, len: usize, flags: u32, addr: UserPtr<u8>, addrlen: UserPtr<u32>) -> SysResult {
            let s = this.sock(fd)?;
            if flags & !MSG_DONTWAIT != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("recvfrom flags {flags:#x}")));
            }
            let out = buf.bytes_mut(ctx, len)?;
            let nonblock = s.nonblock.get() || flags & MSG_DONTWAIT != 0;
            let n = s.with_stream(|st| st.recv(ctx, out, nonblock))?;
            if !ctx.blocked() {
                let peer = s.with_stream(|st| Ok(st.peer))?;
                put_addr(ctx, peer, addr, addrlen)?;
            }
            Ok(n as u64)
        }
    }
}
