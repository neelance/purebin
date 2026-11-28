//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/bench"), &["bench"]);

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => sys::console::writev,
        GETPID            => sys::process::getpid,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
