//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hello"),
        &["hello", "one", "two words"],
    );
    p.env(&["GREETING=hi there"]);
    process::startup(p);
    mem::heap(p);
    purebin_machine::syscalls!(p, {
        WRITEV => console::writev,
    });
    p
}
