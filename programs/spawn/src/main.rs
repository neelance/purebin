//! Kernel for a program that starts another (`purebin_posix::spawn`): `bin/parent`
//! calls `posix_spawn` (vfork, then `execve`) with the child's stdout on a
//! pipe, reads it and waits for the child. Which program an `execve`
//! starts is decided here, by the parent's exec handler, not by a file
//! system: `/usr/bin/child` runs `bin/child`, anything else is refused.
//! See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::syscall::Errno;
use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = purebin_posix::spawn::Processes::new();

    let child = procs.program(k, "child", purebin_machine::include_aligned!("../bin/child"), |p, fds, _files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            GETPID          => purebin_posix::process::getpid,
            GETPPID         => procs.getppid(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            WRITEV          => fds.writev(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });

    let parent = k.process(purebin_machine::include_aligned!("../bin/parent"), &["parent"]);
    procs.process(parent, purebin_posix::fs::Tree::empty(), move |p, fds, _files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            GETPID          => purebin_posix::process::getpid,
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            PIPE2           => purebin_posix::pipe::Pipes::new(fds).pipe2(),
            READ            => fds.read(),
            WRITEV          => fds.writev(),
            WRITE           => fds.write(),
            CLOSE           => fds.close(),
            DUP3            => fds.dup3(),
            FCNTL           => fds.fcntl(),
            RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            MMAP            => purebin_posix::mem::mmap,
            MUNMAP          => purebin_posix::mem::munmap,
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });

    procs.on_exec(parent.program(), move |e| match e.path() {
        "/usr/bin/child" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
