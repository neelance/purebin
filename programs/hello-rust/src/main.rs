//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process, random, signal, time};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hello"),
        &["hello", "one", "two words"],
    );
    p.env(&["GREETING=hi there"]);

    // Startup: musl TLS, Rust's stdio check, SIGPIPE, stack-overflow handler.
    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        PPOLL          => console::ppoll_none_ready,
        RT_SIGACTION   => signal::rt_sigaction_ignore,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        SIGALTSTACK    => signal::sigaltstack_ignore,

        // Memory (musl's malloc uses brk and mmap).
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT       => purebin_posix::ignore,

        // Process features: output, HashMap seed, Instant, panic message.
        WRITE          => console::write,
        GETRANDOM      => random::getrandom,
        CLOCK_GETTIME  => time::clock_gettime,
        GETTID         => process::getpid,
    });
    p
}
