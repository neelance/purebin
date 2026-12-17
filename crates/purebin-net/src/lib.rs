//! TCP sockets between programs in the kernel, over IPv4 loopback. A
//! [`Net`] is a network namespace, its ports. [`Sockets`] binds the socket
//! syscalls to a `Net` and to one program's descriptor table.
//!
//! ```ignore
//! let net = purebin_net::Net::new();
//! let sockets = purebin_net::Sockets::new(net, fds);   // one per program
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
//! No TCP/IP is involved. Connecting to a port something listens on in
//! the same `Net` makes a pair of byte streams, one per direction, and
//! returns at once; the listener's `accept4` takes the other end. A socket
//! is an open file like a pipe: `read`/`write` (and `readv`, `writev`),
//! `epoll`, `fcntl(O_NONBLOCK)` and `close` work through [`Fds`].
//!
//! `127.0.0.0/8` and `0.0.0.0` are local addresses. Any other is
//! `EADDRNOTAVAIL` for `bind`, and `ENETUNREACH` for `connect` unless the
//! program may connect there (below). Ports are
//! per `Net`, whichever local address was bound. Connecting to a port
//! nobody listens on is `ECONNREFUSED`, binding a port in use
//! `EADDRINUSE`. Port 0, or `listen`/`connect` without `bind`, picks a
//! free port from 32768 up. Closing a socket closes both directions: the
//! peer reads end of file, and its writes fail with `EPIPE`.
//!
//! `net.reachable_from_host(purebin_net::host_port!(8080))` makes port
//! 8080 of this `Net` reachable from the host (a virtio-net device and a
//! TCP/IP stack in the kernel: `host.rs`). The declaration goes into the
//! kernel image (`.purebin_host_ports`). xtask reads it, has gvproxy
//! forward port 8080 of the host's 127.0.0.1 to the kernel's, and prints
//! the URL (`http://127.0.0.1:8080/`). A program accepts a host connection
//! like one from another program; its peer is gvproxy's gateway,
//! `10.0.2.2`.
//!
//! `sockets.allow_outbound(purebin_net::outbound!("nodejs.org", 443))`
//! lets one program connect to that host and port outside the VM, and
//! nowhere else outside. The declaration goes into the kernel image
//! (`.purebin_outbound`); only then does xtask give the VM a network out
//! (gvproxy, its connections the Mac's own). The kernel resolves the name
//! itself, with gvproxy's DNS, and has a TCP/IP stack on that network too
//! (`host.rs`).
//!
//! `socketpair(AF_UNIX, SOCK_STREAM)` makes a connected pair the same way,
//! in no `Net` (libuv's pipes to a child process: Node's `spawn`).
//!
//! Shortcuts:
//! - `AF_INET`/`SOCK_STREAM` only. `AF_INET6`, `AF_UNIX` and netlink are
//!   `EAFNOSUPPORT`, except for a `socketpair`, whose ends have no address
//!   (`getsockname` says `0.0.0.0:0`). Datagrams are UNSUPPORTED.
//! - Socket options are stored and read back but change nothing.
//! - A closed connection never resets (`ECONNRESET`).
//! - The accept queue has no limit; the backlog is ignored.
//! - A blocking write that only partly fits returns a short count, as for
//!   pipes.
//! - `SIGPIPE` isn't delivered.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, OnceCell, RefCell};
use core::net::Ipv4Addr;

use purebin_graph::{Node, Step};
use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::syscall::{Ctx, Errno};
use purebin_machine::{Process, handler, record, subsystem};
use purebin_posix::fd;
use purebin_posix::fd::{
    EPOLLHUP, EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, O_RDWR, Open, OpenFile, S_IFSOCK,
    Stat, wait_ready,
};
use purebin_posix::fs::{Tree, Var};
use purebin_posix::pipe::Chan;
use purebin_run::{Run, Value};

/// Bytes a connection buffers per direction before writers block.
pub const CAPACITY: usize = 256 << 10;

