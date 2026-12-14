//! Kernel for `sockets`: TCP between sockets in the kernel (`purebin_net`),
//! checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::poll::Poll;
use purebin_posix::{fd, process, signal};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/sockets"),
        &["sockets"],
    );

    let fds = Fds::new(p);
    let poll = Poll::new(fds);
    // A network namespace, and this program's socket syscalls in it.
    let net = Net::new();
    let sockets = Sockets::new(net, fds);

    process::startup(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        RT_SIGACTION => signal::rt_sigaction_ignore,
        FCNTL        => fds.fcntl(),
        FSTAT        => fds.fstat(),

        SOCKET       => sockets.socket(),
        BIND         => sockets.bind(),
        LISTEN       => sockets.listen(),
        ACCEPT4      => sockets.accept4(),
        ACCEPT       => sockets.accept(),
        CONNECT      => sockets.connect(),
        GETSOCKNAME  => sockets.getsockname(),
        GETPEERNAME  => sockets.getpeername(),
        SETSOCKOPT   => sockets.setsockopt(),
        GETSOCKOPT   => sockets.getsockopt(),
        SHUTDOWN     => sockets.shutdown(),
        SENDTO       => sockets.sendto(),
        RECVFROM     => sockets.recvfrom(),
    });
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    p
}
