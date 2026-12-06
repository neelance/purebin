//! Kernel for `mounts`: path behavior across a mount point (a second
//! tree at `/mnt`). Expected output comes from Linux with a tmpfs at
//! `./mnt`. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/mounts"),
        &["mounts"],
    );

    // Three trees: the root, another at /mnt (both written in the
    // program's layer), and a read-only one at /ro.
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, purebin_posix::fs::Tree::empty());
    files.mount("/mnt", purebin_posix::fs::Tree::empty());
    files.mount_read_only(
        "/ro",
        purebin_posix::fs::Tree::empty()
            .file("/data.txt", b"read-only data")
            .file("/sub/x.txt", b"x"),
    );

    // Static musl C.
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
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
    k.exit_code(p);
}
