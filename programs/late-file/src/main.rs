//! Kernel for `late` (`user/late.rs`): a file whose bytes come late, as a
//! large result's from the action cache do, and a signal while the
//! program waits for them. The wait is a future (`Ctx::wait`), which a
//! signal doesn't interrupt. See NOTES.md.

#![no_std]
#![no_main]

use futures_util::FutureExt;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::{Bytes, Failure, Kernel, hash};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, TreeBuilder};
use purebin_posix::{fd, mem, process, signal};

purebin_machine::entry!(setup);

const SIGUSR1: u32 = 10;
/// After the bytes are first asked for: when the signal comes, and when
/// the bytes do (ns).
const SIGNAL_AFTER: u64 = 50_000_000;
const BYTES_AFTER: u64 = 100_000_000;

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(purebin_machine::include_aligned!("../bin/late"), &["late"]);
    // `abc`, BYTES_AFTER they're first asked for, and SIGUSR1 for the
    // process SIGNAL_AFTER then.
    let timer = Timer::new();
    let bytes = async move {
        let asked = uptime_ns();
        timer.until(asked + SIGNAL_AFTER).await;
        p.raise(SIGUSR1);
        timer.until(asked + BYTES_AFTER).await;
        Ok(Bytes::from_static(b"abc"))
    };
    let mut b = TreeBuilder::new();
    b.file_fetched("/late/f", 3, hash::sha256(b"abc"), bytes.boxed_local().shared());
    let fds = Fds::new(p);
    let files = Files::new(fds, b.finish());
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT         => files.openat(),
        RT_SIGACTION   => signal::rt_sigaction,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        RT_SIGRETURN   => signal::rt_sigreturn,
    });
    p
}
