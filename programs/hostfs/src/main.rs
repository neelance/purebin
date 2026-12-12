//! Kernel for `hostfs`: a host directory (`share/`, served by xtask) mounted
//! read-only at /app, checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_host::Host;
use purebin_machine::Kernel;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hostfs"),
        &["hostfs"],
    );

    // `/` in RAM, the host directory at /app.
    let root = Tree::empty();
    let fds = Fds::new(p);
    let files = Files::new(fds, root);
    files.mount_read_only("/app", Host::new(purebin_host::host_dir!("../share")));

    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        READLINKAT => files.readlinkat(),
        OPENAT     => files.openat(),
        NEWFSTATAT => files.newfstatat(),
        FACCESSAT  => files.faccessat(),
        MKDIRAT    => files.mkdirat(),
        UNLINKAT   => files.unlinkat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
    p
}
