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

    // Static musl C.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);

    // Threads: pthread_create/join, mutex, condition variable, usleep.
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed (stacks of joined threads).
    p.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: no signal is ever delivered.
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::CLONE, sys::thread::clone);
    p.syscall(nr::FUTEX, sys::thread::futex);
    p.syscall(nr::EXIT, sys::thread::exit_thread);
    p.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);

    // epoll and eventfd.
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
    p.syscall(nr::EVENTFD2, poll.eventfd2());

    // Memory.
    p.syscall(nr::BRK, sys::mem::brk);

    // Files.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::READV, fds.readv());
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::PWRITE64, fds.pwrite64());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::DUP, fds.dup());
    p.syscall(nr::DUP3, fds.dup3());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    p.syscall(nr::MKDIRAT, files.mkdirat());
    p.syscall(nr::GETDENTS64, fds.getdents64());
    // zig's malloc (first used by opendir) asks for the CPU count.
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
}
