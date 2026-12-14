//! Kernel for `edgecases`: Linux behaviors found by comparing purebin with
//! gVisor and Starnix (futex, epoll, mmap/brk, read/write, paths). Expected
//! output comes from real Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::poll::Poll;
use purebin_posix::{fd, mem, process, signal, thread, time};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/edgecases"),
        &["edgecases"],
    );

    // The program writes over its root in its layer.
    let root = Tree::empty();
    let fds = Fds::new(p);
    let files = Files::new(fds, root);
    let poll = Poll::new(fds);

    // Static, calling musl. process::startup without its ioctl: this one
    // knows descriptors (FIOCLEX).
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => process::set_tid_address,
        SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
        EXIT_GROUP        => process::exit,
        IOCTL             => fds.ioctl(),
    });
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        // Threads: pthread_create/join, mutex, condition variable, usleep.
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
        RT_SIGACTION    => signal::rt_sigaction_ignore,
        CLONE           => thread::clone,
        FUTEX           => thread::futex,
        EXIT            => thread::exit_thread,
        NANOSLEEP       => thread::nanosleep,
        CLOCK_NANOSLEEP => thread::clock_nanosleep,
        CLOCK_GETTIME   => time::clock_gettime,
        CLOCK_GETRES    => time::clock_getres,

        // epoll and eventfd.
        EVENTFD2        => poll.eventfd2(),

        // Files.
        OPENAT          => files.openat(),
        PREAD64         => fds.pread64(),
        PWRITE64        => fds.pwrite64(),
        FCNTL           => fds.fcntl(),
        DUP             => fds.dup(),
        DUP3            => fds.dup3(),
        FSTAT           => fds.fstat(),
        NEWFSTATAT      => files.newfstatat(),
        UNLINKAT        => files.unlinkat(),
        MKDIRAT         => files.mkdirat(),
        GETDENTS64      => fds.getdents64(),
        RENAMEAT        => files.renameat(),
        PIPE2           => fds.pipe2(),
        FTRUNCATE       => fds.ftruncate(),
    });
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    p
}
