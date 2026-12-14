//! Kernel for `spin`: more threads than cores pass a turn around by
//! spinning on a shared word without syscalls. It finishes only because
//! the timer preempts a spinning thread (`purebin_machine::irq`,
//! `thread::preempt`). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process, signal, thread};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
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
        // The kernel's cores: one thread more than them spins.
        SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
    });
    p
}
