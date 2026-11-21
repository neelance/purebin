//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/lua"), &["lua", "/bench.lua"]);
    k.file("/bench.lua", include_bytes!("../files/bench.lua"));

    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MREMAP, sys::mem::mremap_copy);
    k.syscall(nr::OPENAT, sys::fs::openat);
    k.syscall(nr::READ, sys::io::read);
    k.syscall(nr::READV, sys::io::readv);
    k.syscall(nr::LSEEK, sys::io::lseek);
    k.syscall(nr::CLOSE, sys::io::close);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::io::writev);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
