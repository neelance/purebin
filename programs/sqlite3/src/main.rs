//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sqlite3"), &["sqlite3", "-readonly", "/data/app.db"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/app.db", include_bytes!("../files/app.db"));
    fds.stdin(include_bytes!("../files/queries.sql"));

    // Startup: musl, Zig's malloc (CPU count), the shell's signal handlers.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);

    // Identity and time.
    p.syscall(nr::GETPID, sys::process::getpid);
    p.syscall(nr::GETUID, sys::process::getuid_root);
    p.syscall(nr::GETEUID, sys::process::getuid_root);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);

    // Memory. Shortcut: never freed; the database is 20 KiB.
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MUNMAP, sys::ignore);

    // The database file and stdin. Shortcut: fcntl locks are always granted
    // (single process, read-only database).
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::FACCESSAT, files.faccessat());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::READV, fds.readv());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::CLOSE, fds.close());

    // Output.
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
