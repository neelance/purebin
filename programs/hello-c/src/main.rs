//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello", "one", "two words"]);
    k.env(&["GREETING=hi there"]);
    // `cargo xtask run hello-c` stops at the first syscall without a handler
    // and suggests one. Add handlers here.
    k.syscalls(&[
        sys::process::SET_TID_ADDRESS,
        sys::io::IOCTL_NOT_A_TTY,
        sys::io::WRITEV,
        sys::process::SCHED_GETAFFINITY,
        sys::mem::MMAP,
        sys::mem::MUNMAP,
        sys::mem::BRK,
        sys::process::EXIT_GROUP,
    ]);
}
