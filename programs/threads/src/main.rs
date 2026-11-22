//! Kernel for `threads`, a musl pthreads test of the library's thread
//! support (FP/SIMD and TLS across switches). See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/threads"), &["threads"]);

    // Static musl C.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::io::writev);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);

    // pthread_create: thread stack with a guard page, signals blocked around clone.
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    k.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed (stacks of joined threads).
    k.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: no signal is ever delivered.
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::CLONE, sys::thread::clone);

    // Mutex, condition variable, join, thread exit, the test's yields and sleep.
    k.syscall(nr::FUTEX, sys::thread::futex);
    k.syscall(nr::EXIT, sys::thread::exit_thread);
    k.syscall(nr::SCHED_YIELD, sys::thread::sched_yield);
    k.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
}
