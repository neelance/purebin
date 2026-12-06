//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::{console, mem, process, time};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/bench"),
        &["bench"],
    );

    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV        => console::writev,
        GETPID        => process::getpid,
        CLOCK_GETTIME => time::clock_gettime,
    });
    k.exit_code(p);
}
