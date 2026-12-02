//! Kernel for `links`: symbolic links (create, read, follow, loops,
//! dangling, through directories), checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/links"), &["links"]);

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors and the path syscalls over them.
    let root = purebin_posix::fs::Tree::empty();
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);

    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        EXIT_GROUP        => purebin_posix::process::exit,
        SYMLINKAT         => files.symlinkat(),
        READLINKAT        => files.readlinkat(),
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITEV            => purebin_posix::console::writev,
        READ              => fds.read(),
        NEWFSTATAT        => files.newfstatat(),
        MKDIRAT           => files.mkdirat(),
        RENAMEAT          => files.renameat(),
        UNLINKAT          => files.unlinkat(),
        FCNTL             => fds.fcntl(),
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        GETDENTS64        => fds.getdents64(),
        WRITE             => fds.write(),
    });
    k.exit_code(p);
}
