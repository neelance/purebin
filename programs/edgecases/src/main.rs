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

    // Static musl C.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::IOCTL, sys::io::ioctl_not_a_tty);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);

    // Threads: pthread_create/join, mutex, condition variable, usleep.
    k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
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
    k.syscall(nr::EPOLL_CREATE1, sys::poll::epoll_create1);
    k.syscall(nr::EPOLL_CTL, sys::poll::epoll_ctl);
    k.syscall(nr::EPOLL_PWAIT, sys::poll::epoll_pwait);
    k.syscall(nr::EVENTFD2, sys::poll::eventfd2);

    // Memory.
    k.syscall(nr::BRK, sys::mem::brk);

    // Files.
    k.syscall(nr::OPENAT, sys::fs::openat);
    k.syscall(nr::READ, sys::io::read);
    k.syscall(nr::WRITE, sys::io::write);
    k.syscall(nr::READV, sys::io::readv);
    k.syscall(nr::WRITEV, sys::io::writev);
    k.syscall(nr::PREAD64, sys::io::pread64);
    k.syscall(nr::PWRITE64, sys::io::pwrite64);
    k.syscall(nr::LSEEK, sys::io::lseek);
    k.syscall(nr::FCNTL, sys::io::fcntl);
    k.syscall(nr::CLOSE, sys::io::close);
    k.syscall(nr::FSTAT, sys::fs::fstat);
    k.syscall(nr::NEWFSTATAT, sys::fs::newfstatat);
    k.syscall(nr::UNLINKAT, sys::fs::unlinkat);
    k.syscall(nr::MKDIRAT, sys::fs::mkdirat);
    k.syscall(nr::GETDENTS64, sys::fs::getdents64);
    // zig's malloc (first used by opendir) asks for the CPU count.
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
}
