//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process, signal, thread, time};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/bench"),
        &["bench"],
    );

    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV        => console::writev,
        GETPID        => process::getpid,
        CLOCK_GETTIME => time::clock_gettime,
        // Threads (musl's pthreads). Shortcuts: guard pages aren't
        // enforced, no signal is ever delivered.
        MPROTECT       => purebin_posix::ignore,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        CLONE          => thread::clone,
        FUTEX          => thread::futex,
        EXIT           => thread::exit_thread,
        SCHED_YIELD    => thread::sched_yield,
    });
    p
}
