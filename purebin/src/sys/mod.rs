//! Ready-made syscall handlers: plain functions you register one by one.
//!
//! ```ignore
//! k.syscall(nr::WRITE, sys::io::write);
//! k.syscall(nr::MUNMAP, sys::ignore); // shortcut visible at the call site
//! ```
//!
//! Each handler documents its shortcuts. When one doesn't fit your program,
//! replace the function on that line with your own (a `fn` or a closure).

pub mod fs;
pub mod io;
pub mod mem;
pub mod poll;
pub mod process;
pub mod random;
pub mod signal;
pub mod thread;
pub mod time;

use crate::syscall::Handler;
use crate::{handler, nr};

handler! {
    /// Does nothing and returns 0. For syscalls whose effect the program
    /// doesn't depend on (e.g. `munmap` when memory is never reused, `madvise`).
    pub fn ignore(_ctx) -> SysResult {
        Ok(0)
    }
}

/// Every ready-made handler: syscall number, path, function. Stop reports use
/// this to suggest a handler. Add new handlers here.
pub const ALL: &[(usize, &str, Handler)] = &[
    (nr::WRITE, "sys::io::write", io::write),
    (nr::WRITEV, "sys::io::writev", io::writev),
    (nr::READ, "sys::io::read", io::read),
    (nr::READV, "sys::io::readv", io::readv),
    (nr::PREAD64, "sys::io::pread64", io::pread64),
    (nr::PWRITE64, "sys::io::pwrite64", io::pwrite64),
    (nr::LSEEK, "sys::io::lseek", io::lseek),
    (nr::CLOSE, "sys::io::close", io::close),
    (nr::OPENAT, "sys::fs::openat", fs::openat),
    (nr::FSTAT, "sys::fs::fstat", fs::fstat),
    (nr::NEWFSTATAT, "sys::fs::newfstatat", fs::newfstatat),
    (nr::FTRUNCATE, "sys::fs::ftruncate", fs::ftruncate),
    (nr::TRUNCATE, "sys::fs::truncate", fs::truncate),
    (nr::UNLINKAT, "sys::fs::unlinkat", fs::unlinkat),
    (nr::RENAMEAT, "sys::fs::renameat", fs::renameat),
    (nr::RENAMEAT2, "sys::fs::renameat", fs::renameat),
    (nr::FSYNC, "sys::fs::fsync", fs::fsync),
    (nr::FCHOWN, "sys::fs::fchown_fchmod_ignore", fs::fchown_fchmod_ignore),
    (nr::FCHMOD, "sys::fs::fchown_fchmod_ignore", fs::fchown_fchmod_ignore),
    (nr::FCHOWNAT, "sys::fs::fchownat_fchmodat_ignore", fs::fchownat_fchmodat_ignore),
    (nr::FCHMODAT, "sys::fs::fchownat_fchmodat_ignore", fs::fchownat_fchmodat_ignore),
    (nr::FDATASYNC, "sys::fs::fsync", fs::fsync),
    (nr::FCNTL, "sys::io::fcntl", io::fcntl),
    (nr::FACCESSAT, "sys::fs::faccessat", fs::faccessat),
    (nr::FACCESSAT2, "sys::fs::faccessat", fs::faccessat),
    (nr::IOCTL, "sys::io::ioctl_not_a_tty", io::ioctl_not_a_tty),
    (nr::PPOLL, "sys::io::ppoll_none_ready", io::ppoll_none_ready),
    (nr::BRK, "sys::mem::brk", mem::brk),
    (nr::MMAP, "sys::mem::mmap_anonymous", mem::mmap_anonymous),
    (nr::MREMAP, "sys::mem::mremap_copy", mem::mremap_copy),
    (nr::MUNMAP, "sys::ignore", ignore),
    (nr::MPROTECT, "sys::ignore", ignore),
    (nr::MADVISE, "sys::ignore", ignore),
    (nr::EXIT, "sys::thread::exit_thread", thread::exit_thread),
    (nr::EXIT_GROUP, "sys::process::exit", process::exit),
    (nr::GETPID, "sys::process::getpid", process::getpid),
    (nr::GETUID, "sys::process::getuid_root", process::getuid_root),
    (nr::GETEUID, "sys::process::getuid_root", process::getuid_root),
    (nr::GETGID, "sys::process::getuid_root", process::getuid_root),
    (nr::GETEGID, "sys::process::getuid_root", process::getuid_root),
    (nr::UNAME, "sys::process::uname", process::uname),
    (nr::PRLIMIT64, "sys::process::prlimit64", process::prlimit64),
    (nr::GETCWD, "sys::fs::getcwd", fs::getcwd),
    (nr::GETTID, "sys::thread::gettid", thread::gettid),
    (nr::CLONE, "sys::thread::clone", thread::clone),
    (nr::FUTEX, "sys::thread::futex", thread::futex),
    (nr::NANOSLEEP, "sys::thread::nanosleep", thread::nanosleep),
    (nr::SCHED_YIELD, "sys::thread::sched_yield", thread::sched_yield),
    (nr::TGKILL, "sys::thread::tgkill_drop_sigurg", thread::tgkill_drop_sigurg),
    (nr::TKILL, "sys::thread::tgkill_drop_sigurg", thread::tgkill_drop_sigurg),
    (nr::EVENTFD2, "sys::poll::eventfd2", poll::eventfd2),
    (nr::EPOLL_CREATE1, "sys::poll::epoll_create1", poll::epoll_create1),
    (nr::EPOLL_CTL, "sys::poll::epoll_ctl", poll::epoll_ctl),
    (nr::EPOLL_PWAIT, "sys::poll::epoll_pwait", poll::epoll_pwait),
    (nr::SET_TID_ADDRESS, "sys::process::set_tid_address", process::set_tid_address),
    (nr::SCHED_GETAFFINITY, "sys::process::sched_getaffinity_one_cpu", process::sched_getaffinity_one_cpu),
    (nr::RT_SIGACTION, "sys::signal::rt_sigaction_ignore", signal::rt_sigaction_ignore),
    (nr::RT_SIGPROCMASK, "sys::signal::rt_sigprocmask_ignore", signal::rt_sigprocmask_ignore),
    (nr::SIGALTSTACK, "sys::signal::sigaltstack_ignore", signal::sigaltstack_ignore),
    (nr::CLOCK_GETTIME, "sys::time::clock_gettime", time::clock_gettime),
    (nr::GETRANDOM, "sys::random::getrandom_deterministic", random::getrandom_deterministic),
];

/// Path of the ready-made handler for syscall `nr`, if there is one.
pub fn find(nr: usize) -> Option<&'static str> {
    ALL.iter().find(|(n, _, _)| *n == nr).map(|(_, path, _)| *path)
}
