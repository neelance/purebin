//! Kernel for `hello`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::{console, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hello"),
        &["hello"],
    );
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => process::set_tid_address,
        WRITE           => console::write,
        EXIT_GROUP      => process::exit,
    });
    // musl sets its thread pointer with a syscall on x86_64.
    #[cfg(target_arch = "x86_64")]
    p.syscall(purebin_machine::nr::ARCH_PRCTL, process::arch_prctl);
    k.exit_code(p);
}