const AF_UNIX: u32 = 1;
const AF_INET: u16 = 2;
const SOCK_STREAM: u32 = 1;
const SOCK_DGRAM: u32 = 2;
const SOCK_NONBLOCK: u32 = O_NONBLOCK;
const SOCK_CLOEXEC: u32 = O_CLOEXEC;
const EPOLLRDHUP: u32 = 0x2000;
const MSG_PEEK: u32 = 0x2;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_NOSIGNAL: u32 = 0x4000;
const SOL_SOCKET: u32 = 1;
const SO_TYPE: u32 = 3;
const SO_ERROR: u32 = 4;
const SO_ACCEPTCONN: u32 = 30;
const IPPROTO_TCP: u32 = 6;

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
        Ok(Addr {
            ip: [b[4], b[5], b[6], b[7]],
            port: u16::from_be_bytes([b[2], b[3]]),
        })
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

/// A port reachable from the host, declared by [`host_port!`]: the
/// record xtask finds in the kernel image. 32 bytes: the port (`u16`), 2
/// bytes of padding, a name.
#[repr(C)]
pub struct HostPort {
    port: u16,
    _pad: u16,
    /// What it is, for xtask's line (`dashboard`). NUL-padded.
    name: [u8; 28],
}

impl HostPort {
    /// The record for `port`, named `name`: up to 28 bytes, maybe empty.
    pub const fn new(port: u16, name: &str) -> HostPort {
        assert!(port != 0, "host_port!: port 0");
        assert!(name.len() <= 28, "host_port!: a name of at most 28 bytes");
        HostPort {
            port,
            _pad: 0,
            name: record::padded(name),
        }
    }
}

/// Declares a port reachable from the host for
/// [`Net::reachable_from_host`](crate::Net::reachable_from_host):
/// `host_port!(8080)`, or with a name for xtask's line,
/// `host_port!(7400, "dashboard")`. xtask has gvproxy forward the same
/// port on the host's 127.0.0.1 and prints `http://127.0.0.1:<port>/` for
/// each. The run fails if another process has the port on the host (a
/// second kernel with the same ports, too).
#[macro_export]
macro_rules! host_port {
    ($port:literal) => {
        $crate::host_port!($port, "")
    };
    ($port:literal, $name:literal) => {{
        ::purebin_machine::record!(
            ".purebin_host_ports",
            $crate::HostPort,
            $crate::HostPort::new($port, $name)
        )
    }};
}

/// A host a program may connect to, declared by
/// [`outbound!`](crate::outbound): the record xtask finds in the kernel
/// image. Only with such a record does xtask let the VM reach the network.
#[repr(C)]
pub struct HostOutbound {
    host: [u8; 64],
    port: u16,
    _pad: [u8; 6],
}

impl HostOutbound {
    pub const fn new(host: &str, port: u16) -> HostOutbound {
        assert!(
            !host.is_empty() && host.len() < 64,
            "outbound!: host name must be 1 to 63 bytes"
        );
        HostOutbound {
            host: record::padded(host),
            port,
            _pad: [0; 6],
        }
    }

