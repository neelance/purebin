//! Kernel for `sysinfo`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::{Errno, Kernel};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/sysinfo"), &["sysinfo"]);
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
        WRITEV          => purebin_posix::console::writev,
        UNAME           => purebin_posix::process::uname,
        GETCWD          => purebin_posix::fs::getcwd,
        CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
        // Shortcut: no files. musl's localtime opens /etc/localtime and, without
        // it, uses UTC.
        OPENAT          => |_ctx, _args| Err(Errno::ENOENT),
        GETPID          => purebin_posix::process::getpid,
        GETUID          => purebin_posix::process::getuid_root,
        GETGID          => purebin_posix::process::getuid_root,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
