//! Kernel for `files`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/files"), &["files", "/"]);

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls over them. The program writes its report into /out, which
    // it expects to exist.
    let root = purebin_posix::fs::Tree::empty().dir("/out").file("/data/in.txt", include_bytes!("../files/in.txt"));
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    // Compared with expected_files/ by `cargo xtask test`.
    files.export("/data/in.txt");
    files.export("/out/report.txt");

    // Startup (musl + Zig's malloc).
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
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
    k.exit_code(p);
}
