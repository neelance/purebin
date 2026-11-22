//! Kernel for `edgecases`: Linux behaviors found by comparing purebin with
//! gVisor and Starnix (futex, epoll, mmap/brk, read/write, paths). Expected
//! output comes from real Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/edgecases"), &["edgecases"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files), the path syscalls over them, and
    // eventfd/epoll.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);

    // Static musl C.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);

    // Threads: pthread_create/join, mutex, condition variable, usleep.
    k.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: guard pages are not enforced (all pages are RWX).
    k.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed (stacks of joined threads).
    k.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: no signal is ever delivered.
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::CLONE, sys::thread::clone);
    k.syscall(nr::FUTEX, sys::thread::futex);
    k.syscall(nr::EXIT, sys::thread::exit_thread);
    k.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);

    // epoll and eventfd.
    k.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    k.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    k.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
    k.syscall(nr::EVENTFD2, poll.eventfd2());

    // Memory.
    k.syscall(nr::BRK, sys::mem::brk);

    // Files.
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::READV, fds.readv());
    k.syscall(nr::WRITEV, fds.writev());
    k.syscall(nr::PREAD64, fds.pread64());
    k.syscall(nr::PWRITE64, fds.pwrite64());
    k.syscall(nr::LSEEK, fds.lseek());
    k.syscall(nr::FCNTL, fds.fcntl());
    k.syscall(nr::DUP, fds.dup());
    k.syscall(nr::DUP3, fds.dup3());
    k.syscall(nr::CLOSE, fds.close());
    k.syscall(nr::FSTAT, fds.fstat());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::UNLINKAT, files.unlinkat());
    k.syscall(nr::MKDIRAT, files.mkdirat());
    k.syscall(nr::GETDENTS64, fds.getdents64());
    // zig's malloc (first used by opendir) asks for the CPU count.
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
}
