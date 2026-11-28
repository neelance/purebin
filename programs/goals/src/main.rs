//! Kernel whose harness says what to compute: three Lua programs, two of
//! them named with `k.once`. The unnamed one, added last, never runs; the
//! kernel's exit code is the last named program's (3), not the last
//! added. See NOTES.md.

#![no_std]
#![no_main]

use purebin::{Kernel, Program};
use purebin_posix as sys;
use sys::fs::{Files, Ram};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let first = lua(k, "/first.lua", include_bytes!("../files/first.lua"));
    let last = lua(k, "/last.lua", include_bytes!("../files/last.lua"));
    let _unnamed = lua(k, "/unnamed.lua", include_bytes!("../files/unnamed.lua"));
    k.once(first);
    k.once(last);
}

/// Lua running `script` (at `path`).
fn lua(k: &mut Kernel, path: &'static str, script: &'static [u8]) -> &'static Program {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &*alloc_argv(path));
    let root = Ram::new();
    root.file(path, script);
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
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
    p
}

fn alloc_argv(path: &'static str) -> &'static [&'static str] {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new(["lua", path]))
}
