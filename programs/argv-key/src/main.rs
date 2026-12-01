//! Kernel for runs of a tool that differ only in their arguments: `a`
//! and `b` are runs of the tool "echo" with argv `one` and `two` and
//! nothing else to read. Arguments are part of what a run does, so `b`
//! must execute, not be `a`'s cache hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::Var;
use sys::run::Tool;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    // "echo" (`user/echo.c`): its argument into `/out/said.txt`; no
    // inputs, its root a scratch tree.
    let echo = Tool::new(k, "echo", purebin::include_aligned!("../bin/echo"), &[], c_syscalls);
    let a = echo.run(&["echo", "one"], &[]);
    let b = echo.run(&["echo", "two"], &[]);
    // The output: both runs' statuses (b's output, read below).
    let ran = purebin::exit_code::first_failure(&[a, b]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        let said = b.output().tree().read("/out/said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!("b said: {}", core::str::from_utf8(said).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits());
    }));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin::Process, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        IOCTL           => sys::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        WRITEV          => fds.writev(),
        CLOSE           => fds.close(),
        MMAP            => sys::mem::mmap,
        MUNMAP          => sys::mem::munmap,
        EXIT_GROUP      => sys::process::exit,
    });
}
