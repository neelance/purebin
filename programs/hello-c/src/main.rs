//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello"), &["hello", "one", "two words"]);
    p.env(&["GREETING=hi there"]);
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, sys::console::writev);
    // Zig's malloc asks for the CPU count.
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed; the program allocates < 1 MiB.
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
