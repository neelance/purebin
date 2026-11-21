//! Kernel for `sqlite3`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(
        include_bytes!("../bin/sqlite3"),
        &["sqlite3", "-readonly", "/data/app.db"],
    );
    k.file("/data/app.db", include_bytes!("../files/app.db"));
    k.stdin(include_bytes!("../files/queries.sql"));
    k.syscall(nr::WRITE, sys::io::write);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::io::writev);
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::OPENAT, sys::fs::openat);
    k.syscall(nr::READ, sys::io::read);
    k.syscall(nr::PREAD64, sys::io::pread64);
    k.syscall(nr::CLOSE, sys::io::close);
    k.syscall(nr::FSTAT, sys::fs::fstat);
    k.syscall(nr::NEWFSTATAT, sys::fs::newfstatat);
    k.syscall(nr::FCNTL, fcntl);
    k.syscall(nr::LSEEK, sys::io::lseek);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::GETPID, sys::process::getpid);
    k.syscall(nr::GETEUID, sys::process::getuid_root);
    k.syscall(nr::GETUID, sys::process::getuid_root);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    k.syscall(nr::FACCESSAT, faccessat);
    k.syscall(nr::READV, sys::io::readv);
}

/// `faccessat(dirfd, path, mode)`: existing in-memory files are accessible
/// (files are read-only, so a W_OK check on one is not special-cased).
fn faccessat(ctx: &mut Ctx, [_dirfd, path, ..]: [u64; 6]) -> SysResult {
    let p = ctx.user_cstr(path, 4096)?;
    match ctx.fs().lookup(p) {
        Some(_) => Ok(0),
        None => Err(Errno::ENOENT),
    }
}

/// `fcntl`: SQLite takes POSIX advisory locks (`F_SETLK` = 6, `F_GETLK` = 5).
/// Shortcut: single process, so every lock is granted and `F_GETLK` is not
/// asked in read-only use; everything else is the ready-made handler.
fn fcntl(ctx: &mut Ctx, args: [u64; 6]) -> SysResult {
    match args[1] {
        6 | 7 => {
            ctx.fs().get(args[0])?;
            Ok(0)
        }
        _ => sys::io::fcntl_cloexec(ctx, args),
    }
}
