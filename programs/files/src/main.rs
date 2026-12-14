//! Kernel for `files`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel, nr};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/files"),
        &["files", "/"],
    );

    // The program writes over its root in its layer.
    let root = Tree::empty().file("/data/in.txt", include_bytes!("../files/in.txt"));
    let fds = Fds::new(p);
    let files = Files::new(fds, root);
    // Compared with expected_files/ by `cargo xtask test`.
    files.export("/data/in.txt");
    files.export("/report.txt");

    // Startup (musl and its malloc).
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        // Files: everything the program does to them.
        OPENAT     => files.openat(),
        PREAD64    => fds.pread64(),
        PWRITE64   => fds.pwrite64(),
        FTRUNCATE  => fds.ftruncate(),
        NEWFSTATAT => files.newfstatat(),
        RENAMEAT   => files.renameat(),
        UNLINKAT   => files.unlinkat(),
        FCNTL      => fds.fcntl(),
    });
    // The local list matches by type name (`local_list.rs`): a plain
    // handler, a bound one, and one that isn't on it.
    let local = |nr| p.syscall_is_local(nr);
    purebin_machine::println!(
        "local: brk {}, read {}, openat {}",
        local(nr::BRK),
        local(nr::READ),
        local(nr::OPENAT)
    );
    p
}
