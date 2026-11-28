//! Kernel for `mounts`: path behavior across a mount point (a second `Ram`
//! file system at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/mounts"), &["mounts"]);

    // Three file systems: the root, another writable one at /mnt, and a
    // read-only one at /ro.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    files.mount("/mnt", sys::fs::Ram::new());
    let ro = sys::fs::ReadOnly::new();
    ro.file("/data.txt", b"read-only data");
    ro.file("/sub/x.txt", b"x");
    files.mount("/ro", ro);

    // Static musl C.
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,

        // Files by path.
        OPENAT            => files.openat(),
        NEWFSTATAT        => files.newfstatat(),
        RENAMEAT          => files.renameat(),
        MKDIRAT           => files.mkdirat(),
        UNLINKAT          => files.unlinkat(),
        SYMLINKAT         => files.symlinkat(),
        FACCESSAT         => files.faccessat(),
        TRUNCATE          => files.truncate(),

        // Descriptors.
        READ              => fds.read(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        CLOSE             => fds.close(),
        GETDENTS64        => fds.getdents64(),
        PREAD64           => fds.pread64(),
        LSEEK             => fds.lseek(),
        // musl's open sets close-on-exec with fcntl after O_CLOEXEC.
        FCNTL             => fds.fcntl(),

        // zig's malloc (opendir allocates): CPU count, then mmap.
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
    });
    k.exit_code(p);
}