    /// Its host name.
    pub fn host(&self) -> &str {
        record::unpadded(&self.host)
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

/// Declares an outbound destination for
/// [`Sockets::allow_outbound`](crate::Sockets::allow_outbound):
/// `outbound!("nodejs.org", 443)`.
#[macro_export]
macro_rules! outbound {
    ($host:literal, $port:literal) => {{
        ::purebin_machine::record!(
            ".purebin_outbound",
            $crate::HostOutbound,
            $crate::HostOutbound::new($host, $port)
        )
    }};
}

/// A host name programs may connect to and what it resolved to.
pub(crate) struct Outbound {
    pub(crate) host: &'static str,
    /// `None` until the kernel has resolved the name; empty if that failed.
    pub(crate) ips: Option<Vec<[u8; 4]>>,
}

/// A network namespace: which ports are bound.
pub struct Net {
    ports: RefCell<BTreeMap<u16, Weak<Port>>>,
    next_ephemeral: Cell<u16>,
    /// Hosts outside the kernel that programs may connect to.
    pub(crate) outbound: RefCell<Vec<Outbound>>,
    /// The network cards and TCP/IP stacks, once a port is reachable from
    /// the host or a destination allowed.
    host: OnceCell<&'static host::HostNet>,
}

impl Net {
    /// A namespace with no ports bound. Lives for the rest of the run.
    pub fn new() -> &'static Net {
        Box::leak(Box::new(Net {
            ports: RefCell::new(BTreeMap::new()),
            next_ephemeral: Cell::new(32768),
            outbound: RefCell::default(),
            host: OnceCell::new(),
        }))
    }

    /// Resolves `dest`'s name (gvproxy's DNS, through the network device)
    /// for a program allowed to connect there ([`Sockets::allow_outbound`]).
    /// Harnesses call it in `setup` when those programs are made later, by
    /// exec, so that the name resolves at boot
    /// ([`outbound_resolved`](Self::outbound_resolved),
    /// [`hosts_file`](Self::hosts_file)).
    pub fn want_outbound(&'static self, dest: &'static HostOutbound) {
        let mut out = self.outbound.borrow_mut();
        if !out.iter().any(|o| o.host == dest.host()) {
            // A name that is an address resolves to itself.
            let ip = dest
                .host()
                .parse::<Ipv4Addr>()
                .ok()
                .map(|ip| alloc::vec![ip.octets()]);
            out.push(Outbound {
                host: dest.host(),
                ips: ip,
            });
        }
        drop(out);
        self.host.get_or_init(|| host::HostNet::new(self));
    }

    /// True once every allowed host's name was resolved or failed to.
    pub fn outbound_resolved(&self) -> bool {
        self.outbound.borrow().iter().all(|o| o.ips.is_some())
    }

    /// What port `port` serves, for a client's run to depend on
    /// ([`Tool::depends_on`](purebin_run::Tool::depends_on)). It's ready
    /// while something listens there and `server` serves: for a tool's run,
    /// while its execution runs on its inputs as they are, not between an
    /// input's change and the new execution listening.
    ///
    /// Its value is `server`'s identity ([`Server::identity`]), so the
    /// client's run executes again when what's served changes, and its
    /// result stands (also from the action cache) while it doesn't.
    pub fn serving(&'static self, port: u16, server: &'static dyn Server) -> &'static Serving {
        Box::leak(Box::new(Serving {
            net: self,
            port,
            server,
        }))
    }

    /// `root` with an `/etc/hosts` of the allowed hosts' addresses, as a
    /// variable, ready once every name resolved (at boot). As a tool's root
    /// or input, its runs execute once the names are known.
    pub fn with_hosts(&'static self, root: Tree) -> &'static dyn Var {
        Box::leak(Box::new(WithHosts {
            net: self,
            root,
            tree: OnceCell::new(),
        }))
    }

    /// `/etc/hosts` lines for the allowed hosts that resolved.
    pub fn hosts_file(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for o in self.outbound.borrow().iter() {
            for ip in o.ips.iter().flatten() {
                out.extend_from_slice(
                    alloc::format!("{} {}\n", Ipv4Addr::from(*ip), o.host).as_bytes(),
                );
            }
        }
        out
    }

    /// The addresses `host` resolved to (empty if it didn't, or isn't allowed).
    #[doc(hidden)]
    pub fn ips_of(&self, host: &str) -> Vec<[u8; 4]> {
        self.outbound
            .borrow()
            .iter()
            .filter(|o| o.host == host)
            .flat_map(|o| o.ips.iter().flatten().copied())
            .collect()
    }

    /// True if host `host`'s name resolved to `ip`.
    fn resolves_to(&self, host: &str, ip: [u8; 4]) -> bool {
        self.outbound
            .borrow()
            .iter()
            .any(|o| o.host == host && o.ips.as_ref().is_some_and(|ips| ips.contains(&ip)))
    }

    /// Lets connections from the host to `port` at the kernel's own
    /// address reach the same port here, where a program listens. Panics if
    /// there's no network device: the kernel wasn't started by xtask.
    pub fn reachable_from_host(&'static self, port: &'static HostPort) -> &'static Net {
        self.host
            .get_or_init(|| host::HostNet::new(self))
            .add_port(port.port);
        self
    }

    /// A listening port served by the kernel itself, not by a program, such
    /// as a registry mirror (`purebin_fetch::mirror`). Connections are taken
    /// with [`KernelListener::accept`].
    #[doc(hidden)]
    pub fn listen_in_kernel(&'static self, port: u16) -> Result<KernelListener, Errno> {
        let port = self.bind(Addr { ip: [0; 4], port })?;
        port.listening.set(true);
        port.in_kernel.set(true);
        Ok(KernelListener { port })
    }

