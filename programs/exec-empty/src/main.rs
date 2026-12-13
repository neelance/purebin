//! Kernel that starts processes from an empty one: `Program::empty`
//! makes a process with its image set up but nothing loaded, frozen, and
//! each `Stopped::exec` of it is a fork that loads `pid`, which exits
//! with its pid. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, Process, println};
use purebin_posix::{mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let pid = k.program("pid", purebin_machine::include_aligned!("../bin/pid"));
    async move {
        let empty = pid.empty(&["pid"], syscalls);
        // Two at once: each in a domain of its own, forked from the empty
        // one's, so each keeps its pid.
        let a = empty.exec(&["pid"], syscalls, |_| {});
        let b = empty.exec(&["pid"], syscalls, |_| {});
        let pids = (a.await, b.await);
        a.release();
        b.release();
        // Again, after both were released: their slots and images reused.
        let c = empty.exec(&["pid"], syscalls, |_| {});
        let pid = c.await;
        c.release();
        println!("pids {} {} {pid}", pids.0, pids.1);
        0
    }
}

/// What `pid` (musl) calls.
fn syscalls(p: &'static Process) {
    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        GETPID => process::getpid,
    });
}
