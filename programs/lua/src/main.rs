//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/main.lua", "/data/words.txt"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/main.lua", include_bytes!("../files/main.lua"));
    root.file("/data/words.txt", include_bytes!("../files/words.txt"));
    fds.stdin(b"hello from stdin\n");

    // Startup (musl + Zig's malloc) and Lua's random seed (time of day).
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,

        // Memory. Shortcut: never freed; Lua needs well under 1 MiB here.
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::ignore,

        // Files: the script, the data file, stdin.
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),

        // lua.c installs a SIGINT handler while the script runs.
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,

        // Output.
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
}
