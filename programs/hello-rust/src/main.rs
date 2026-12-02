//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/hello"), &["hello", "one", "two words"]);
    p.env(&["GREETING=hi there"]);

    // Startup: musl TLS, Rust's stdio check, SIGPIPE, stack-overflow handler.
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        PPOLL           => purebin_posix::console::ppoll_none_ready,
        RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
        SIGALTSTACK     => purebin_posix::signal::sigaltstack_ignore,

        // Memory (musl's malloc uses brk and mmap).
        BRK             => purebin_posix::mem::brk,
        MMAP            => purebin_posix::mem::mmap,
        MUNMAP          => purebin_posix::mem::munmap,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => purebin_posix::ignore,

        // Process features: output, HashMap seed, Instant, panic message.
        WRITE           => purebin_posix::console::write,
        GETRANDOM       => purebin_posix::random::getrandom_deterministic,
        CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
        GETTID          => purebin_posix::process::getpid,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
