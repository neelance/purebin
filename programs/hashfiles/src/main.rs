//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(
        include_bytes!("../bin/hashfiles"),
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
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::PPOLL, sys::console::ppoll_none_ready);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Memory.
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, sys::mem::mmap);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MPROTECT, sys::ignore);

    // Files.
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::FCNTL, fds.fcntl());
    k.syscall(nr::FSTAT, fds.fstat());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::CLOSE, fds.close());

    // Output.
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
