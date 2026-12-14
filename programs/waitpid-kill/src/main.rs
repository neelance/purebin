//! Kernel for a child the kernel aborts: `writer` writes more than its
//! file system may hold (`Files::ram_limit`), so its run is aborted. Its
//! parent, waiting in `waitpid`, must learn it ended, killed, as on Linux
//! when the kernel kills a process. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::syscall::Errno;
use purebin_machine::{Failure, Kernel, Process};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process, signal};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let procs = Processes::new();
    // What both get: their files, stdio, exit.
    let common = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            GETPID => process::getpid,
            OPENAT => files.openat(),
        });
    };
    let writer = procs.program(
        k,
        "writer",
        purebin_machine::include_aligned!("../bin/writer"),
        common,
    );
    // The parent and the writer it starts: one file system.
    let parent = k.process(
        purebin_machine::include_aligned!("../bin/parent"),
        &["parent"],
    );
    let files = procs.process(parent, Tree::empty().dir("/tmp"), move |p, fds, files| {
        common(p, fds, files);
        purebin_machine::syscalls!(p, {
            RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
            PIPE2           => fds.pipe2(),
            FCNTL           => fds.fcntl(),
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
        });
    });
    files.ram_limit(256 << 10); // the writer wants 1 MiB
    procs.on_exec(parent.program(), move |e| match e.path() {
        "/usr/bin/writer" => e.run(writer),
        _ => e.refuse(Errno::ENOENT),
    });
    parent
}
