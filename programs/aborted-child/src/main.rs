//! Kernel for a child the kernel aborts: `writer` writes more than its
//! file system may hold (`Files::ram_limit`), so its run is aborted; its
//! parent, waiting in `waitpid`, must learn it ended (killed, as on Linux
//! when the kernel kills a process). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, Process};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = purebin_posix::spawn::Processes::new();
    // What both get: their files, stdio, exit.
    let common = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            GETPID => purebin_posix::process::getpid,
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
            RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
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
    k.exit_code(parent);
}
