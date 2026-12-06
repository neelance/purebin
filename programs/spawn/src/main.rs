//! Kernel for a program that starts another (`purebin_posix::spawn`): `bin/parent`
//! calls `posix_spawn` (vfork, then `execve`) with the child's stdout on a
//! pipe, reads it and waits for the child. Which program an `execve`
//! starts is decided here, by the parent's exec handler, not by a file
//! system: `/usr/bin/child` runs `bin/child`, anything else is refused.
//! See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_machine::syscall::Errno;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = purebin_posix::spawn::Processes::new();

    let child = procs.program(
        k,
        "child",
        purebin_machine::include_aligned!("../bin/child"),
        |p, fds, _files| {
            purebin_posix::process::startup(p);
            purebin_machine::syscalls!(p, {
                GETPID  => purebin_posix::process::getpid,
                GETPPID => procs.getppid(),
                WRITEV  => fds.writev(),
            });
        },
    );

    let parent = k.process(
        purebin_machine::include_aligned!("../bin/parent"),
        &["parent"],
    );
    procs.process(parent, purebin_posix::fs::Tree::empty(), move |p, fds, _files| {
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            GETPID         => purebin_posix::process::getpid,
            PIPE2          => fds.pipe2(),
            DUP3           => fds.dup3(),
            FCNTL          => fds.fcntl(),
            RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
            // Its SIGCHLD handler runs when a child ends.
            RT_SIGACTION   => purebin_posix::signal::rt_sigaction,
            RT_SIGRETURN   => purebin_posix::signal::rt_sigreturn,
            KILL           => procs.kill(),
            CLONE          => procs.clone(),
            EXECVE         => procs.execve(),
            WAIT4          => procs.wait4(),
            WAITID         => procs.waitid(),
            SOCKETPAIR     => purebin_net::Sockets::new(purebin_net::Net::new(), fds).socketpair(),
        });
    });

    procs.on_exec(parent.program(), move |e| match e.path() {
        "/usr/bin/child" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
