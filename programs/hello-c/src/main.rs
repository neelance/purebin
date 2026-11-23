//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::{Kernel, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello"), &["hello", "one", "two words"]);
    p.env(&["GREETING=hi there"]);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => sys::console::writev,
        // Zig's malloc asks for the CPU count.
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        // Shortcut: memory is never freed; the program allocates < 1 MiB.
        MUNMAP            => sys::ignore,
        BRK               => sys::mem::brk,
        EXIT_GROUP        => sys::process::exit,
    });
}
