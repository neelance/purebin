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
    k.file("/data/hello.txt", include_bytes!("../files/hello.txt"));
    k.file("/data/blob.bin", include_bytes!("../files/blob.bin"));

    // Rust std startup (musl).
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::PPOLL, sys::io::ppoll_none_ready);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Memory.
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MPROTECT, sys::ignore);

    // Files.
    k.syscall(nr::OPENAT, sys::fs::openat);
    k.syscall(nr::FCNTL, sys::io::fcntl_cloexec);
    k.syscall(nr::FSTAT, sys::fs::fstat);
    k.syscall(nr::NEWFSTATAT, sys::fs::newfstatat);
    k.syscall(nr::READ, sys::io::read);
    k.syscall(nr::CLOSE, sys::io::close);

    // Output.
    k.syscall(nr::WRITE, sys::io::write);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
