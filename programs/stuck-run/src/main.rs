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
    let tool = Tool::new(k, "stuck", purebin_machine::include_aligned!("../bin/stuck"), &["/src"], |p, fds, files| {
        let pipes = purebin_posix::pipe::Pipes::new(fds);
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
    });
    let src = purebin_posix::fs::Source::new();
    src.file("/input.txt", b"one\n");
    k.exit_code(purebin_posix::evaluate(tool.run(&["stuck"], &[src.into()])));
}
