//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/bench.lua"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/bench.lua", include_bytes!("../files/bench.lua"));

    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::MREMAP, sys::mem::mremap_copy);
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::READV, fds.readv());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
