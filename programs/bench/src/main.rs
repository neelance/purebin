//! Kernel for `bench`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/bench"),
        &["bench"],
    );

    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV        => purebin_posix::console::writev,
        GETPID        => purebin_posix::process::getpid,
        CLOCK_GETTIME => purebin_posix::time::clock_gettime,
    });
    k.exit_code(p);
}