    fn port(&self, port: u16) -> Option<Rc<Port>> {
        self.ports.borrow().get(&port).and_then(Weak::upgrade)
    }

    /// Binds `addr`; port 0 picks a free one.
    fn bind(&'static self, mut addr: Addr) -> Result<Rc<Port>, Errno> {
        if !addr.is_local() {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if addr.port == 0 {
            addr.port = self.free_port().ok_or(Errno::EADDRINUSE)?;
        } else if self.port(addr.port).is_some() {
            return Err(Errno::EADDRINUSE);
        }
        let port = Rc::new(Port {
            net: self,
            addr,
            listening: Cell::new(false),
            in_kernel: Cell::new(false),
            queue: RefCell::new(VecDeque::new()),
        });
        self.ports
            .borrow_mut()
            .insert(addr.port, Rc::downgrade(&port));
        Ok(port)
    }

    fn free_port(&self) -> Option<u16> {
        for _ in 32768..=60999 {
            let p = self.next_ephemeral.get();
            self.next_ephemeral
                .set(if p >= 60999 { 32768 } else { p + 1 });
            if self.port(p).is_none() {
                return Some(p);
            }
        }
        None
    }
}

/// A bound port. While it's `listening`, connections wait in `queue` for
/// `accept4`. Freed when its socket closes.
struct Port {
    net: &'static Net,
    addr: Addr,
    listening: Cell<bool>,
    /// The kernel listens on it ([`Net::listen_in_kernel`]).
    in_kernel: Cell<bool>,
    /// Accepted ends of new connections, with the peer's address and the
    /// program that connected (none for the host).
    queue: RefCell<VecDeque<(Stream, Addr, Option<&'static Process>)>>,
}

impl Drop for Port {
    fn drop(&mut self) {
        let mut ports = self.net.ports.borrow_mut();
        if ports
            .get(&self.addr.port)
            .is_some_and(|w| w.strong_count() == 0)
        {
            ports.remove(&self.addr.port);
        }
    }
}

/// One end of a connection.
struct Stream {
    recv: Rc<Chan>,
    send: Rc<Chan>,
    local: Addr,
    peer: Addr,
    /// The other end is bridged to the host (`host.rs`): only the
    /// host's packets end a wait on this one.
    host: bool,
    /// The other end is the kernel's (bridged to the host, or a kernel
    /// listener's connection), served when the devices are polled: what
    /// this end does makes them due (`subsystem::poll_soon`). Only a
    /// program's end has it.
    kernel: bool,
}

impl Stream {
    /// A connection between `a` and `b`: (a's end, b's end).
    fn pair(a: Addr, b: Addr) -> (Stream, Stream) {
        let (ab, ba) = (Chan::new(CAPACITY), Chan::new(CAPACITY));
        (
            Stream {
                recv: ba.clone(),
                send: ab.clone(),
                local: a,
                peer: b,
                host: false,
                kernel: false,
            },
            Stream {
                recv: ab,
                send: ba,
                local: b,
                peer: a,
                host: false,
                kernel: false,
            },
        )
    }

    /// Sends what fits of `data` (`Chan::send`), from a program.
    fn send(&self, data: &[u8]) -> Result<usize, Errno> {
        self.served(self.send.send(data))
    }

    /// Takes what came, or (`peek`) copies it, into `out`, for a program.
    fn recv(&self, out: &mut [u8], peek: bool) -> Result<usize, Errno> {
        if peek {
            self.recv.peek(out)
        } else {
            self.served(self.recv.recv(out))
        }
    }

    /// `r`, after making the devices due if the kernel serves the other
    /// end and this one changed something.
    fn served(&self, r: Result<usize, Errno>) -> Result<usize, Errno> {
        if self.kernel && r.is_ok() {
            subsystem::poll_soon();
        }
        r
    }

    fn shutdown_read(&self) {
        self.recv.reading.set(false);
        self.recv.changed();
    }

    fn shutdown_write(&self) {
        self.send.writing.set(false);
        self.send.changed();
    }

