//! Lua 5.4.7, the interpreter built by `programs/lua/user/build.sh` (a
//! static musl binary), and what it needs: the test programs' scripting
//! language.
//!
//! ```ignore
//! let p = purebin_lua::program(k, &["lua", "/script.lua"]);
//! let fds = sys::fd::Fds::new(p);
//! let files = sys::fs::Files::new(fds, root);
//! purebin_lua::register(p, fds, files); // then what the harness adds
//! ```

#![no_std]

use purebin::{Kernel, Program};
use purebin_posix as sys;
use purebin_posix::fd::Fds;
use purebin_posix::fs::Files;

/// The interpreter's binary (e.g. for a `purebin_map::Tool`).
pub fn binary() -> &'static [u8] {
    purebin::include_aligned!("../bin/lua")
}

/// A program running Lua with `argv`.
pub fn program(k: &mut Kernel, argv: &'static [&'static str]) -> &'static Program {
    k.program(binary(), argv)
}

/// Registers what a Lua script that reads and writes files needs of
/// program `p`, on these instances: memory, its files and descriptors,
/// the deterministic clock; its exit ends the run. The harness adds what
/// its script needs beyond that, one line each.
#[track_caller]
pub fn register(p: &Program, fds: &'static Fds, files: &'static Files) {
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
}
