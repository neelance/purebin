//! Kernel for `mounts`: path behavior across a mount point (a second `Ram`
//! file system at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/mounts"), &["mounts"]);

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
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);

    // Files by path.
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::RENAMEAT, files.renameat());
    k.syscall(nr::MKDIRAT, files.mkdirat());
    k.syscall(nr::UNLINKAT, files.unlinkat());
    k.syscall(nr::FACCESSAT, files.faccessat());
    k.syscall(nr::TRUNCATE, files.truncate());

    // Descriptors.
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::WRITEV, fds.writev());
    k.syscall(nr::CLOSE, fds.close());
    k.syscall(nr::GETDENTS64, fds.getdents64());
    k.syscall(nr::PREAD64, fds.pread64());
    k.syscall(nr::LSEEK, fds.lseek());
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MMAP, fds.mmap());
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    // musl's open sets close-on-exec with fcntl after O_CLOEXEC.
    k.syscall(nr::FCNTL, fds.fcntl());

    // zig's malloc (opendir allocates): CPU count, then mmap.
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed.
    k.syscall(nr::MUNMAP, sys::ignore);
}