    /// Readable and writable, `EPOLLRDHUP` once the peer stopped writing,
    /// `EPOLLHUP` once both directions are closed.
    fn readiness(&self) -> u32 {
        let (r, s) = (&self.recv, &self.send);
        let eof = !r.writing.get();
        let mut ready = 0;
        if !r.buf.borrow().is_empty() || eof || !r.reading.get() {
            ready |= EPOLLIN;
        }
        if s.write_readiness() & EPOLLOUT != 0 || !s.reading.get() {
            ready |= EPOLLOUT;
        }
        if eof {
            ready |= EPOLLRDHUP;
            if !s.writing.get() {
                ready |= EPOLLHUP;
            }
        }
        ready
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shutdown_read();
        self.shutdown_write();
        if self.kernel {
            subsystem::poll_soon();
        }
    }
}

enum State {
    /// New, maybe bound.
    Fresh(Option<Rc<Port>>),
    Listening(Rc<Port>),
    /// Connected. The port it connected from stays reserved while it's
    /// open.
    Connected(Stream, #[allow(dead_code)] Option<Rc<Port>>),
}

/// A socket: an open file in a descriptor table.
struct Socket {
    state: RefCell<State>,
    /// Options set with `setsockopt`: (level, name) → value bytes.
    options: RefCell<BTreeMap<(u32, u32), Vec<u8>>>,
    stat: Stat,
}

impl Socket {
    /// A new socket's open file. Of `flags`, only `SOCK_NONBLOCK` counts.
    fn open(state: State, flags: u32) -> Rc<Open> {
        let s = Rc::new(Socket {
            state: RefCell::new(state),
            options: RefCell::default(),
            stat: fd::new_anon_inode(S_IFSOCK | 0o777),
        });
        Open::new(s, O_RDWR | flags & SOCK_NONBLOCK)
    }

    /// True if only the host's packets can change it: it's bridged to the
    /// host (`host.rs`).
    fn host(&self) -> bool {
        matches!(&*self.state.borrow(), State::Connected(s, _) if s.host)
    }

    fn with_stream<T>(&self, f: impl FnOnce(&Stream) -> Result<T, Errno>) -> Result<T, Errno> {
        match &*self.state.borrow() {
            State::Connected(s, _) => f(s),
            _ => Err(Errno::ENOTCONN),
        }
    }
}

impl OpenFile for Socket {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        self.with_stream(|s| s.recv(buf, false))
    }

