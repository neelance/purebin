//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin::include_aligned!("../bin/hello"), &["hello"]);
    purebin::syscalls!(p, {
        WRITE      => sys::console::write,
        EXIT_GROUP => sys::process::exit,
    });
    k.exit_code(p);
}
