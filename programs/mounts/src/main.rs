//! Kernel for `mounts`: path behavior across a mount point (a second `Ram`
//! file system at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/mounts"), &["mounts"]);

    // Three file systems: the root, another writable one at /mnt, and a
    // read-only one at /ro.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    files.mount("/mnt", sys::fs::Ram::new());
    let ro = sys::fs::ReadOnly::new();
    ro.file("/data.txt", b"read-only data");
    ro.file("/sub/x.txt", b"x");
    files.mount("/ro", ro);

    // Static musl C.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);

    // Files by path.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::RENAMEAT, files.renameat());
    p.syscall(nr::MKDIRAT, files.mkdirat());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    p.syscall(nr::SYMLINKAT, files.symlinkat());
    p.syscall(nr::FACCESSAT, files.faccessat());
    p.syscall(nr::TRUNCATE, files.truncate());

    // Descriptors.
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::GETDENTS64, fds.getdents64());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::MMAP, fds.mmap());
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    // musl's open sets close-on-exec with fcntl after O_CLOEXEC.
    p.syscall(nr::FCNTL, fds.fcntl());

    // zig's malloc (opendir allocates): CPU count, then mmap.
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);
}
