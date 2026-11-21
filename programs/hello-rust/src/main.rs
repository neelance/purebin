//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello", "one", "two words"]);
    k.env(&["GREETING=hi there"]);

    // Startup: musl TLS, Rust's stdio check, SIGPIPE, stack-overflow handler.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::PPOLL, sys::io::ppoll_none_ready);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Memory (musl's malloc uses brk and mmap).
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    // Shortcut: memory is never freed; the program needs ~5 MiB.
    k.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    k.syscall(nr::MPROTECT, sys::ignore);

    // Program features: output, HashMap seed, Instant, panic message.
    k.syscall(nr::WRITE, sys::io::write);
    k.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    k.syscall(nr::GETTID, sys::process::getpid);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
