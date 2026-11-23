//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sqlite3"), &["sqlite3", "/data/new.db"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    // The database is created in /data, which must exist.
    root.dir("/data");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    fds.stdin(include_bytes!("../files/script.sql"));

    // Startup: musl, Zig's malloc (CPU count), the shell's signal handlers.
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,

        // Identity and time.
        GETPID            => sys::process::getpid,
        GETUID            => sys::process::getuid_root,
        GETEUID           => sys::process::getuid_root,
        CLOCK_GETTIME     => sys::time::clock_gettime,

        // Memory. Shortcut: never freed; SQLite needs a few MiB here.
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::ignore,

        // The database and its rollback journal. Shortcuts: fcntl locks are
        // always granted (single process); fchown does nothing (all files are
        // root's); fsync does nothing (files are in RAM).
        OPENAT            => files.openat(),
        FACCESSAT         => files.faccessat(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        FCNTL             => fds.fcntl(),
        FCHOWN            => fds.fchown_fchmod_ignore(),
        READ              => fds.read(),
        PREAD64           => fds.pread64(),
        PWRITE64          => fds.pwrite64(),
        FSYNC             => fds.fsync(),
        UNLINKAT          => files.unlinkat(),
        CLOSE             => fds.close(),

        // Output.
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
}
