//! Kernel for `stuck` (`programs/stuck`'s binary: it reads from a pipe
//! whose write end it holds) run by a rule: an `Action` over a mounted
//! source, its status the kernel's exit code. Nothing can wake the
//! program and nothing outside can change, so the kernel must report a
//! deadlock (103), not wait forever for the rule's inputs to change. See
//! NOTES.md.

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
    let src = sys::fs::Source::new();
    src.file("/input.txt", b"one\n");
    files.mount("/src", src);
    let pipes = sys::pipe::Pipes::new(fds);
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
    k.exit_code(sys::rerun::when_changed(p, files));
}
