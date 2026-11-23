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
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        PPOLL           => sys::console::ppoll_none_ready,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        SIGALTSTACK     => sys::signal::sigaltstack_ignore,

        // Memory (musl's malloc uses brk and mmap).
        BRK             => sys::mem::brk,
        MMAP            => sys::mem::mmap,
        // Shortcut: memory is never freed; the program needs ~5 MiB.
        MUNMAP          => sys::ignore,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => sys::ignore,

        // Program features: output, HashMap seed, Instant, panic message.
        WRITE           => sys::console::write,
        GETRANDOM       => sys::random::getrandom_deterministic,
        CLOCK_GETTIME   => sys::time::clock_gettime,
        GETTID          => sys::process::getpid,
        EXIT_GROUP      => sys::process::exit,
    });
}
