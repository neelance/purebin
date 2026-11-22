//! Kernel for `files`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/files"), &["files", "/"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    // The program writes its report into /out, which it expects to exist.
    root.dir("/out");
    root.file("/data/in.txt", include_bytes!("../files/in.txt"));
    // Compared with expected_files/ by `cargo xtask test`.
    files.export("/data/in.txt");
    files.export("/out/report.txt");

    // Startup (musl + Zig's malloc).
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);

    // Files: everything the program does to them.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::PWRITE64, fds.pwrite64());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::FTRUNCATE, fds.ftruncate());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::RENAMEAT, files.renameat());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::CLOSE, fds.close());

    // Output.
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
