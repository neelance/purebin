//! Kernel for `threads`, a musl pthreads test of the library's thread
//! support (FP/SIMD and TLS across switches). See NOTES.md for the
//! shortcuts.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process, signal, thread};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/threads"),
        &["threads"],
    );

    // Static musl C.
    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV         => console::writev,

        // pthread_create: a thread stack with a guard page, signals blocked
        // around clone.
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT       => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        CLONE          => thread::clone,

        // Mutex, condition variable, join, thread exit, the test's yields and sleep.
        FUTEX          => thread::futex,
        EXIT           => thread::exit_thread,
        SCHED_YIELD    => thread::sched_yield,
        NANOSLEEP      => thread::nanosleep,
    });
    p
}
