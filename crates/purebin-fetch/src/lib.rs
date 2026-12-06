//! Files fetched from the internet, pinned by hash:
//! - [`download`]: single files, fetched by a restricted curl.
//! - [`nix`]: store paths and their closures from cache.nixos.org.
//! - [`mirror`]: a server's immutable files over plain HTTP in a `Net`,
//!   cached by URL.

#![no_std]

extern crate alloc;

pub mod download;
pub mod mirror;
pub mod nix;

use purebin_machine::Process;
use purebin_net::Sockets;
use purebin_posix::fd::Fds;
use purebin_posix::poll::Poll;
use purebin_posix::random::{Entropy, HostEntropy};
use purebin_posix::{thread, time};

/// Registers on `p` what an HTTPS client built on glibc and OpenSSL (curl,
/// git's helper) needs to fetch: its connections through `sockets`, to the
/// hosts the caller allowed; waiting on them (`ppoll`, `pselect6`, epoll,
/// an eventfd to wake itself); the host's clock, for certificate dates;
/// real randomness, for TLS keys; and threads.
pub fn https(
    p: &'static Process,
    fds: &'static Fds,
    sockets: &'static Sockets,
    entropy: &'static HostEntropy,
) {
    let entropy = Entropy::open(entropy);
    let poll = Poll::new(fds);
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => time::clock_gettime_host, // certificate dates
        GETTIMEOFDAY    => time::gettimeofday_host,
        GETRANDOM       => entropy.getrandom(),           // TLS keys
        SOCKET          => sockets.socket(),
        CONNECT         => sockets.connect(),
        SHUTDOWN        => sockets.shutdown(),
        SENDTO          => sockets.sendto(),
        RECVFROM        => sockets.recvfrom(),
        SETSOCKOPT      => sockets.setsockopt(),
        GETSOCKOPT      => sockets.getsockopt(), // SO_ERROR after a connect
        GETSOCKNAME     => sockets.getsockname(),
        GETPEERNAME     => sockets.getpeername(),
        PPOLL           => poll.ppoll(),
        PSELECT6        => poll.pselect6(),
        EVENTFD2        => poll.eventfd2(),
        CLONE           => thread::clone, // threads only
        CLONE3          => thread::clone3,
    });
}
