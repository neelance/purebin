//! Kernel for `links`: symbolic links (create, read, follow, loops,
//! dangling, through directories), checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/links"),
        &["links"],
    );

    // The program writes over its root in its layer.
    let root = Tree::empty();
    let fds = Fds::new(p);
    let files = Files::new(fds, root);

    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        SYMLINKAT  => files.symlinkat(),
        READLINKAT => files.readlinkat(),
        OPENAT     => files.openat(),
        NEWFSTATAT => files.newfstatat(),
        MKDIRAT    => files.mkdirat(),
        RENAMEAT   => files.renameat(),
        UNLINKAT   => files.unlinkat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
    p
}