    fn write(&self, _ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        self.with_stream(|s| s.send(buf))
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn readied_by_host(&self) -> bool {
        self.host()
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
/// descriptors in `fds`.
pub struct Sockets {
    net: &'static Net,
    fds: &'static Fds,
    /// Destinations outside the VM this program may connect to.
    outbound: RefCell<Vec<&'static HostOutbound>>,
}

impl Sockets {
    /// Lives for the rest of the run.
    pub fn new(net: &'static Net, fds: &'static Fds) -> &'static Sockets {
        Box::leak(Box::new(Sockets {
            net,
            fds,
            outbound: RefCell::default(),
        }))
    }

    /// Lets this program connect to `dest`, a host name and port declared
    /// with [`outbound!`](crate::outbound), outside the VM, and nowhere
    /// else outside. The kernel resolves the name itself. The `Net`'s
    /// [`hosts_file`](Net::hosts_file) has the result, for the program's
    /// `/etc/hosts`. Panics without a network device; xtask gives the VM
    /// one for the declared destinations.
    pub fn allow_outbound(&self, dest: &'static HostOutbound) -> &Self {
        self.net.want_outbound(dest);
        self.outbound.borrow_mut().push(dest);
        self
    }

    /// True if this program may connect to `to` outside the VM.
    fn allows(&self, to: Addr) -> bool {
        self.outbound
            .borrow()
            .iter()
            .any(|d| d.port == to.port && self.net.resolves_to(d.host(), to.ip))
    }

    /// Registers every socket syscall of program `p` with these sockets:
    /// `socket`, `bind`, `listen`, `accept4`, `accept`, `connect`,
    /// `getsockname`, `getpeername`, `setsockopt`, `getsockopt`,
    /// `shutdown`, `sendto`, `recvfrom`, `socketpair`. Reading and writing
    /// go through the descriptor table (`fds.read()`, ...), registered
    /// separately.
    #[track_caller]
    pub fn register(&'static self, p: &Process) {
        purebin_machine::syscalls!(p, { SOCKET => self.socket() });
        self.register_but_socket(p);
    }

    /// As [`register`](Self::register), but a datagram socket (UDP) is
    /// refused with `EACCES`, as by a firewall, rather than UNSUPPORTED:
    /// for a program that only tries one, as glibc's DNS lookup does,
    /// which then fails at once and the program goes on without it.
    #[track_caller]
    pub fn register_tcp(&'static self, p: &Process) {
        let socket = self.socket();
        purebin_machine::syscalls!(p, {
            SOCKET => move |ctx, args| {
                if args[1] as u32 & !(SOCK_NONBLOCK | SOCK_CLOEXEC) == SOCK_DGRAM {
                    Err(Errno::EACCES)
                } else {
                    socket(ctx, args)
                }
            },
        });
        self.register_but_socket(p);
    }

    #[track_caller]
    fn register_but_socket(&'static self, p: &Process) {
        purebin_machine::syscalls!(p, {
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
            SOCKETPAIR  => self.socketpair(),
        });
    }

    /// The socket behind `fd`: `EBADF`, or `ENOTSOCK` for another file.
    fn sock(&self, fd: FdNum) -> Result<Rc<Socket>, Errno> {
        Ok(self.sock_open(fd)?.1)
    }

    /// The socket behind `fd` and its open file (with `O_NONBLOCK`).
    fn sock_open(&self, fd: FdNum) -> Result<(Rc<Open>, Rc<Socket>), Errno> {
        let open = self.fds.get(fd.raw())?;
        let s = (open.file.clone() as Rc<dyn Any>)
            .downcast::<Socket>()
            .map_err(|_| Errno::ENOTSOCK)?;
        Ok((open, s))
    }
}

/// Writes `addr` to a `sockaddr` buffer of `*len` bytes (truncated if
/// shorter) and sets `*len` to its full size, as Linux does.
fn put_addr(
    ctx: &mut Ctx<'_>,
    addr: Addr,
    out: UserPtr<u8>,
    len: UserPtr<u32>,
) -> Result<(), Errno> {
    if out.is_null() {
        return Ok(());
    }
    let room = len.read(ctx)? as usize;
    let s = addr.sockaddr();
    let n = room.min(s.len());
    out.write_from(ctx, &s[..n])?;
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
                return Err(ctx.unsupported(format_args!("socket type {kind} (only SOCK_STREAM)")));
            }
            if protocol != 0 && protocol != IPPROTO_TCP {
                return Err(Errno::EPROTONOSUPPORT);
            }
            this.fds.install(Socket::open(State::Fresh(None), typ), typ & SOCK_CLOEXEC != 0)
        }
    }

    handler! {
        /// `socketpair(domain, type, protocol, sv)`: two connected sockets
        /// (`AF_UNIX` + `SOCK_STREAM`, with `SOCK_NONBLOCK`/`SOCK_CLOEXEC`),
        /// their descriptors to `sv`. Other domains are `EOPNOTSUPP`,
        /// datagram pairs UNSUPPORTED.
        pub fn socketpair(this: &Sockets, ctx, domain: u32, typ: u32, protocol: u32, sv: UserPtr<[i32; 2]>) -> SysResult {
            if domain != AF_UNIX {
                return Err(Errno::EOPNOTSUPP);
            }
            let kind = typ & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
            if kind != SOCK_STREAM {
                return Err(ctx.unsupported(format_args!("socketpair type {kind} (only SOCK_STREAM)")));
            }
            if protocol != 0 {
                return Err(Errno::EPROTONOSUPPORT);
            }
            let none = Addr { ip: [0; 4], port: 0 };
            let (a, b) = Stream::pair(none, none);
            let cloexec = typ & SOCK_CLOEXEC != 0;
            let fa = this.fds.install(Socket::open(State::Connected(a, None), typ), cloexec)?;
            let fb = match this.fds.install(Socket::open(State::Connected(b, None), typ), cloexec) {
                Ok(fd) => fd,
                Err(e) => {
                    let _ = this.fds.remove(fa);
                    return Err(e);
                }
            };
            sv.write(ctx, [fa as i32, fb as i32])?;
            Ok(0)
        }
    }

