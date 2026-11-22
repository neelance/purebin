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

/// A ready-made handler: which syscall it answers, its path (what to write
/// in `k.syscall`), the function, and its shortcut in one line.
pub struct Ready {
    pub nr: usize,
    pub path: &'static str,
    pub handler: Handler,
    /// What it does and which shortcut it takes; printed in stop reports and
    /// the syscall summary. Details are in the handler's doc comment.
    pub note: &'static str,
}

const fn r(nr: usize, path: &'static str, handler: Handler, note: &'static str) -> Ready {
    Ready { nr, path, handler, note }
}

/// Every ready-made handler, with its shortcut. This is the list to read when
/// planning a kernel; stop reports suggest from it. Add new handlers here.
#[rustfmt::skip]
pub const ALL: &[Ready] = &[
    // Reading and writing.
    r(nr::WRITE, "sys::io::write", io::write, "fd 1 → stdout, fd 2 → stderr, or a file opened for writing"),
    r(nr::WRITEV, "sys::io::writev", io::writev, "like write; a bad later buffer gives a short count"),
    r(nr::READ, "sys::io::read", io::read, "stdin (k.stdin, empty by default) and files"),
    r(nr::READV, "sys::io::readv", io::readv, "like read; a bad later buffer gives a short count"),
    r(nr::PREAD64, "sys::io::pread64", io::pread64, "files at an offset"),
    r(nr::PWRITE64, "sys::io::pwrite64", io::pwrite64, "files at an offset; on an O_APPEND fd appends (as Linux)"),
    r(nr::LSEEK, "sys::io::lseek", io::lseek, "stdin and files; stdout/stderr ESPIPE"),
    r(nr::CLOSE, "sys::io::close", io::close, ""),
    r(nr::FCNTL, "sys::io::fcntl", io::fcntl, "close-on-exec reads as set, locks always granted, F_SETFL toggles O_APPEND; F_DUPFD etc. UNSUPPORTED"),
    r(nr::IOCTL, "sys::io::ioctl_not_a_tty", io::ioctl_not_a_tty, "every ioctl fails with ENOTTY (nothing is a terminal)"),
    r(nr::PPOLL, "sys::io::ppoll_none_ready", io::ppoll_none_ready, "every fd valid, none ready, never blocks"),
    // Files by path (in-memory files and directories).
    r(nr::OPENAT, "sys::fs::openat", fs::openat, "read/write, O_CREAT/O_EXCL/O_TRUNC/O_APPEND; directories read-only; O_CREAT makes missing parent dirs"),
    r(nr::FSTAT, "sys::fs::fstat", fs::fstat, "files 0644, directories 0755, owned by root"),
    r(nr::NEWFSTATAT, "sys::fs::newfstatat", fs::newfstatat, "files 0644, directories 0755, owned by root; AT_EMPTY_PATH works"),
    r(nr::FTRUNCATE, "sys::fs::ftruncate", fs::ftruncate, ""),
    r(nr::TRUNCATE, "sys::fs::truncate", fs::truncate, ""),
    r(nr::UNLINKAT, "sys::fs::unlinkat", fs::unlinkat, "unlinked files live on while open; AT_REMOVEDIR removes empty directories"),
    r(nr::MKDIRAT, "sys::fs::mkdirat", fs::mkdirat, "makes missing parent dirs too (Linux: ENOENT); mode ignored (0755)"),
    r(nr::GETDENTS64, "sys::fs::getdents64", fs::getdents64, "lists ., .. and entries in creation order"),
    r(nr::RENAMEAT, "sys::fs::renameat", fs::renameat, "replaces the target; directories UNSUPPORTED"),
    r(nr::RENAMEAT2, "sys::fs::renameat", fs::renameat, "replaces the target; RENAME_NOREPLACE honored, RENAME_EXCHANGE and directories UNSUPPORTED"),
    r(nr::FSYNC, "sys::fs::fsync", fs::fsync, "nothing to flush (files are in RAM)"),
    r(nr::FDATASYNC, "sys::fs::fsync", fs::fsync, "nothing to flush (files are in RAM)"),
    r(nr::FCHOWN, "sys::fs::fchown_fchmod_ignore", fs::fchown_fchmod_ignore, "does nothing (all files root's, 0644)"),
    r(nr::FCHMOD, "sys::fs::fchown_fchmod_ignore", fs::fchown_fchmod_ignore, "does nothing (all files root's, 0644)"),
    r(nr::FCHOWNAT, "sys::fs::fchownat_fchmodat_ignore", fs::fchownat_fchmodat_ignore, "does nothing (all files root's, 0644)"),
    r(nr::FCHMODAT, "sys::fs::fchownat_fchmodat_ignore", fs::fchownat_fchmodat_ignore, "does nothing (all files root's, 0644)"),
    r(nr::FACCESSAT, "sys::fs::faccessat", fs::faccessat, "existing files readable and writable; exec → EACCES"),
    r(nr::FACCESSAT2, "sys::fs::faccessat", fs::faccessat, "existing files readable and writable; exec → EACCES"),
    r(nr::GETCWD, "sys::fs::getcwd", fs::getcwd, "always /"),
    // Memory (demand-zero, never freed).
    r(nr::BRK, "sys::mem::brk", mem::brk, "grows up to 64 MiB past the image; shrinking zeroes the released pages"),
    r(nr::MMAP, "sys::mem::mmap", mem::mmap, "demand-zero; files are copied in (private); address hints ignored; MAP_FIXED_NOREPLACE → EEXIST if in use"),
    r(nr::MREMAP, "sys::mem::mremap_copy", mem::mremap_copy, "grow = new region + copy (old one kept); shrink = same address"),
    r(nr::MUNMAP, "sys::ignore", ignore, "does nothing: memory is never freed or reused"),
    r(nr::MPROTECT, "sys::ignore", ignore, "does nothing: all pages stay read/write/execute"),
    r(nr::MADVISE, "sys::ignore", ignore, "does nothing"),
    // Process and threads.
    r(nr::EXIT, "sys::thread::exit_thread", thread::exit_thread, "ends the calling thread; the last one ends the program"),
    r(nr::EXIT_GROUP, "sys::process::exit", process::exit, "ends the kernel with the status"),
    r(nr::GETPID, "sys::process::getpid", process::getpid, "returns 1"),
    r(nr::GETTID, "sys::thread::gettid", thread::gettid, "the calling thread's id (main thread: 1)"),
    r(nr::GETUID, "sys::process::getuid_root", process::getuid_root, "returns 0 (root)"),
    r(nr::GETEUID, "sys::process::getuid_root", process::getuid_root, "returns 0 (root)"),
    r(nr::GETGID, "sys::process::getuid_root", process::getuid_root, "returns 0 (root)"),
    r(nr::GETEGID, "sys::process::getuid_root", process::getuid_root, "returns 0 (root)"),
    r(nr::UNAME, "sys::process::uname", process::uname, "Linux purebin 6.1.0-purebin #1 aarch64"),
    r(nr::PRLIMIT64, "sys::process::prlimit64", process::prlimit64, "unlimited except RLIMIT_NOFILE (fd table size) and RLIMIT_STACK; setting does nothing"),
    r(nr::SET_TID_ADDRESS, "sys::process::set_tid_address", process::set_tid_address, "returns the thread id; the address is cleared and woken at thread exit"),
    r(nr::SCHED_GETAFFINITY, "sys::process::sched_getaffinity_one_cpu", process::sched_getaffinity_one_cpu, "one CPU"),
    r(nr::CLONE, "sys::thread::clone", thread::clone, "threads only (CLONE_VM | CLONE_THREAD), no fork; cooperative, one CPU"),
    r(nr::FUTEX, "sys::thread::futex", thread::futex, "WAIT, WAIT_BITSET, WAKE, WAKE_BITSET, REQUEUE, CMP_REQUEUE; others UNSUPPORTED"),
    r(nr::SET_ROBUST_LIST, "sys::thread::set_robust_list", thread::set_robust_list, "checks the length; the list is never walked (no robust mutexes held at thread exit)"),
    r(nr::RSEQ, "sys::thread::rseq_unavailable", thread::rseq_unavailable, "ENOSYS: no restartable sequences (glibc works without)"),
    r(nr::NANOSLEEP, "sys::thread::nanosleep", thread::nanosleep, "blocks the thread; others run meanwhile"),
    r(nr::SCHED_YIELD, "sys::thread::sched_yield", thread::sched_yield, "switches to the next runnable thread"),
    r(nr::TGKILL, "sys::thread::tgkill_drop_sigurg", thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    r(nr::TKILL, "sys::thread::tgkill_drop_sigurg", thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    // Waiting for events.
    r(nr::EVENTFD2, "sys::poll::eventfd2", poll::eventfd2, "non-blocking eventfds only; EFD_SEMAPHORE UNSUPPORTED"),
    r(nr::EPOLL_CREATE1, "sys::poll::epoll_create1", poll::epoll_create1, "at most 8 instances"),
    r(nr::EPOLL_CTL, "sys::poll::epoll_ctl", poll::epoll_ctl, "regular files → EPERM (as Linux); EPOLLET/EPOLLONESHOT act level-triggered"),
    r(nr::EPOLL_PWAIT, "sys::poll::epoll_pwait", poll::epoll_pwait, "sleeps until an eventfd write or the timeout"),
    // Signals, time, randomness.
    r(nr::RT_SIGACTION, "sys::signal::rt_sigaction_ignore", signal::rt_sigaction_ignore, "accepted; signals are never delivered"),
    r(nr::RT_SIGPROCMASK, "sys::signal::rt_sigprocmask_ignore", signal::rt_sigprocmask_ignore, "accepted; signals are never delivered"),
    r(nr::SIGALTSTACK, "sys::signal::sigaltstack_ignore", signal::sigaltstack_ignore, "accepted; signals are never delivered"),
    r(nr::CLOCK_GETTIME, "sys::time::clock_gettime", time::clock_gettime, "wall clock starts at 2026-01-01 at boot"),
    r(nr::GETRANDOM, "sys::random::getrandom_deterministic", random::getrandom_deterministic, "same bytes every run"),
];

/// The ready-made handler for syscall `nr`, if there is one.
pub fn find(nr: usize) -> Option<&'static Ready> {
    ALL.iter().find(|r| r.nr == nr)
}

/// The shortcut note for ready-made handler `path` registered for syscall
/// `nr` (the same handler can mean different things for different syscalls,
/// e.g. `sys::ignore`). `None` for custom handlers.
pub fn note_for(nr: usize, path: &str) -> Option<&'static str> {
    ALL.iter().find(|r| r.nr == nr && r.path == path && !r.note.is_empty()).map(|r| r.note)
}
