//! TCP over loopback in one process: binding, refused and in-use ports,
//! listen/connect/accept, addresses, epoll readiness, data both ways,
//! shutdown, close, non-blocking calls, socket options, a bigger transfer.
//! Prints what happened, so the output can be compared with Linux.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_void};
use core::ptr::null_mut;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

type SocklenT = u32;

#[repr(C)]
struct in_addr {
    s_addr: u32,
}

#[repr(C)]
struct sockaddr_in {
    sin_family: u16,
    sin_port: u16,
    sin_addr: in_addr,
    sin_zero: [u8; 8],
}

/// `struct epoll_event`: not packed on aarch64, `data` at offset 8.
#[repr(C)]
struct epoll_event {
    events: u32,
    data: u64,
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

/// `struct stat` (musl, arch/aarch64/bits/stat.h).
#[cfg(target_arch = "aarch64")]
#[repr(C)]
struct stat {
    st_dev: u64,
    st_ino: u64,
    st_mode: c_uint,
    st_nlink: c_uint,
    st_uid: c_uint,
    st_gid: c_uint,
    st_rdev: u64,
    __pad: u64,
    st_size: i64,
    st_blksize: c_int,
    __pad2: c_int,
    st_blocks: i64,
    st_atim: timespec,
    st_mtim: timespec,
    st_ctim: timespec,
    __unused: [c_uint; 2],
}

/// musl's `struct stat` for x86_64 (arch/x86_64/bits/stat.h).
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct stat {
    st_dev: u64,
    st_ino: u64,
    st_nlink: u64,
    st_mode: c_uint,
    st_uid: c_uint,
    st_gid: c_uint,
    __pad0: c_uint,
    st_rdev: u64,
    st_size: i64,
    st_blksize: i64,
    st_blocks: i64,
    st_atim: timespec,
    st_mtim: timespec,
    st_ctim: timespec,
    __unused: [i64; 3],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn strerror(e: c_int) -> *const c_char;
    fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int;
    fn htons(v: u16) -> u16;
    fn ntohs(v: u16) -> u16;
    fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
    fn inet_ntop(af: c_int, src: *const c_void, dst: *mut c_char, size: SocklenT) -> *const c_char;
    fn signal(sig: c_int, handler: usize) -> usize;
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, addr: *const sockaddr_in, len: SocklenT) -> c_int;
    fn listen(fd: c_int, backlog: c_int) -> c_int;
    fn connect(fd: c_int, addr: *const sockaddr_in, len: SocklenT) -> c_int;
    fn accept4(fd: c_int, addr: *mut sockaddr_in, len: *mut SocklenT, flags: c_int) -> c_int;
    fn getsockname(fd: c_int, addr: *mut sockaddr_in, len: *mut SocklenT) -> c_int;
    fn getpeername(fd: c_int, addr: *mut sockaddr_in, len: *mut SocklenT) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, v: *const c_void, len: SocklenT) -> c_int;
    fn getsockopt(
        fd: c_int,
        level: c_int,
        name: c_int,
        v: *mut c_void,
        len: *mut SocklenT,
    ) -> c_int;
    fn send(fd: c_int, buf: *const c_void, n: usize, flags: c_int) -> isize;
    fn recv(fd: c_int, buf: *mut c_void, n: usize, flags: c_int) -> isize;
    fn recvfrom(
        fd: c_int,
        buf: *mut c_void,
        n: usize,
        flags: c_int,
        addr: *mut sockaddr_in,
        len: *mut SocklenT,
    ) -> isize;
    fn shutdown(fd: c_int, how: c_int) -> c_int;
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(ep: c_int, op: c_int, fd: c_int, ev: *mut epoll_event) -> c_int;
    fn epoll_wait(ep: c_int, ev: *mut epoll_event, n: c_int, timeout: c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn fstat(fd: c_int, st: *mut stat) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

const AF_INET: c_int = 2;
const SOCK_STREAM: c_int = 1;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2000000;
const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const SO_TYPE: c_int = 3;
const SO_ERROR: c_int = 4;
const SO_ACCEPTCONN: c_int = 30;
const IPPROTO_TCP: c_int = 6;
const TCP_NODELAY: c_int = 1;
const MSG_DONTWAIT: c_int = 0x40;
const SHUT_WR: c_int = 1;
const SIGPIPE: c_int = 13;
const SIG_IGN: usize = 1;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0o4000;
const S_IFMT: c_uint = 0o170000;
const S_IFSOCK: c_uint = 0o140000;
const EPOLL_CLOEXEC: c_int = 0o2000000;
const EPOLL_CTL_ADD: c_int = 1;
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDHUP: u32 = 0x2000;
const EINPROGRESS: c_int = 115;

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

unsafe fn addr(ip: *const c_char, port: c_int) -> sockaddr_in {
    unsafe {
        let mut a = sockaddr_in {
            sin_family: AF_INET as u16,
            sin_port: htons(port as u16),
            sin_addr: in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        inet_pton(AF_INET, ip, (&raw mut a.sin_addr).cast());
        a
    }
}

unsafe fn result(what: *const c_char, r: c_int) {
    unsafe {
        printf(
            c"%s: %s\n".as_ptr(),
            what,
            if r < 0 {
                strerror(errno())
            } else {
                c"ok".as_ptr()
            },
        );
    }
}

unsafe fn port_of(fd: c_int, peer: c_int) -> c_int {
    unsafe {
        let mut a: sockaddr_in = core::mem::zeroed();
        let mut len = size_of::<sockaddr_in>() as SocklenT;
        if (if peer != 0 {
            getpeername(fd, &mut a, &mut len)
        } else {
            getsockname(fd, &mut a, &mut len)
        }) < 0
        {
            return -errno();
        }
        ntohs(a.sin_port) as c_int
    }
}

unsafe fn show_addr(what: *const c_char, fd: c_int, peer: c_int) {
    unsafe {
        let mut a: sockaddr_in = core::mem::zeroed();
        let mut len = size_of::<sockaddr_in>() as SocklenT;
        let r = if peer != 0 {
            getpeername(fd, &mut a, &mut len)
        } else {
            getsockname(fd, &mut a, &mut len)
        };
        if r < 0 {
            printf(c"%s: %s\n".as_ptr(), what, strerror(errno()));
            return;
        }
        let mut ip = [0 as c_char; 16];
        inet_ntop(
            AF_INET,
            (&raw const a.sin_addr).cast(),
            ip.as_mut_ptr(),
            ip.len() as SocklenT,
        );
        let port = ntohs(a.sin_port) as c_int;
        if (32768..=60999).contains(&port) {
            printf(
                c"%s: %s, an ephemeral port (len %u)\n".as_ptr(),
                what,
                ip.as_ptr(),
                len,
            );
        } else {
            printf(
                c"%s: %s:%d (len %u)\n".as_ptr(),
                what,
                ip.as_ptr(),
                port,
                len,
            );
        }
    }
}

unsafe fn show_events(what: *const c_char, ep: c_int) {
    unsafe {
        let mut ev: [epoll_event; 4] = core::mem::zeroed();
        let n = epoll_wait(ep, ev.as_mut_ptr(), 4, 0);
        printf(c"%s: %d ready".as_ptr(), what, n);
        for i in 0..n.max(0) as usize {
            let e = &ev[i];
            let flag = |bit: u32, s: &'static core::ffi::CStr| {
                if e.events & bit != 0 { s } else { c"" }.as_ptr()
            };
            printf(
                c" [fd %d:%s%s%s%s]".as_ptr(),
                e.data as c_int,
                flag(EPOLLIN, c" IN"),
                flag(EPOLLOUT, c" OUT"),
                flag(EPOLLRDHUP, c" RDHUP"),
                flag(EPOLLHUP, c" HUP"),
            );
        }
        printf(c"\n".as_ptr());
    }
}

unsafe fn watch(ep: c_int, fd: c_int, events: c_uint) {
    unsafe {
        let mut ev = epoll_event {
            events,
            data: fd as u32 as u64,
        };
        epoll_ctl(ep, EPOLL_CTL_ADD, fd, &mut ev);
    }
}

unsafe fn get_int(fd: c_int, level: c_int, name: c_int) -> c_int {
    unsafe {
        let mut v: c_int = -1;
        let mut len = size_of::<c_int>() as SocklenT;
        if getsockopt(fd, level, name, (&raw mut v).cast(), &mut len) < 0 {
            return -errno();
        }
        v
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        signal(SIGPIPE, SIG_IGN);
        let mut buf = [0 as c_char; 64];
        let buf_len = buf.len();
        let buf = buf.as_mut_ptr();
        let a_len = size_of::<sockaddr_in>() as SocklenT;

        let srv = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
        let mut st: stat = core::mem::zeroed();
        fstat(srv, &mut st);
        let mut st2: stat = core::mem::zeroed();
        fstat(srv, &mut st2);
        printf(
            c"socket: fd %d, a socket: %s, same inode at each fstat: %s\n".as_ptr(),
            srv,
            if st.st_mode & S_IFMT == S_IFSOCK {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
            if st.st_ino == st2.st_ino {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
        );
        show_addr(c"unbound getsockname".as_ptr(), srv, 0);
        let one: c_int = 1;
        result(
            c"setsockopt SO_REUSEADDR".as_ptr(),
            setsockopt(
                srv,
                SOL_SOCKET,
                SO_REUSEADDR,
                (&raw const one).cast(),
                size_of::<c_int>() as SocklenT,
            ),
        );
        printf(
            c"SO_REUSEADDR: %d, SO_TYPE: %d, SO_ERROR: %d, SO_ACCEPTCONN: %d\n".as_ptr(),
            get_int(srv, SOL_SOCKET, SO_REUSEADDR),
            get_int(srv, SOL_SOCKET, SO_TYPE),
            get_int(srv, SOL_SOCKET, SO_ERROR),
            get_int(srv, SOL_SOCKET, SO_ACCEPTCONN),
        );
        let mut a = addr(c"10.1.2.3".as_ptr(), 8080);
        result(c"bind 10.1.2.3:8080".as_ptr(), bind(srv, &a, a_len));
        a = addr(c"127.0.0.1".as_ptr(), 8080);
        result(c"bind 127.0.0.1:8080".as_ptr(), bind(srv, &a, a_len));
        let other = socket(AF_INET, SOCK_STREAM, 0);
        a = addr(c"0.0.0.0".as_ptr(), 8080);
        result(c"bind 0.0.0.0:8080 again".as_ptr(), bind(other, &a, a_len));
        a = addr(c"127.0.0.1".as_ptr(), 8081);
        result(
            c"connect to 8081 (nobody listens)".as_ptr(),
            connect(other, &a, a_len),
        );
        close(other);
        result(c"listen".as_ptr(), listen(srv, 16));
        show_addr(c"listening getsockname".as_ptr(), srv, 0);
        printf(
            c"SO_ACCEPTCONN: %d\n".as_ptr(),
            get_int(srv, SOL_SOCKET, SO_ACCEPTCONN),
        );
        result(
            c"read from the listener".as_ptr(),
            read(srv, buf.cast(), buf_len) as c_int,
        );

        fcntl(srv, F_SETFL, O_NONBLOCK);
        result(
            c"accept4 with none waiting (non-blocking)".as_ptr(),
            accept4(srv, null_mut(), null_mut(), 0),
        );
        let ep = epoll_create1(EPOLL_CLOEXEC);
        watch(ep, srv, EPOLLIN);
        show_events(c"epoll, nothing waiting".as_ptr(), ep);

        let cli = socket(AF_INET, SOCK_STREAM, 0);
        result(
            c"read before connecting".as_ptr(),
            read(cli, buf.cast(), buf_len) as c_int,
        );
        show_addr(c"getpeername before connecting".as_ptr(), cli, 1);
        a = addr(c"127.0.0.1".as_ptr(), 8080);
        result(c"connect to 8080".as_ptr(), connect(cli, &a, a_len));
        result(c"connect again".as_ptr(), connect(cli, &a, a_len));
        show_addr(c"client getsockname".as_ptr(), cli, 0);
        show_addr(c"client getpeername".as_ptr(), cli, 1);
        show_events(c"epoll, a connection waiting".as_ptr(), ep);

        let mut peer: sockaddr_in = core::mem::zeroed();
        let mut plen = size_of::<sockaddr_in>() as SocklenT;
        let conn = accept4(srv, &mut peer, &mut plen, SOCK_CLOEXEC);
        printf(
            c"accept4: fd %d, peer is the client: %s, addrlen %u\n".as_ptr(),
            conn,
            if ntohs(peer.sin_port) as c_int == port_of(cli, 0) {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
            plen,
        );
        show_addr(c"accepted getsockname".as_ptr(), conn, 0);
        printf(
            c"accepted getpeername is the client: %s\n".as_ptr(),
            if port_of(conn, 1) == port_of(cli, 0) {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
        );
        show_events(c"epoll, after accepting".as_ptr(), ep);

        // Data both ways.
        watch(ep, conn, EPOLLIN | EPOLLRDHUP);
        show_events(c"epoll on the connection, nothing sent".as_ptr(), ep);
        printf(
            c"write: %zd\n".as_ptr(),
            write(cli, c"hello".as_ptr().cast(), 5),
        );
        show_events(c"epoll after the client wrote".as_ptr(), ep);
        let mut n = read(conn, buf.cast(), buf_len);
        printf(c"server read: %zd \"%.*s\"\n".as_ptr(), n, n as c_int, buf);
        printf(
            c"send: %zd\n".as_ptr(),
            send(conn, c"world!".as_ptr().cast(), 6, 0),
        );
        n = recv(cli, buf.cast(), 3, 0);
        printf(
            c"client recv 3: %zd \"%.*s\"\n".as_ptr(),
            n,
            n as c_int,
            buf,
        );
        n = recvfrom(cli, buf.cast(), buf_len, 0, null_mut(), null_mut());
        printf(
            c"client recvfrom: %zd \"%.*s\"\n".as_ptr(),
            n,
            n as c_int,
            buf,
        );
        result(
            c"recv with nothing there (MSG_DONTWAIT)".as_ptr(),
            recv(cli, buf.cast(), buf_len, MSG_DONTWAIT) as c_int,
        );
        fcntl(cli, F_SETFL, O_NONBLOCK);
        result(
            c"read with nothing there (O_NONBLOCK)".as_ptr(),
            read(cli, buf.cast(), buf_len) as c_int,
        );

        // Half close: the server reads end of file but can still write.
        result(
            c"shutdown(client, SHUT_WR)".as_ptr(),
            shutdown(cli, SHUT_WR),
        );
        show_events(c"epoll after the client's SHUT_WR".as_ptr(), ep);
        printf(
            c"server read: %zd\n".as_ptr(),
            read(conn, buf.cast(), buf_len),
        );
        printf(
            c"server write after it: %zd\n".as_ptr(),
            write(conn, c"bye".as_ptr().cast(), 3),
        );
        n = read(cli, buf.cast(), buf_len);
        printf(c"client read: %zd \"%.*s\"\n".as_ptr(), n, n as c_int, buf);
        result(
            c"client write after SHUT_WR".as_ptr(),
            write(cli, c"x".as_ptr().cast(), 1) as c_int,
        );
        close(conn);
        printf(
            c"client read after the server closed: %zd\n".as_ptr(),
            read(cli, buf.cast(), buf_len),
        );
        close(cli);

        // A bigger transfer, non-blocking on both ends.
        let c2 = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
        let nd: c_int = 1;
        result(
            c"setsockopt TCP_NODELAY".as_ptr(),
            setsockopt(
                c2,
                IPPROTO_TCP,
                TCP_NODELAY,
                (&raw const nd).cast(),
                size_of::<c_int>() as SocklenT,
            ),
        );
        printf(
            c"TCP_NODELAY: %d\n".as_ptr(),
            get_int(c2, IPPROTO_TCP, TCP_NODELAY),
        );
        let mut r = connect(c2, &a, a_len);
        if r < 0 && errno() == EINPROGRESS {
            // Linux finishes the handshake right away over loopback.
            let w = epoll_create1(0);
            watch(w, c2, EPOLLOUT);
            let mut ev: epoll_event = core::mem::zeroed();
            epoll_wait(w, &mut ev, 1, 1000);
            close(w);
            r = get_int(c2, SOL_SOCKET, SO_ERROR);
        }
        printf(
            c"non-blocking connect: %s\n".as_ptr(),
            if r == 0 {
                c"connected".as_ptr()
            } else {
                strerror(if r < 0 { errno() } else { r })
            },
        );
        let s2 = accept4(srv, null_mut(), null_mut(), SOCK_NONBLOCK);
        const BIG: usize = 100000;
        static mut BIG_BUF: [c_char; BIG] = [0; BIG];
        static mut GOT: [c_char; BIG] = [0; BIG];
        let big = (&raw mut BIG_BUF).cast::<c_char>();
        let got = (&raw mut GOT).cast::<c_char>();
        for i in 0..BIG as c_int {
            *big.add(i as usize) = (i * 7 + i / 251) as c_char;
        }
        let (mut sent, mut recvd): (usize, usize) = (0, 0);
        while recvd < BIG {
            if sent < BIG {
                let k = write(c2, big.add(sent).cast(), BIG - sent);
                if k > 0 {
                    sent += k as usize;
                }
            }
            let k = read(s2, got.add(recvd).cast(), BIG - recvd);
            if k > 0 {
                recvd += k as usize;
            }
        }
        printf(
            c"transfer: %zu bytes sent, %zu received, same: %s\n".as_ptr(),
            sent,
            recvd,
            if memcmp(big.cast(), got.cast(), BIG) == 0 {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
        );
        close(c2);
        close(s2);

        // Free ports: bind to port 0, listen without bind.
        let p0 = socket(AF_INET, SOCK_STREAM, 0);
        a = addr(c"127.0.0.1".as_ptr(), 0);
        result(c"bind 127.0.0.1:0".as_ptr(), bind(p0, &a, a_len));
        show_addr(c"its getsockname".as_ptr(), p0, 0);
        let l0 = socket(AF_INET, SOCK_STREAM, 0);
        result(c"listen without bind".as_ptr(), listen(l0, 1));
        show_addr(c"its getsockname".as_ptr(), l0, 0);
        close(srv);
        let again = socket(AF_INET, SOCK_STREAM, 0);
        a = addr(c"127.0.0.1".as_ptr(), 8080);
        result(
            c"bind 8080 after closing the listener".as_ptr(),
            bind(again, &a, a_len),
        );
        0
    }
}