    handler! {
        /// `bind(fd, addr, len)`: a local IPv4 address (127.x.x.x or
        /// 0.0.0.0) and a free port (0: one from 32768 up).
        pub fn bind(this: &Sockets, ctx, fd: FdNum, addr: UserPtr<u8>, len: u32) -> SysResult {
            let s = this.sock(fd)?;
            let addr = Addr::parse(&addr.to_vec(ctx, (len as usize).min(128))?)?;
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
            let (open, s) = this.sock_open(fd)?;
            let state = s.state.borrow();
            let State::Listening(port) = &*state else { return Err(Errno::EINVAL) };
            let Some((stream, peer, _)) = port.queue.borrow_mut().pop_front() else {
                drop(state);
                return Ok(open.or_wait(ctx, Err(Errno::EAGAIN))? as u64);
            };
            drop(state);
            put_addr(ctx, peer, addr, len)?;
            this.fds.install(Socket::open(State::Connected(stream, None), flags), flags & SOCK_CLOEXEC != 0)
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
            let to = Addr::parse(&addr.to_vec(ctx, (len as usize).min(128))?)?;
            let mut state = s.state.borrow_mut();
            // Its bound port, taken once the connection is made.
            let bound = |state: &mut State| match state {
                State::Fresh(bound) => bound.take(),
                _ => None,
            };
            if !matches!(*state, State::Fresh(_)) {
                return Err(Errno::EISCONN);
            }
            if !to.is_local() {
                // Outside the VM: only to an allowed destination.
                let host = this.net.host.get().filter(|_| this.allows(to)).ok_or(Errno::ENETUNREACH)?;
                let mine = host.connect(to)?;
                *state = State::Connected(mine, bound(&mut state));
                return Ok(0);
            }
            let listener = this.net.port(to.port).filter(|p| p.listening.get()).ok_or(Errno::ECONNREFUSED)?;
            // Our address: the bound one, or 127.0.0.1 and a free port.
            let bound = match bound(&mut state) {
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
            let (mut mine, theirs) = Stream::pair(local, remote);
            listener.queue.borrow_mut().push_back((theirs, local, Some(ctx.caller())));
            fd::readiness_changed();
            if listener.in_kernel.get() {
                mine.kernel = true;
                subsystem::poll_soon();
            }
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
                return Err(ctx.unsupported(format_args!("setsockopt level {level} option {name}")));
            }
            let v = value.to_vec(ctx, (len as usize).min(64))?;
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
                return Err(ctx.unsupported(format_args!("getsockopt level {level} option {name}")));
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
            value.write_from(ctx, &v[..n])?;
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
            let (open, s) = this.sock_open(fd)?;
            if flags & !(MSG_DONTWAIT | MSG_NOSIGNAL) != 0 {
                return Err(ctx.unsupported(format_args!("sendto flags {flags:#x}")));
            }
            if !addr.is_null() {
                return Err(Errno::EISCONN);
            }
            match buf.drain_to(ctx, len, |_, data| s.with_stream(|st| st.send(data))) {
                Err(Errno::EAGAIN) => Ok(wait_ready(ctx, open.nonblock() || flags & MSG_DONTWAIT != 0, s.host())? as u64),
                r => Ok(r? as u64),
            }
        }
    }

