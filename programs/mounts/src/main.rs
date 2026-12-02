//! Kernel for `mounts`: path behavior across a mount point (a second
//! tree at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/mounts"), &["mounts"]);

    // Three trees: the root, another at /mnt (both written in the
    // program's layer), and a read-only one at /ro.
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, purebin_posix::fs::Tree::empty());
    files.mount("/mnt", purebin_posix::fs::Tree::empty());
    files.mount_read_only("/ro", purebin_posix::fs::Tree::empty().file("/data.txt", b"read-only data").file("/sub/x.txt", b"x"));

    // Static musl C.
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        EXIT_GROUP        => purebin_posix::process::exit,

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
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
    });
    k.exit_code(p);
}
