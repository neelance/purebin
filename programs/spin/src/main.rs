//! Kernel for `spin`: two threads that wait for each other by spinning on
//! a flag without syscalls. It finishes only because the timer preempts a
//! spinning thread (`purebin_machine::irq`, `thread::preempt`). See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::{console, mem, process, signal, thread};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let p = k.process(purebin_machine::include_aligned!("../bin/spin"), &["spin"]);
    // Static musl C with pthreads.
    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV         => console::writev,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT       => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        CLONE          => thread::clone,
        FUTEX          => thread::futex,
        EXIT           => thread::exit_thread,
        NANOSLEEP      => thread::nanosleep,
    });
    p
}
