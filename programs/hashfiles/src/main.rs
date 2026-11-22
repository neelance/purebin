//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(
        purebin::include_aligned!("../bin/hashfiles"),
        &["hashfiles", "/data/hello.txt", "/data/blob.bin", "/data/missing.bin"],
    );

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/hello.txt", include_bytes!("../files/hello.txt"));
    root.file("/data/blob.bin", include_bytes!("../files/blob.bin"));

    // Rust std startup (musl).
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::PPOLL, sys::console::ppoll_none_ready);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Memory.
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::MPROTECT, sys::ignore);

    // Files.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::CLOSE, fds.close());

    // Output.
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
