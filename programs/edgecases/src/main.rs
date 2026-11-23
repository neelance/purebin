//! Kernel for `edgecases`: Linux behaviors found by comparing purebin with
//! gVisor and Starnix (futex, epoll, mmap/brk, read/write, paths). Expected
//! output comes from real Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/edgecases"), &["edgecases"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files), the path syscalls over them, and
    // eventfd/epoll.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // Static musl C.
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,

        // Threads: pthread_create/join, mutex, condition variable, usleep.
        MMAP              => sys::mem::mmap,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT          => sys::ignore,
        // Shortcut: memory is never freed (stacks of joined threads).
        MUNMAP            => sys::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        CLONE             => sys::thread::clone,
        FUTEX             => sys::thread::futex,
        EXIT              => sys::thread::exit_thread,
        NANOSLEEP         => sys::thread::nanosleep,
        CLOCK_GETTIME     => sys::time::clock_gettime,

        // epoll and eventfd.
        EPOLL_CREATE1     => poll.epoll_create1(),
        EPOLL_CTL         => poll.epoll_ctl(),
        EPOLL_PWAIT       => poll.epoll_pwait(),
        EVENTFD2          => poll.eventfd2(),

        // Memory.
        BRK               => sys::mem::brk,

        // Files.
        OPENAT            => files.openat(),
        READ              => fds.read(),
        WRITE             => fds.write(),
        READV             => fds.readv(),
        WRITEV            => fds.writev(),
        PREAD64           => fds.pread64(),
        PWRITE64          => fds.pwrite64(),
        LSEEK             => fds.lseek(),
        FCNTL             => fds.fcntl(),
        DUP               => fds.dup(),
        DUP3              => fds.dup3(),
        CLOSE             => fds.close(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        UNLINKAT          => files.unlinkat(),
        MKDIRAT           => files.mkdirat(),
        GETDENTS64        => fds.getdents64(),
        RENAMEAT          => files.renameat(),
        PIPE2             => pipes.pipe2(),
        FTRUNCATE         => fds.ftruncate(),
        // zig's malloc (first used by opendir) asks for the CPU count.
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
    });
}
