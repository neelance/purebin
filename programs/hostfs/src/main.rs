//! Kernel for `hostfs`: a host directory (`share/`, over 9P) mounted
//! read-only at /app, checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hostfs"), &["hostfs"]);

    // `/` in RAM, the host directory at /app.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    files.mount("/app", purebin_host::Host::new(purebin_host::host_dir!("../share")));

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
        READLINKAT        => files.readlinkat(),
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITEV            => sys::console::writev,
        READ              => fds.read(),
        LSEEK             => fds.lseek(),
        NEWFSTATAT        => files.newfstatat(),
        FACCESSAT         => files.faccessat(),
        MKDIRAT           => files.mkdirat(),
        UNLINKAT          => files.unlinkat(),
        FCNTL             => fds.fcntl(),
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        GETDENTS64        => fds.getdents64(),
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
    });
    k.exit_code(p);
}
