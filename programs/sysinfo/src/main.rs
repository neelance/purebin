//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/sysinfo"), &["sysinfo"]);
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITEV, sys::console::writev);
    p.syscall(nr::UNAME, sys::process::uname);
    p.syscall(nr::GETCWD, sys::fs::getcwd);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    // Shortcut: no files. musl's localtime opens /etc/localtime and, without
    // it, uses UTC.
    p.syscall(nr::OPENAT, |_ctx, _args| Err(Errno::ENOENT));
    p.syscall(nr::GETPID, sys::process::getpid);
    p.syscall(nr::GETUID, sys::process::getuid_root);
    p.syscall(nr::GETGID, sys::process::getuid_root);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
