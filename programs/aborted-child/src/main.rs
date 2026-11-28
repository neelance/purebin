//! Kernel for a child the kernel aborts: `writer` writes more than its
//! file system may hold (`Ram::ram_limit`), so its run is aborted; its
//! parent, waiting in `waitpid`, must learn it ended (killed, as on Linux
//! when the kernel kills a process). See NOTES.md.

#![no_std]
#![no_main]

use purebin::syscall::Errno;
use purebin::{Kernel, Program};
use purebin_posix as sys;
use sys::fd::Fds;
use sys::fs::{Files, Namespace, Ram};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = sys::spawn::Processes::new();
    let root = Ram::new();
    root.dir("/tmp");
    root.ram_limit(256 << 10); // the writer wants 1 MiB
    let ns = Namespace::new(root, |_| {});
    // What both get: their files, stdio, exit.
    let common = move |p: &'static Program, fds: &'static Fds, files: &'static Files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            GETPID          => sys::process::getpid,
            IOCTL           => sys::console::ioctl_not_a_tty,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            BRK             => sys::mem::brk,
            EXIT_GROUP      => sys::process::exit,
        });
    };
    let writer = procs.template(k, "writer", purebin::include_aligned!("../bin/writer"), move |p, fds| {
        common(p, fds, ns.files(fds));
    });
    let parent = procs.program(k, purebin::include_aligned!("../bin/parent"), &["parent"], move |p, fds| {
        common(p, fds, ns.files(fds));
        purebin::syscalls!(p, {
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            PIPE2           => sys::pipe::Pipes::new(fds).pipe2(),
            FCNTL           => fds.fcntl(),
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
        });
    });
    procs.on_exec(parent.template(), move |e| match e.path() {
        "/usr/bin/writer" => e.run(writer),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
