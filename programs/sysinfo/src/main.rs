//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/sysinfo"), &["sysinfo"]);
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::WRITEV, sys::console::writev);
    k.syscall(nr::UNAME, sys::process::uname);
    k.syscall(nr::GETCWD, sys::fs::getcwd);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    // Shortcut: no files. musl's localtime opens /etc/localtime and, without
    // it, uses UTC.
    k.syscall(nr::OPENAT, |_ctx, _args| Err(Errno::ENOENT));
    k.syscall(nr::GETPID, sys::process::getpid);
    k.syscall(nr::GETUID, sys::process::getuid_root);
    k.syscall(nr::GETGID, sys::process::getuid_root);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
