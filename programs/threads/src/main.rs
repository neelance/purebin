//! Kernel for `threads`, a musl pthreads test of the library's thread
//! support (FP/SIMD and TLS across switches). See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/threads"),
        &["threads"],
    );

    // Static musl C.
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV         => purebin_posix::console::writev,

        // pthread_create: thread stack with a guard page, signals blocked around clone.
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT       => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
        CLONE          => purebin_posix::thread::clone,

        // Mutex, condition variable, join, thread exit, the test's yields and sleep.
        FUTEX          => purebin_posix::thread::futex,
        EXIT           => purebin_posix::thread::exit_thread,
        SCHED_YIELD    => purebin_posix::thread::sched_yield,
        NANOSLEEP      => purebin_posix::thread::nanosleep,
    });
    k.exit_code(p);
}
