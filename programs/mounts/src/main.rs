//! Kernel for `mounts`: path behavior across a mount point (a second
//! tree at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/mounts"),
        &["mounts"],
    );

    // Four trees: the root, others at /mnt and /deep/store (written in
    // the program's layer, a named one too), and a read-only one at /ro.
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/mnt", Tree::empty().named("mnt"));
    // One whose parent exists only because it's mounted there.
    files.mount("/deep/store", Tree::empty());
    files.mount_read_only(
        "/ro",
        Tree::empty()
            .file("/data.txt", b"read-only data")
            .file("/sub/x.txt", b"x"),
    );

    // Static musl.
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        // Files by path.
        OPENAT     => files.openat(),
        NEWFSTATAT => files.newfstatat(),
        RENAMEAT   => files.renameat(),
        MKDIRAT    => files.mkdirat(),
        UNLINKAT   => files.unlinkat(),
        SYMLINKAT  => files.symlinkat(),
        FACCESSAT  => files.faccessat(),
        TRUNCATE   => files.truncate(),

        // Descriptors.
        GETDENTS64 => fds.getdents64(),
        PREAD64    => fds.pread64(),
        // musl's open sets close-on-exec with fcntl after O_CLOEXEC.
        FCNTL      => fds.fcntl(),
    });
    p
}
