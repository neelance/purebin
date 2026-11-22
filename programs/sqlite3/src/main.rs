//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/sqlite3"), &["sqlite3", "-readonly", "/data/app.db"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    root.file("/data/app.db", include_bytes!("../files/app.db"));
    fds.stdin(include_bytes!("../files/queries.sql"));

    // Startup: musl, Zig's malloc (CPU count), the shell's signal handlers.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);

    // Identity and time.
    k.syscall(nr::GETPID, sys::process::getpid);
    k.syscall(nr::GETUID, sys::process::getuid_root);
    k.syscall(nr::GETEUID, sys::process::getuid_root);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);

    // Memory. Shortcut: never freed; the database is 20 KiB.
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, sys::mem::mmap);
    k.syscall(nr::MUNMAP, sys::ignore);

    // The database file and stdin. Shortcut: fcntl locks are always granted
    // (single process, read-only database).
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::FACCESSAT, files.faccessat());
    k.syscall(nr::FSTAT, fds.fstat());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::FCNTL, fds.fcntl());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::READV, fds.readv());
    k.syscall(nr::PREAD64, fds.pread64());
    k.syscall(nr::LSEEK, fds.lseek());
    k.syscall(nr::CLOSE, fds.close());

    // Output.
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::WRITEV, fds.writev());
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
