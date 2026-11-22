//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/lua"), &["lua", "/bench.lua"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/bench.lua", include_bytes!("../files/bench.lua"));

    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    k.syscall(nr::MMAP, sys::mem::mmap);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MREMAP, sys::mem::mremap_copy);
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::READV, fds.readv());
    k.syscall(nr::LSEEK, fds.lseek());
    k.syscall(nr::CLOSE, fds.close());
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, fds.writev());
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
