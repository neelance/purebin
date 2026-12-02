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
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,

        // Files: everything the program does to them.
        OPENAT            => files.openat(),
        READ              => fds.read(),
        WRITE             => fds.write(),
        PREAD64           => fds.pread64(),
        PWRITE64          => fds.pwrite64(),
        LSEEK             => fds.lseek(),
        FTRUNCATE         => fds.ftruncate(),
        NEWFSTATAT        => files.newfstatat(),
        RENAMEAT          => files.renameat(),
        UNLINKAT          => files.unlinkat(),
        FCNTL             => fds.fcntl(),
        CLOSE             => fds.close(),

        // Output.
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        WRITEV            => fds.writev(),
        EXIT_GROUP        => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
