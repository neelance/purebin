//! Kernel for `links`: symbolic links (create, read, follow, loops,
//! dangling, through directories), checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/links"), &["links"]);

    // Files (a writable file system in RAM at /), file descriptors and the
    // path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
        SYMLINKAT         => files.symlinkat(),
        READLINKAT        => files.readlinkat(),
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITEV            => sys::console::writev,
        READ              => fds.read(),
        NEWFSTATAT        => files.newfstatat(),
        MKDIRAT           => files.mkdirat(),
        RENAMEAT          => files.renameat(),
        UNLINKAT          => files.unlinkat(),
        FCNTL             => fds.fcntl(),
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        GETDENTS64        => fds.getdents64(),
        WRITE             => fds.write(),
    });
    k.exit_code(p);
}
