//! Kernel for `hashfiles`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hashfiles"),
        &["hashfiles", "/data/hello.txt", "/data/blob.bin", "/data/missing.bin"],
    );

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls over them.
    let root = purebin_posix::fs::Tree::empty()
        .file("/data/hello.txt", include_bytes!("../files/hello.txt"))
        .file("/data/blob.bin", include_bytes!("../files/blob.bin"));
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);

    // Rust std startup (musl).
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        PPOLL          => purebin_posix::console::ppoll_none_ready,
        RT_SIGACTION   => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
        SIGALTSTACK    => purebin_posix::signal::sigaltstack_ignore,

        // Memory.
        MPROTECT       => purebin_posix::ignore,

        // Files.
        OPENAT         => files.openat(),
        FCNTL          => fds.fcntl(),
        FSTAT          => fds.fstat(),
        NEWFSTATAT     => files.newfstatat(),
    });
    k.exit_code(p);
}
