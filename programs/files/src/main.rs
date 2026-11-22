//! Kernel for `files`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/files"), &["files", "/"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/in.txt", include_bytes!("../files/in.txt"));
    // Compared with expected_files/ by `cargo xtask test`.
    files.export("/data/in.txt");
    files.export("/out/report.txt");

    // Startup (musl + Zig's malloc).
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed.
    k.syscall(nr::MUNMAP, sys::ignore);

    // Files: everything the program does to them.
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::PREAD64, fds.pread64());
    k.syscall(nr::PWRITE64, fds.pwrite64());
    k.syscall(nr::LSEEK, fds.lseek());
    k.syscall(nr::FTRUNCATE, fds.ftruncate());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::RENAMEAT, files.renameat());
    k.syscall(nr::UNLINKAT, files.unlinkat());
    k.syscall(nr::FCNTL, fds.fcntl());
    k.syscall(nr::CLOSE, fds.close());

    // Output.
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, fds.writev());
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
