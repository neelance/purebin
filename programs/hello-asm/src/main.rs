//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello"]);
    k.syscall(nr::WRITE, sys::console::write);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
