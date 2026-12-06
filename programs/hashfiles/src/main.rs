//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::process;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hashfiles"),
        &[
            "hashfiles",
            "/data/hello.txt",
            "/data/blob.bin",
            "/data/missing.bin",
        ],
    );

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls over them.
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
    k.exit_code(p);
}
