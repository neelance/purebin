//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(
        purebin::include_aligned!("../bin/hashfiles"),
        &["hashfiles", "/data/hello.txt", "/data/blob.bin", "/data/missing.bin"],
    );

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/hello.txt", include_bytes!("../files/hello.txt"));
    root.file("/data/blob.bin", include_bytes!("../files/blob.bin"));

    // Rust std startup (musl).
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        PPOLL           => sys::console::ppoll_none_ready,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        SIGALTSTACK     => sys::signal::sigaltstack_ignore,

        // Memory.
        BRK             => sys::mem::brk,
        MMAP            => sys::mem::mmap,
        MUNMAP          => sys::mem::munmap,
        MPROTECT        => sys::ignore,

        // Files.
        OPENAT          => files.openat(),
        FCNTL           => fds.fcntl(),
        FSTAT           => fds.fstat(),
        NEWFSTATAT      => files.newfstatat(),
        READ            => fds.read(),
        CLOSE           => fds.close(),

        // Output.
        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
}
