//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hello"),
        &["hello"],
    );
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => process::set_tid_address,
        WRITE           => console::write,
        EXIT_GROUP      => process::exit,
    });
    p
}
