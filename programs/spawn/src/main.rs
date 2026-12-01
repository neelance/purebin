//! Kernel for a program that starts another (`sys::spawn`): `bin/parent`
//! calls `posix_spawn` (vfork, then `execve`) with the child's stdout on a
//! pipe, reads it and waits for the child. Which program an `execve`
//! starts is decided here, by the parent's exec handler, not by a file
//! system: `/usr/bin/child` runs `bin/child`, anything else is refused.
//! See NOTES.md.

#![no_std]
#![no_main]

use purebin::syscall::Errno;
use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = sys::spawn::Processes::new();

    let child = procs.template(k, "child", purebin::include_aligned!("../bin/child"), |p, fds, _files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            GETPID          => sys::process::getpid,
            GETPPID         => procs.getppid(),
            IOCTL           => sys::console::ioctl_not_a_tty,
            WRITEV          => fds.writev(),
            EXIT_GROUP      => sys::process::exit,
        });
    });

    let parent = k.program(purebin::include_aligned!("../bin/parent"), &["parent"]);
    procs.program(parent, sys::fs::Tree::empty(), move |p, fds, _files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            GETPID          => sys::process::getpid,
            IOCTL           => sys::console::ioctl_not_a_tty,
            PIPE2           => sys::pipe::Pipes::new(fds).pipe2(),
            READ            => fds.read(),
            WRITEV          => fds.writev(),
            WRITE           => fds.write(),
            CLOSE           => fds.close(),
            DUP3            => fds.dup3(),
            FCNTL           => fds.fcntl(),
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            EXIT_GROUP      => sys::process::exit,
        });
    });

    procs.on_exec(parent.template(), move |e| match e.path() {
        "/usr/bin/child" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
