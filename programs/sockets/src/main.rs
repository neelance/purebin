//! Kernel for `sockets`: TCP between sockets in the kernel (`sys::net`),
//! checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sockets"), &["sockets"]);

    let fds = sys::fd::Fds::new();
    let poll = sys::poll::Poll::new(fds);
    // A network namespace, and this program's socket syscalls in it.
    let net = sys::net::Net::new();
    let sockets = sys::net::Sockets::new(net, fds);

    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());

    p.syscall(nr::SOCKET, sockets.socket());
    p.syscall(nr::BIND, sockets.bind());
    p.syscall(nr::LISTEN, sockets.listen());
    p.syscall(nr::ACCEPT4, sockets.accept4());
    p.syscall(nr::ACCEPT, sockets.accept());
    p.syscall(nr::CONNECT, sockets.connect());
    p.syscall(nr::GETSOCKNAME, sockets.getsockname());
    p.syscall(nr::GETPEERNAME, sockets.getpeername());
    p.syscall(nr::SETSOCKOPT, sockets.setsockopt());
    p.syscall(nr::GETSOCKOPT, sockets.getsockopt());
    p.syscall(nr::SHUTDOWN, sockets.shutdown());
    p.syscall(nr::SENDTO, sockets.sendto());
    p.syscall(nr::RECVFROM, sockets.recvfrom());
}
