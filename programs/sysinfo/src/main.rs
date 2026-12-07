//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Errno, Kernel};
use purebin_posix::{console, fs, process, time};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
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
        CLOCK_GETTIME => time::clock_gettime,
        // Shortcut: no files. musl's localtime opens /etc/localtime and, without
        // it, uses UTC.
        OPENAT        => |_ctx, _args| Err(Errno::ENOENT),
        GETPID        => process::getpid,
        GETUID        => process::getuid_root,
        GETGID        => process::getuid_root,
    });
    k.exit_code(p);
}
