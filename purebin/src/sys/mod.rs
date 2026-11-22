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
/// in `k.syscall`), and its shortcut in one line.
///
/// Only strings: a function pointer here would link every ready-made
/// handler (and what it uses) into every kernel, whether registered or not.
pub struct Ready {
    pub nr: usize,
    pub path: &'static str,
    /// What it does and which shortcut it takes; printed in stop reports and
    /// the syscall summary. Details are in the handler's doc comment.
    pub note: &'static str,
}

/// `r!(nr::WRITE, io::write, "note")`: an entry of [`ALL`]. The path string
/// (`"sys::io::write"`) comes from the path itself, which the compiler
/// checks names a handler (through a `const` that emits no code or data).
macro_rules! r {
    ($nr:expr, $($path:ident)::+, $note:expr) => {{
        const _: Handler = $($path)::+;
        Ready { nr: $nr, path: concat!("sys", $("::", stringify!($path)),+), note: $note }
    }};
}

/// Every ready-made handler, with its shortcut. This is the list to read when
/// planning a kernel; stop reports suggest from it. Add new handlers here.
#[rustfmt::skip]
pub const ALL: &[Ready] = &[
    // Reading and writing.
    r!(nr::WRITE, io::write, "fd 1 → stdout, fd 2 → stderr, or a file opened for writing"),
    r!(nr::WRITEV, io::writev, "like write; a bad later buffer gives a short count"),
    r!(nr::READ, io::read, "stdin (k.stdin, empty by default) and files"),
    r!(nr::READV, io::readv, "like read; a bad later buffer gives a short count"),
    r!(nr::PREAD64, io::pread64, "files at an offset"),
    r!(nr::PWRITE64, io::pwrite64, "files at an offset; on an O_APPEND fd appends (as Linux)"),
    r!(nr::LSEEK, io::lseek, "stdin and files; stdout/stderr ESPIPE"),
    r!(nr::CLOSE, io::close, ""),
    r!(nr::FCNTL, io::fcntl, "close-on-exec reads as set, locks always granted, F_SETFL toggles O_APPEND; F_DUPFD etc. UNSUPPORTED"),
    r!(nr::IOCTL, io::ioctl_not_a_tty, "every ioctl fails with ENOTTY (nothing is a terminal)"),
    r!(nr::PPOLL, io::ppoll_none_ready, "every fd valid, none ready, never blocks"),
    // Files by path (in-memory files and directories).
    r!(nr::OPENAT, fs::openat, "read/write, O_CREAT/O_EXCL/O_TRUNC/O_APPEND; directories read-only; O_CREAT makes missing parent dirs"),
    r!(nr::FSTAT, fs::fstat, "files 0644, directories 0755, owned by root"),
    r!(nr::NEWFSTATAT, fs::newfstatat, "files 0644, directories 0755, owned by root; AT_EMPTY_PATH works"),
    r!(nr::FTRUNCATE, fs::ftruncate, ""),
    r!(nr::TRUNCATE, fs::truncate, ""),
    r!(nr::UNLINKAT, fs::unlinkat, "unlinked files live on while open; AT_REMOVEDIR removes empty directories"),
    r!(nr::MKDIRAT, fs::mkdirat, "makes missing parent dirs too (Linux: ENOENT); mode ignored (0755)"),
    r!(nr::GETDENTS64, fs::getdents64, "lists ., .. and entries in creation order"),
    r!(nr::RENAMEAT, fs::renameat, "replaces the target; directories UNSUPPORTED"),
    r!(nr::RENAMEAT2, fs::renameat, "replaces the target; RENAME_NOREPLACE honored, RENAME_EXCHANGE and directories UNSUPPORTED"),
    r!(nr::FSYNC, fs::fsync, "nothing to flush (files are in RAM)"),
    r!(nr::FDATASYNC, fs::fsync, "nothing to flush (files are in RAM)"),
    r!(nr::FCHOWN, fs::fchown_fchmod_ignore, "does nothing (all files root's, 0644)"),
    r!(nr::FCHMOD, fs::fchown_fchmod_ignore, "does nothing (all files root's, 0644)"),
    r!(nr::FCHOWNAT, fs::fchownat_fchmodat_ignore, "does nothing (all files root's, 0644)"),
    r!(nr::FCHMODAT, fs::fchownat_fchmodat_ignore, "does nothing (all files root's, 0644)"),
    r!(nr::FACCESSAT, fs::faccessat, "existing files readable and writable; exec → EACCES"),
    r!(nr::FACCESSAT2, fs::faccessat, "existing files readable and writable; exec → EACCES"),
    r!(nr::GETCWD, fs::getcwd, "always /"),
    // Memory (demand-zero, never freed).
    r!(nr::BRK, mem::brk, "grows up to 64 MiB past the image; shrinking zeroes the released pages"),
    r!(nr::MMAP, mem::mmap, "demand-zero; files are copied in (private); address hints ignored; MAP_FIXED_NOREPLACE → EEXIST if in use"),
    r!(nr::MREMAP, mem::mremap_copy, "grow = new region + copy (old one kept); shrink = same address"),
    r!(nr::MUNMAP, ignore, "does nothing: memory is never freed or reused"),
    r!(nr::MPROTECT, ignore, "does nothing: all pages stay read/write/execute"),
    r!(nr::MADVISE, ignore, "does nothing"),
    // Process and threads.
    r!(nr::EXIT, thread::exit_thread, "ends the calling thread; the last one ends the program"),
    r!(nr::EXIT_GROUP, process::exit, "ends the kernel with the status"),
    r!(nr::GETPID, process::getpid, "returns 1"),
    r!(nr::GETTID, thread::gettid, "the calling thread's id (main thread: 1)"),
    r!(nr::GETUID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETEUID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETGID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETEGID, process::getuid_root, "returns 0 (root)"),
    r!(nr::UNAME, process::uname, "Linux purebin 6.1.0-purebin #1 aarch64"),
    r!(nr::PRLIMIT64, process::prlimit64, "unlimited except RLIMIT_NOFILE (fd table size) and RLIMIT_STACK; setting does nothing"),
    r!(nr::SET_TID_ADDRESS, process::set_tid_address, "returns the thread id; the address is cleared and woken at thread exit"),
    r!(nr::SCHED_GETAFFINITY, process::sched_getaffinity_one_cpu, "one CPU"),
    r!(nr::CLONE, thread::clone, "threads only (CLONE_VM | CLONE_THREAD), no fork; cooperative, one CPU"),
    r!(nr::FUTEX, thread::futex, "WAIT, WAIT_BITSET, WAKE, WAKE_BITSET, REQUEUE, CMP_REQUEUE; others UNSUPPORTED"),
    r!(nr::SET_ROBUST_LIST, thread::set_robust_list, "checks the length; the list is never walked (no robust mutexes held at thread exit)"),
    r!(nr::RSEQ, thread::rseq_unavailable, "ENOSYS: no restartable sequences (glibc works without)"),
    r!(nr::NANOSLEEP, thread::nanosleep, "blocks the thread; others run meanwhile"),
    r!(nr::SCHED_YIELD, thread::sched_yield, "switches to the next runnable thread"),
    r!(nr::TGKILL, thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    r!(nr::TKILL, thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    // Waiting for events.
    r!(nr::EVENTFD2, poll::eventfd2, "non-blocking eventfds only; EFD_SEMAPHORE UNSUPPORTED"),
    r!(nr::EPOLL_CREATE1, poll::epoll_create1, "at most 8 instances"),
    r!(nr::EPOLL_CTL, poll::epoll_ctl, "regular files → EPERM (as Linux); EPOLLET/EPOLLONESHOT act level-triggered"),
    r!(nr::EPOLL_PWAIT, poll::epoll_pwait, "sleeps until an eventfd write or the timeout"),
    // Signals, time, randomness.
    r!(nr::RT_SIGACTION, signal::rt_sigaction_ignore, "accepted; signals are never delivered"),
    r!(nr::RT_SIGPROCMASK, signal::rt_sigprocmask_ignore, "accepted; signals are never delivered"),
    r!(nr::SIGALTSTACK, signal::sigaltstack_ignore, "accepted; signals are never delivered"),
    r!(nr::CLOCK_GETTIME, time::clock_gettime, "wall clock starts at 2026-01-01 at boot"),
    r!(nr::GETRANDOM, random::getrandom_deterministic, "same bytes every run"),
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
