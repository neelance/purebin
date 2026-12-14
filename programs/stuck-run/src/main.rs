//! Kernel for `stuck` (`programs/stuck`'s binary, which reads from a pipe
//! whose write end it holds) as a tool's run on a source, its status the
//! kernel's exit code. Nothing can wake the execution and nothing outside
//! can change, so the kernel must report a deadlock (103), not wait
//! forever for the run's inputs to change. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let tool = Tool::new(k, "/bin/stuck", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
            PIPE2  => fds.pipe2(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/stuck",
            purebin_machine::include_aligned!("../../stuck/bin/stuck"),
        ),
    );
    let src = Source::new();
    src.file("/input.txt", b"one\n");
    purebin_run::wait(tool.mount("/src", src).run(&[]))
}
