//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/hello"), &["hello", "one", "two words"]);
    p.env(&["GREETING=hi there"]);
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        WRITEV            => purebin_posix::console::writev,
        // Zig's malloc asks for the CPU count.
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        BRK               => purebin_posix::mem::brk,
        EXIT_GROUP        => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
