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
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);

    // Identity and time.
    p.syscall(nr::GETPID, sys::process::getpid);
    p.syscall(nr::GETUID, sys::process::getuid_root);
    p.syscall(nr::GETEUID, sys::process::getuid_root);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);

    // Memory. Shortcut: never freed; SQLite needs a few MiB here.
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MREMAP, sys::mem::mremap_copy);
    p.syscall(nr::MUNMAP, sys::ignore);

    // The database and its rollback journal. Shortcuts: fcntl locks are
    // always granted (single process); fchown does nothing (all files are
    // root's); fsync does nothing (files are in RAM).
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::FACCESSAT, files.faccessat());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::FCHOWN, fds.fchown_fchmod_ignore());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::PWRITE64, fds.pwrite64());
    p.syscall(nr::FSYNC, fds.fsync());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    p.syscall(nr::CLOSE, fds.close());

    // Output.
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
