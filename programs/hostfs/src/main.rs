//! Kernel for `hostfs`: a host directory (`share/`, over 9P) mounted
//! read-only at /app, checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/hostfs"), &["hostfs"]);

    // `/` in RAM, the host directory at /app.
    let root = purebin_posix::fs::Tree::empty();
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    files.mount_read_only("/app", purebin_host::Host::new(purebin_host::host_dir!("../share")));

    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        EXIT_GROUP        => purebin_posix::process::exit,
        READLINKAT        => files.readlinkat(),
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITEV            => purebin_posix::console::writev,
        READ              => fds.read(),
        LSEEK             => fds.lseek(),
        NEWFSTATAT        => files.newfstatat(),
        FACCESSAT         => files.faccessat(),
        MKDIRAT           => files.mkdirat(),
        UNLINKAT          => files.unlinkat(),
        FCNTL             => fds.fcntl(),
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        GETDENTS64        => fds.getdents64(),
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
    });
    k.exit_code(p);
}
