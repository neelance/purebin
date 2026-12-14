//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::process;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hashfiles"),
        &[
            "hashfiles",
            "/data/hello.txt",
            "/data/blob.bin",
            "/data/missing.bin",
        ],
    );

    // The program writes over its root in its layer.
    let root = Tree::empty()
        .file("/data/hello.txt", include_bytes!("../files/hello.txt"))
        .file("/data/blob.bin", include_bytes!("../files/blob.bin"));
    let fds = Fds::new(p);
    let files = Files::new(fds, root);

    process::rust_std(p, fds);
    purebin_machine::syscalls!(p, {
        // Files.
        OPENAT         => files.openat(),
        FCNTL          => fds.fcntl(),
        FSTAT          => fds.fstat(),
        NEWFSTATAT     => files.newfstatat(),
    });
    p
}
