//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin::include_aligned!("../bin/bench"), &["bench"]);

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        WRITEV            => purebin_posix::console::writev,
        GETPID            => purebin_posix::process::getpid,
        CLOCK_GETTIME     => purebin_posix::time::clock_gettime,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        EXIT_GROUP        => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
