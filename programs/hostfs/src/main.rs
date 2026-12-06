//! Kernel for `hostfs`: a host directory (`share/`, over 9P) mounted
//! read-only at /app, checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/hostfs"),
        &["hostfs"],
    );

    // `/` in RAM, the host directory at /app.
    let root = purebin_posix::fs::Tree::empty();
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    files.mount_read_only(
        "/app",
        purebin_host::Host::new(purebin_host::host_dir!("../share")),
    );

    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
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
    k.exit_code(p);
}
