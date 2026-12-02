//! Kernel for `stuck`: a program that deadlocks on purpose (it reads from a
//! pipe whose write end it holds) after writing an empty file. Tests the
//! kernel's way out of a failure: the deadlock report, the summary, and
//! exported files (an empty one, a missing one, a missing tree) still
//! reaching the host. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/stuck"), &["stuck"]);
    let root = purebin_posix::fs::Tree::empty().dir("/out");
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    let pipes = purebin_posix::pipe::Pipes::new(fds);
    files.export("/out/empty");
    files.export("/out/never");
    files.export_tree("/out/missing");
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        READ              => fds.read(),
        PIPE2             => pipes.pipe2(),
        EXIT_GROUP        => purebin_posix::process::exit,
    });
    k.exit_code(p);
}
