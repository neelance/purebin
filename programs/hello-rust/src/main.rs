//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello"), &["hello", "one", "two words"]);
    p.env(&["GREETING=hi there"]);

    // Startup: musl TLS, Rust's stdio check, SIGPIPE, stack-overflow handler.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::PPOLL, sys::console::ppoll_none_ready);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Memory (musl's malloc uses brk and mmap).
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed; the program needs ~5 MiB.
    p.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    p.syscall(nr::MPROTECT, sys::ignore);

    // Program features: output, HashMap seed, Instant, panic message.
    p.syscall(nr::WRITE, sys::console::write);
    p.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    p.syscall(nr::GETTID, sys::process::getpid);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
