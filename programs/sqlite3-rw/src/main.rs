//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/sqlite3"), &["sqlite3", "/data/new.db"]);
    k.stdin(include_bytes!("../files/script.sql"));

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

    // Memory. Shortcut: never freed; SQLite needs a few MiB here.
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    k.syscall(nr::MREMAP, sys::mem::mremap_copy);
    k.syscall(nr::MUNMAP, sys::ignore);

    // The database and its rollback journal. Shortcuts: fcntl locks are
    // always granted (single process); fchown does nothing (all files are
    // root's); fsync does nothing (files are in RAM).
    k.syscall(nr::OPENAT, sys::fs::openat);
    k.syscall(nr::FACCESSAT, sys::fs::faccessat);
    k.syscall(nr::FSTAT, sys::fs::fstat);
    k.syscall(nr::NEWFSTATAT, sys::fs::newfstatat);
    k.syscall(nr::FCNTL, sys::io::fcntl);
    k.syscall(nr::FCHOWN, sys::fs::fchown_fchmod_ignore);
    k.syscall(nr::READ, sys::io::read);
    k.syscall(nr::PREAD64, sys::io::pread64);
    k.syscall(nr::PWRITE64, sys::io::pwrite64);
    k.syscall(nr::FSYNC, sys::fs::fsync);
    k.syscall(nr::UNLINKAT, sys::fs::unlinkat);
    k.syscall(nr::CLOSE, sys::io::close);

    // Output.
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::io::writev);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
