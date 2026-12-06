//! Kernel for `sockets`: TCP between sockets in the kernel (`purebin_net`),
//! checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/sockets"),
        &["sockets"],
    );

    let fds = purebin_posix::fd::Fds::new(p);
    let poll = purebin_posix::poll::Poll::new(fds);
    // A network namespace, and this program's socket syscalls in it.
    let net = purebin_net::Net::new();
    let sockets = purebin_net::Sockets::new(net, fds);

    purebin_posix::process::startup(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        RT_SIGACTION => purebin_posix::signal::rt_sigaction_ignore,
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
    k.exit_code(p);
}
