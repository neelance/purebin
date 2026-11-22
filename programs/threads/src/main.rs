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
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, sys::console::writev);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);

    // pthread_create: thread stack with a guard page, signals blocked around clone.
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed (stacks of joined threads).
    p.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: no signal is ever delivered.
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::CLONE, sys::thread::clone);

    // Mutex, condition variable, join, thread exit, the test's yields and sleep.
    p.syscall(nr::FUTEX, sys::thread::futex);
    p.syscall(nr::EXIT, sys::thread::exit_thread);
    p.syscall(nr::SCHED_YIELD, sys::thread::sched_yield);
    p.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
}
