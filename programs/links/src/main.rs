//! Kernel for `links`: symbolic links (create, read, follow, loops,
//! dangling, through directories), checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/links"),
        &["links"],
    );

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors and the path syscalls over them.
    let root = purebin_posix::fs::Tree::empty();
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);

    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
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
    k.exit_code(p);
}
