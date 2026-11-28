//! Kernel for `files`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/files"), &["files", "/"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    // The program writes its report into /out, which it expects to exist.
    root.dir("/out");
    root.file("/data/in.txt", include_bytes!("../files/in.txt"));
    // Compared with expected_files/ by `cargo xtask test`.
    files.export("/data/in.txt");
    files.export("/out/report.txt");

    // Startup (musl + Zig's malloc).
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,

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
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
