//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::args::UserPtr;
use purebin_machine::{Errno, Failure, Kernel};
use purebin_posix::time::Timespec;
use purebin_posix::{console, fs, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/sysinfo"),
        &["sysinfo"],
    );
    process::startup(p);
    // Every clock read is a syscall: the date is the handler's.
    p.no_vdso();
    purebin_machine::syscalls!(p, {
        WRITEV        => console::writev,
        UNAME         => process::uname,
        GETCWD        => fs::getcwd,
        CLOCK_GETTIME => new_year,
        // Shortcut: no files. musl's localtime opens /etc/localtime and, without
        // it, uses UTC.
        OPENAT        => |_ctx, _args| Err(Errno::ENOENT),
        GETPID        => process::getpid,
        GETUID        => process::getuid_root,
        GETGID        => process::getuid_root,
    });
    p
}

purebin_machine::handler! {
    /// `clock_gettime(clock, tp)`: always 2026-01-01 00:00:00 UTC, so the
    /// date the program prints is the same every run (the kernel's clock is
    /// the real time).
    fn new_year(ctx, _clock: i32, tp: UserPtr<Timespec>) -> SysResult {
        tp.write(ctx, [1_767_225_600, 0])?;
        Ok(0)
    }
}