    handler! {
        /// `recvfrom(fd, buf, len, flags, addr, addrlen)`: `read` on a
        /// connected socket (`addr`, if given, gets the peer's address);
        /// flags `MSG_DONTWAIT`, `MSG_PEEK` (the bytes stay; npm's Node
        /// peeks at a byte of its registry connections); others
        /// UNSUPPORTED.
        pub fn recvfrom(this: &Sockets, ctx, fd: FdNum, buf: UserPtr<u8>, len: usize, flags: u32, addr: UserPtr<u8>, addrlen: UserPtr<u32>) -> SysResult {
            let (open, s) = this.sock_open(fd)?;
            if flags & !(MSG_DONTWAIT | MSG_PEEK) != 0 {
                return Err(ctx.unsupported(format_args!("recvfrom flags {flags:#x}")));
            }
            // One chunk: a peek must not see the same bytes twice, and a
            // shorter read than asked is fine.
            let recv = |_: &mut Ctx<'_>, out: &mut [u8]| s.with_stream(|st| st.recv(out, flags & MSG_PEEK != 0));
            let n = match buf.fill_from(ctx, len.min(purebin_machine::CHUNK), recv) {
                Err(Errno::EAGAIN) => return Ok(wait_ready(ctx, open.nonblock() || flags & MSG_DONTWAIT != 0, s.host())? as u64),
                r => r?,
            };
            let peer = s.with_stream(|st| Ok(st.peer))?;
            put_addr(ctx, peer, addr, addrlen)?;
            Ok(n as u64)
        }
    }
}

/// A port the kernel listens on itself ([`Net::listen_in_kernel`]).
#[doc(hidden)]
pub struct KernelListener {
    port: Rc<Port>,
}

impl KernelListener {
    /// The next waiting connection, if any. Never blocks.
    #[doc(hidden)]
    pub fn accept(&self) -> Option<KernelConn> {
        self.port
            .queue
            .borrow_mut()
            .pop_front()
            .map(|(stream, _, client)| KernelConn { stream, client })
    }
}

/// A connection the kernel serves itself: non-blocking byte I/O.
#[doc(hidden)]
pub struct KernelConn {
    stream: Stream,
    client: Option<&'static Process>,
}

impl KernelConn {
    /// The program that connected (none for a connection from the host).
    #[doc(hidden)]
    pub fn client(&self) -> Option<&'static Process> {
        self.client
    }

    /// Moves what the peer sent so far to `out`. False once the peer has
    /// closed its side.
    #[doc(hidden)]
    pub fn read(&self, out: &mut Vec<u8>) -> bool {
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

    /// Queues as much of `data` as fits and returns how much. A peer that
    /// stopped reading takes everything, dropped.
    #[doc(hidden)]
    pub fn write(&self, data: &[u8]) -> usize {
        match self.stream.send.send(data) {
            Ok(n) => n,
            Err(Errno::EAGAIN) => 0,
            Err(_) => data.len(), // EPIPE
        }
    }

    /// Ends what we send: the peer reads end of file after the rest.
    #[doc(hidden)]
    pub fn close(&self) {
        self.stream.shutdown_write();
    }
}

/// What serves a port ([`Net::serving`]): a tool's run, or a program
/// that says what it serves, such as the file tree program.
pub trait Server {
    /// True while it serves its current state. For a run, while its
    /// execution is the one for its inputs as they are.
    fn serving(&self) -> bool;
    /// What it serves: the same exactly when its answers are. For a run,
    /// its [`identity`](purebin_run::Run::identity). `None` while it can't
    /// be known.
    fn identity(&self) -> Option<String>;
    /// The node to advance while a client waits, such as a run.
    fn node(&'static self) -> Option<&'static dyn Node> {
        None
    }
}

/// A tool's run serves while its execution is current, and is what it
/// serves.
impl Server for Run {
    fn serving(&self) -> bool {
        self.execution_ready()
    }
    fn identity(&self) -> Option<String> {
        Run::identity(self)
    }
    fn node(&'static self) -> Option<&'static dyn Node> {
        Some(self)
    }
}

/// A port served ([`Net::serving`]).
pub struct Serving {
    net: &'static Net,
    port: u16,
    server: &'static dyn Server,
}

impl Node for Serving {
    fn ready(&self) -> bool {
        self.net.port(self.port).is_some_and(|p| p.listening.get()) && self.server.serving()
    }
    /// The server is needed while a client waits: a change of what a run
    /// read cancels its execution and starts another.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some(n) = self.server.node() {
            each(n);
        }
    }
}

impl Value for Serving {
    fn value(&self) -> Option<String> {
        let id = self.server.identity()?;
        Some(format!("serving {} {id}", self.port))
    }
}

/// A root with `/etc/hosts` once the names resolved ([`Net::with_hosts`]).
struct WithHosts {
    net: &'static Net,
    root: Tree,
    tree: OnceCell<Tree>,
}

impl Node for WithHosts {
    fn ready(&self) -> bool {
        self.net.outbound_resolved()
    }
    /// Waits for gvproxy's DNS.
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// The root alone until the names resolved.
impl Var for WithHosts {
    fn tree(&self) -> Tree {
        if !self.net.outbound_resolved() {
            return self.root.clone();
        }
        self.tree
            .get_or_init(|| {
                self.root
                    .file("/etc/hosts", purebin_machine::leak(self.net.hosts_file()))
            })
            .clone()
    }
}
