//! Kernel for `stuck`: a program that deadlocks on purpose (it reads from
//! a pipe whose write end it holds) after writing an empty file. Tests the
//! kernel's way out of a failure: the deadlock report, the summary, and
//! exported files (an empty one, a missing one, a missing tree) still
//! reaching the host. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/stuck"),
        &["stuck"],
    );
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.export("/empty");
    files.export("/never");
    files.export_tree("/missing");
    process::startup(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
        PIPE2  => fds.pipe2(),
    });
    p
}
