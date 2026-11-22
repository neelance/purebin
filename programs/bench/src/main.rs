//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/bench"), &["bench"]);

    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::console::writev);
    k.syscall(nr::GETPID, sys::process::getpid);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::MMAP, sys::mem::mmap);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
