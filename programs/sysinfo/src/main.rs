//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sysinfo"), &["sysinfo"]);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITEV          => sys::console::writev,
        UNAME           => sys::process::uname,
        GETCWD          => sys::fs::getcwd,
        CLOCK_GETTIME   => sys::time::clock_gettime,
        // Shortcut: no files. musl's localtime opens /etc/localtime and, without
        // it, uses UTC.
        OPENAT          => |_ctx, _args| Err(Errno::ENOENT),
        GETPID          => sys::process::getpid,
        GETUID          => sys::process::getuid_root,
        GETGID          => sys::process::getuid_root,
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
}
