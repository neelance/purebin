//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin::include_aligned!("../bin/hello"), &["hello"]);
    purebin::syscalls!(p, {
        WRITE      => purebin_posix::console::write,
        EXIT_GROUP => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
