//! Kernel for `sockets`: TCP between sockets in the kernel (`purebin_net`),
//! checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sockets"), &["sockets"]);

    let fds = sys::fd::Fds::new();
    let poll = sys::poll::Poll::new(fds);
    // A network namespace, and this program's socket syscalls in it.
    let net = purebin_net::Net::new();
    let sockets = purebin_net::Sockets::new(net, fds);

    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        EXIT_GROUP      => sys::process::exit,
        WRITEV          => fds.writev(),
        WRITE           => fds.write(),
        READ            => fds.read(),
        CLOSE           => fds.close(),
        FCNTL           => fds.fcntl(),
        FSTAT           => fds.fstat(),
        EPOLL_CREATE1   => poll.epoll_create1(),
        EPOLL_CTL       => poll.epoll_ctl(),
        EPOLL_PWAIT     => poll.epoll_pwait(),

        SOCKET          => sockets.socket(),
        BIND            => sockets.bind(),
        LISTEN          => sockets.listen(),
        ACCEPT4         => sockets.accept4(),
        ACCEPT          => sockets.accept(),
        CONNECT         => sockets.connect(),
        GETSOCKNAME     => sockets.getsockname(),
        GETPEERNAME     => sockets.getpeername(),
        SETSOCKOPT      => sockets.setsockopt(),
        GETSOCKOPT      => sockets.getsockopt(),
        SHUTDOWN        => sockets.shutdown(),
        SENDTO          => sockets.sendto(),
        RECVFROM        => sockets.recvfrom(),
    });
}
