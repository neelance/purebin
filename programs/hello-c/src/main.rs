//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello", "one", "two words"]);
    k.env(&["GREETING=hi there"]);
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::io::writev);
    // Zig's malloc asks for the CPU count.
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    // Shortcut: memory is never freed; the program allocates < 1 MiB.
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
