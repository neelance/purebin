//! Kernel for `threads`, a musl pthreads test of the library's thread
//! support (FP/SIMD and TLS across switches). See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/threads"), &["threads"]);

    // Static musl C.
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITEV          => sys::console::writev,
        EXIT_GROUP      => sys::process::exit,

        // pthread_create: thread stack with a guard page, signals blocked around clone.
        MMAP            => sys::mem::mmap,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => sys::ignore,
        // Shortcut: memory is never freed (stacks of joined threads).
        MUNMAP          => sys::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        CLONE           => sys::thread::clone,

        // Mutex, condition variable, join, thread exit, the test's yields and sleep.
        FUTEX           => sys::thread::futex,
        EXIT            => sys::thread::exit_thread,
        SCHED_YIELD     => sys::thread::sched_yield,
        NANOSLEEP       => sys::thread::nanosleep,
    });
}
