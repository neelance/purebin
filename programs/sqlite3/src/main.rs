//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sqlite3"), &["sqlite3", "-readonly", "/data/app.db"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/app.db", include_bytes!("../files/app.db"));
    fds.stdin(include_bytes!("../files/queries.sql"));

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

        // Memory.
        BRK               => sys::mem::brk,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,

        // The database file and stdin. Shortcut: fcntl locks are always granted
        // (single process, read-only database).
        OPENAT            => files.openat(),
        FACCESSAT         => files.faccessat(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        FCNTL             => fds.fcntl(),
        READ              => fds.read(),
        READV             => fds.readv(),
        PREAD64           => fds.pread64(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),

        // Output.
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
