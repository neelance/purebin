//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/bench.lua"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    root.file("/bench.lua", include_bytes!("../files/bench.lua"));

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        MREMAP            => sys::mem::mremap_copy,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
