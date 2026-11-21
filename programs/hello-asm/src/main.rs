//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello"]);
    // `cargo xtask run hello-asm` stops at the first syscall without a handler
    // and suggests one. Add handlers here.
    k.syscalls(&[sys::io::WRITE, sys::process::EXIT_GROUP]);
}
