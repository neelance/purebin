//! Kernel for `stuck` (`programs/stuck`'s binary: it reads from a pipe
//! whose write end it holds) as a tool's run on a source, its status the
//! kernel's exit code. Nothing can wake the execution and nothing outside
//! can change, so the kernel must report a deadlock (103), not wait
//! forever for the run's inputs to change. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let tool = Tool::new(k, "stuck", "/bin/stuck", &["/src"], |p, fds, files| {
        let pipes = purebin_posix::pipe::Pipes::new(fds);
        purebin_posix::process::startup(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
            PIPE2  => pipes.pipe2(),
        });
    }).files("/bin", purebin_posix::fs::Tree::empty().executable("/stuck", purebin_machine::include_aligned!("../bin/stuck")));
    let src = purebin_posix::fs::Source::new();
    src.file("/input.txt", b"one\n");
    k.exit_code(purebin_posix::evaluate(tool.run(&["stuck"], &[src.into()])));
}
