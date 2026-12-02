//! Kernel for `spin`: two threads that wait for each other by spinning on
//! a flag without syscalls. It finishes only because the timer preempts a
//! spinning thread (`purebin_machine::irq`, `thread::preempt`). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/spin"), &["spin"]);
    // Static musl C with pthreads.
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV         => purebin_posix::console::writev,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT       => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
        CLONE          => purebin_posix::thread::clone,
        FUTEX          => purebin_posix::thread::futex,
        EXIT           => purebin_posix::thread::exit_thread,
        NANOSLEEP      => purebin_posix::thread::nanosleep,
    });
    k.exit_code(p);
}
