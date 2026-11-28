//! Kernel for `stuck`: a program that deadlocks on purpose (it reads from a
//! pipe whose write end it holds) after writing an empty file. Tests the
//! kernel's way out of a failure: the deadlock report, the summary, and
//! exported files (an empty one, a missing one, a missing tree) still
//! reaching the host. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/stuck"), &["stuck"]);
    let root = sys::fs::Ram::new();
    root.dir("/out");
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    let pipes = sys::pipe::Pipes::new(fds);
    files.export("/out/empty");
    files.export("/out/never");
    files.export_tree("/out/missing");
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        READ              => fds.read(),
        PIPE2             => pipes.pipe2(),
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
