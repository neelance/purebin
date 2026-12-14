//! Kernel for a program that starts another (`purebin_posix::spawn`):
//! `bin/parent` calls `posix_spawn` (vfork, then `execve`) with the
//! child's stdout on a pipe, reads it and waits for the child. Which
//! program an `execve` starts is decided here, by the parent's exec
//! handler, not by a file system: `/usr/bin/child` runs `bin/child`, and
//! anything else is refused. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_machine::syscall::Errno;
use purebin_net::{Net, Sockets};
use purebin_posix::fs::Tree;
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process, signal};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let procs = Processes::new();

    let child = procs.program(
        k,
        "child",
        purebin_machine::include_aligned!("../bin/child"),
        |p, fds, _files| {
            process::startup(p);
            purebin_machine::syscalls!(p, {
                GETPID  => process::getpid,
                GETPPID => procs.getppid(),
                WRITEV  => fds.writev(),
            });
        },
    );

    let parent = k.process(
        purebin_machine::include_aligned!("../bin/parent"),
        &["parent"],
    );
    procs.process(parent, Tree::empty(), move |p, fds, _files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            GETPID         => process::getpid,
            PIPE2          => fds.pipe2(),
            DUP3           => fds.dup3(),
            FCNTL          => fds.fcntl(),
            RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
            // Its SIGCHLD handler runs when a child ends.
            RT_SIGACTION   => signal::rt_sigaction,
            RT_SIGRETURN   => signal::rt_sigreturn,
            KILL           => procs.kill(),
            CLONE          => procs.clone(),
            EXECVE         => procs.execve(),
            WAIT4          => procs.wait4(),
            WAITID         => procs.waitid(),
            SOCKETPAIR     => Sockets::new(Net::new(), fds).socketpair(),
        });
    });

    procs.on_exec(parent.program(), move |e| match e.path() {
        "/usr/bin/child" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    parent
}
