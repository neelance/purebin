//! Ready-made syscall handlers: plain functions you register one by one.
//!
//! ```ignore
//! p.syscall(nr::WRITE, sys::console::write);
//! p.syscall(nr::MPROTECT, sys::ignore); // shortcut visible at the call site
//! ```
//!
//! Handlers that need state belong to a subsystem instance and are bound to
//! it: `let fds = sys::fd::Fds::new();` then `p.syscall(nr::READ, fds.read())`
//! (see [`fd`], [`fs`], [`poll`]). A kernel only contains the subsystems it
//! creates.
//!
//! Each handler documents its shortcuts. When one doesn't fit your program,
//! replace the function on that line with your own (a `fn` or a closure).

pub mod cache;
pub mod console;
pub mod dashboard;
pub mod download;
pub mod fd;
pub mod fs;
pub mod git;
pub mod map;
pub mod mem;
pub mod net;
pub mod nix;
pub mod npm;
pub mod pipe;
pub mod poll;
pub mod process;
pub mod random;
pub mod rerun;
pub mod signal;
pub mod spawn;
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

handler! {
    /// Fails with `ENOSYS`, as a Linux kernel without the feature would
    /// (built without it, or too old). For syscalls programs probe and work
    /// without, e.g. `io_uring_setup` (libuv then uses epoll and threads).
    /// Unlike an unregistered syscall, this doesn't stop the kernel, and the
    /// registration documents the choice.
    pub fn unavailable(_ctx) -> SysResult {
        Err(crate::Errno::ENOSYS)
    }
}

handler! {
    /// `socket(domain, type, protocol)`: fails with `EAFNOSUPPORT`, as on a
    /// kernel built without networking. glibc's `getifaddrs` (netlink) then
    /// reports no interfaces; programs that need the network can't work.
    pub fn no_sockets(_ctx) -> SysResult {
        Err(crate::Errno::EAFNOSUPPORT)
    }
}

/// A ready-made handler: which syscall it answers, its path (what to write
/// in `p.syscall`), and its shortcut in one line.
///
/// Only strings: a function pointer here would link every ready-made
/// handler (and what it uses) into every kernel, whether registered or not.
pub struct Ready {
    pub nr: usize,
    /// What to write in `p.syscall`, e.g. `sys::console::write` or `fds.read()`.
    pub path: &'static str,
    /// For a bound handler, the line that creates its subsystem instance
    /// (e.g. `let fds = sys::fd::Fds::new();`); empty otherwise.
    pub needs: &'static str,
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
        Ready { nr: $nr, path: concat!("sys", $("::", stringify!($path)),+), needs: "", note: $note }
    }};
}

/// `b!(nr::READ, fds.read(), fd::Fds, FDS, "note")`: an entry for a handler
/// bound to a subsystem instance; `FDS` is the line that creates it. The
/// compiler checks the method exists.
macro_rules! b {
    ($nr:expr, $var:ident . $method:ident (), $($ty:ident)::+, $needs:expr, $note:expr) => {{
        const _: () = { let _ = $($ty)::+::$method; };
        Ready { nr: $nr, path: concat!(stringify!($var), ".", stringify!($method), "()"), needs: $needs, note: $note }
    }};
}

const FDS: &str = "let fds = sys::fd::Fds::new();";
const FILES: &str = "let files = sys::fs::Files::new(fds, root);  // root: sys::fs::Ram::new()";
const POLL: &str = "let poll = sys::poll::Poll::new(fds);";
const PIPES: &str = "let pipes = sys::pipe::Pipes::new(fds);";
const PROCS: &str = "let procs = sys::spawn::Processes::new();  // programs from procs.program(...), see sys::spawn";
const ENTROPY: &str = "let entropy = sys::random::Entropy::open(purebin::host_entropy!());";
const SOCKETS: &str = "let sockets = sys::net::Sockets::new(net, fds);  // net: sys::net::Net::new()";

/// Every ready-made handler, with its shortcut. This is the list to read when
/// planning a kernel; stop reports suggest from it. Add new handlers here.
#[rustfmt::skip]
pub const ALL: &[Ready] = &[
    // The console without a descriptor table (programs that only print).
    r!(nr::WRITE, console::write, "fd 1 → stdout, fd 2 → stderr, others EBADF; no fd table"),
    r!(nr::WRITEV, console::writev, "fd 1 → stdout, fd 2 → stderr, others EBADF; no fd table"),
    r!(nr::IOCTL, console::ioctl_not_a_tty, "every ioctl fails with ENOTTY (nothing is a terminal)"),
    r!(nr::PPOLL, console::ppoll_none_ready, "every fd valid, none ready, never blocks"),
    // File descriptors (stdin, stdout, stderr, files, eventfds, ...).
    b!(nr::WRITE, fds.write(), fd::Fds, FDS, "stdout, stderr, files opened for writing, eventfds"),
    b!(nr::WRITEV, fds.writev(), fd::Fds, FDS, "like write; a bad later buffer gives a short count"),
    b!(nr::READ, fds.read(), fd::Fds, FDS, "stdin (fds.stdin, empty by default), files, eventfds"),
    b!(nr::READV, fds.readv(), fd::Fds, FDS, "like read; a bad later buffer gives a short count"),
    b!(nr::PREAD64, fds.pread64(), fd::Fds, FDS, "files at an offset"),
    b!(nr::PWRITE64, fds.pwrite64(), fd::Fds, FDS, "files at an offset; on an O_APPEND fd appends (as Linux)"),
    b!(nr::PREADV, fds.preadv(), fd::Fds, FDS, "readv at an offset"),
    b!(nr::PWRITEV, fds.pwritev(), fd::Fds, FDS, "writev at an offset; on an O_APPEND fd appends (as Linux)"),
    b!(nr::LSEEK, fds.lseek(), fd::Fds, FDS, "stdin and files; others ESPIPE"),
    b!(nr::CLOSE, fds.close(), fd::Fds, FDS, ""),
    b!(nr::DUP, fds.dup(), fd::Fds, FDS, "shares the open file and its offset"),
    b!(nr::DUP3, fds.dup3(), fd::Fds, FDS, "dup2 on AArch64; closes the target silently"),
    b!(nr::FCNTL, fds.fcntl(), fd::Fds, FDS, "F_DUPFD, close-on-exec kept, locks always granted, F_SETFL toggles O_APPEND"),
    b!(nr::FSTAT, fds.fstat(), fd::Fds, FDS, "files 0644, directories 0755, owned by root; stdio a tty"),
    b!(nr::FTRUNCATE, fds.ftruncate(), fd::Fds, FDS, ""),
    b!(nr::GETDENTS64, fds.getdents64(), fd::Fds, FDS, "lists ., .. and entries in creation order"),
    b!(nr::FSYNC, fds.fsync(), fd::Fds, FDS, "nothing to flush (files are in RAM)"),
    b!(nr::FDATASYNC, fds.fsync(), fd::Fds, FDS, "nothing to flush (files are in RAM)"),
    b!(nr::FCHOWN, fds.fchown_fchmod_ignore(), fd::Fds, FDS, "does nothing (all files root's, 0644)"),
    b!(nr::FCHMOD, fds.fchown_fchmod_ignore(), fd::Fds, FDS, "does nothing (all files root's, 0644)"),
    // Files by path (in-memory files and directories).
    b!(nr::OPENAT, files.openat(), fs::Files, FILES, "read/write, O_CREAT/O_EXCL/O_TRUNC/O_APPEND/O_NOFOLLOW; follows symlinks; directories read-only"),
    b!(nr::LINKAT, files.linkat(), fs::Files, FILES, "no hard links: EPERM (as FAT); ENOENT/EEXIST first"),
    b!(nr::CHDIR, files.chdir(), fs::Files, FILES, "relative paths start there until the program restarts"),
    b!(nr::GETCWD, files.getcwd(), fs::Files, FILES, "the directory chdir set"),
    b!(nr::NEWFSTATAT, files.newfstatat(), fs::Files, FILES, "files 0644, directories 0755, owned by root; AT_SYMLINK_NOFOLLOW (lstat), AT_EMPTY_PATH"),
    b!(nr::STATX, files.statx(), fs::Files, FILES, "basic fields as newfstatat (no birth time); AT_SYMLINK_NOFOLLOW, AT_EMPTY_PATH"),
    b!(nr::TRUNCATE, files.truncate(), fs::Files, FILES, ""),
    b!(nr::UNLINKAT, files.unlinkat(), fs::Files, FILES, "unlinked files live on while open; AT_REMOVEDIR removes empty directories"),
    b!(nr::MKDIRAT, files.mkdirat(), fs::Files, FILES, "mode ignored (0755)"),
    b!(nr::RENAMEAT, files.renameat(), fs::Files, FILES, "replaces the target; directories UNSUPPORTED"),
    b!(nr::RENAMEAT2, files.renameat(), fs::Files, FILES, "replaces the target; RENAME_NOREPLACE honored, RENAME_EXCHANGE and directories UNSUPPORTED"),
    b!(nr::SYMLINKAT, files.symlinkat(), fs::Files, FILES, "the target isn't checked (links may dangle)"),
    b!(nr::READLINKAT, files.readlinkat(), fs::Files, FILES, "EINVAL for anything but a link"),
    b!(nr::FCHOWNAT, files.fchownat_fchmodat_ignore(), fs::Files, FILES, "does nothing (all files root's, 0644)"),
    b!(nr::FCHMODAT, files.fchownat_fchmodat_ignore(), fs::Files, FILES, "does nothing (all files root's, 0644)"),
    b!(nr::FACCESSAT, files.faccessat(), fs::Files, FILES, "existing files readable and writable; X_OK: directories and executable entries yes, files EACCES"),
    b!(nr::FACCESSAT2, files.faccessat(), fs::Files, FILES, "existing files readable and writable; X_OK: directories and executable entries yes, files EACCES"),
    r!(nr::GETCWD, fs::getcwd, "always / (files.getcwd() follows chdir)"),
    // Memory (demand-zero; addresses never reused).
    r!(nr::BRK, mem::brk, "grows up to 64 MiB past the image; shrinking zeroes the released pages"),
    r!(nr::MMAP, mem::mmap, "anonymous only (files: fds.mmap()); address hints ignored; MAP_FIXED_NOREPLACE → EEXIST if in use"),
    b!(nr::MMAP, fds.mmap(), fd::Fds, FDS, "anonymous memory and files (private: page-aligned embedded contents mapped in place, copy-on-write, else copied in); address hints ignored"),
    r!(nr::MREMAP, mem::mremap_copy, "grow = new region + copy (old one kept); shrink = same address"),
    r!(nr::MUNMAP, mem::munmap, "frees the pages' RAM; the addresses aren't reused (touching them gives zero pages)"),
    r!(nr::MPROTECT, ignore, "does nothing: all pages stay read/write/execute"),
    r!(nr::MADVISE, ignore, "does nothing"),
    r!(nr::SOCKET, no_sockets, "EAFNOSUPPORT: no networking (getifaddrs reports no interfaces)"),
    r!(nr::IO_URING_SETUP, unavailable, "ENOSYS: no io_uring (libuv falls back to epoll and its thread pool)"),
    r!(nr::PRCTL, ignore, "does nothing: thread names (PR_SET_NAME), mapping names (PR_SET_VMA), ... aren't kept"),
    // Process and threads.
    r!(nr::EXIT, thread::exit_thread, "ends the calling thread; the last one ends the program"),
    r!(nr::EXIT_GROUP, process::exit, "ends the program; the kernel exits once all programs have (with the last one's status)"),
    r!(nr::GETPID, process::getpid, "the program's pid (1 for the first)"),
    r!(nr::GETTID, thread::gettid, "the calling thread's id (main thread: 1)"),
    r!(nr::GETRUSAGE, process::getrusage, "CPU time = time since boot, max RSS = RAM used, rest 0"),
    r!(nr::UMASK, process::umask, "kept and returned (022 at start); file modes ignore it"),
    r!(nr::GETPPID, process::getppid, "0: no parent"),
    r!(nr::GETUID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETEUID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETRESUID, process::getresuid_root, "all three 0 (root)"),
    r!(nr::GETGROUPS, process::getgroups_none, "no supplementary groups"),
    r!(nr::GETPGID, process::getpgid_own, "no process groups: every process leads its own"),
    r!(nr::GETSID, process::getpgid_own, "no sessions: every process leads its own"),
    r!(nr::SETPGID, process::setpgid_ignore, "accepted, nothing changes (no process groups)"),
    r!(nr::SETSID, process::setpgid_ignore, "accepted, nothing changes (no sessions)"),
    r!(nr::GETRESGID, process::getresuid_root, "all three 0 (root)"),
    r!(nr::GETGID, process::getuid_root, "returns 0 (root)"),
    r!(nr::GETEGID, process::getuid_root, "returns 0 (root)"),
    r!(nr::UNAME, process::uname, "Linux purebin 6.1.0-purebin #1 aarch64"),
    r!(nr::PRLIMIT64, process::prlimit64, "unlimited except RLIMIT_NOFILE (fd table size) and RLIMIT_STACK; setting does nothing"),
    r!(nr::CAPGET, process::capget_none, "no capabilities (all sets empty), like an ordinary user's process"),
    r!(nr::SYSINFO, process::sysinfo, "the kernel's RAM (1 GiB total, actual free), uptime, no swap, load 0"),
    r!(nr::SET_TID_ADDRESS, process::set_tid_address, "returns the thread id; the address is cleared and woken at thread exit"),
    r!(nr::SCHED_GETAFFINITY, process::sched_getaffinity_one_cpu, "one CPU"),
    r!(nr::CLONE, thread::clone, "threads only (CLONE_VM | CLONE_THREAD), no fork; cooperative, one CPU"),
    b!(nr::CLONE, procs.clone(), spawn::Processes, PROCS, "threads, and vfork children (posix_spawn); no fork"),
    b!(nr::EXECVE, procs.execve(), spawn::Processes, PROCS, "decided by the template's exec handler (procs.on_exec)"),
    b!(nr::WAIT4, procs.wait4(), spawn::Processes, PROCS, "exit codes; WNOHANG; no process groups; rusage zeroed"),
    b!(nr::GETPPID, procs.getppid(), spawn::Processes, PROCS, "the parent's pid; 0 at boot"),
    r!(nr::CLONE3, thread::clone3, "like clone (threads only), arguments in struct clone_args; glibc 2.34+ pthread_create"),
    r!(nr::FUTEX, thread::futex, "WAIT, WAIT_BITSET, WAKE, WAKE_BITSET, REQUEUE, CMP_REQUEUE; others UNSUPPORTED"),
    r!(nr::SET_ROBUST_LIST, thread::set_robust_list, "checks the length; the list is never walked (no robust mutexes held at thread exit)"),
    r!(nr::RSEQ, thread::rseq_unavailable, "ENOSYS: no restartable sequences (glibc works without)"),
    r!(nr::NANOSLEEP, thread::nanosleep, "blocks the thread; others run meanwhile"),
    r!(nr::CLOCK_NANOSLEEP, thread::clock_nanosleep, "as nanosleep; TIMER_ABSTIME on monotonic and realtime clocks"),
    r!(nr::SCHED_YIELD, thread::sched_yield, "switches to the next runnable thread"),
    r!(nr::TGKILL, thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    r!(nr::TKILL, thread::tgkill_drop_sigurg, "drops SIGURG (Go's preemption request); other signals UNSUPPORTED"),
    // Waiting for events.
    b!(nr::PIPE2, pipes.pipe2(), pipe::Pipes, PIPES, "O_CLOEXEC, O_NONBLOCK; 64 KiB; a partial blocking write returns a short count"),
    // TCP between programs in the kernel (loopback, IPv4).
    b!(nr::SOCKET, sockets.socket(), net::Sockets, SOCKETS, "AF_INET + SOCK_STREAM; other domains EAFNOSUPPORT"),
    b!(nr::BIND, sockets.bind(), net::Sockets, SOCKETS, "127.x.x.x or 0.0.0.0; port 0 picks one from 32768"),
    b!(nr::LISTEN, sockets.listen(), net::Sockets, SOCKETS, "backlog ignored (no limit)"),
    b!(nr::ACCEPT4, sockets.accept4(), net::Sockets, SOCKETS, "SOCK_NONBLOCK, SOCK_CLOEXEC; blocks or EAGAIN"),
    b!(nr::ACCEPT, sockets.accept(), net::Sockets, SOCKETS, "accept4 without flags"),
    b!(nr::CONNECT, sockets.connect(), net::Sockets, SOCKETS, "to a listening port in the same Net, at once; else ECONNREFUSED"),
    b!(nr::GETSOCKNAME, sockets.getsockname(), net::Sockets, SOCKETS, "the socket's address"),
    b!(nr::GETPEERNAME, sockets.getpeername(), net::Sockets, SOCKETS, "the peer's address"),
    b!(nr::SETSOCKOPT, sockets.setsockopt(), net::Sockets, SOCKETS, "SOL_SOCKET/IPPROTO_TCP stored, no effect"),
    b!(nr::GETSOCKOPT, sockets.getsockopt(), net::Sockets, SOCKETS, "SO_TYPE, SO_ERROR (0), SO_ACCEPTCONN, else what was set"),
    b!(nr::SHUTDOWN, sockets.shutdown(), net::Sockets, SOCKETS, "SHUT_RD/SHUT_WR/SHUT_RDWR"),
    b!(nr::SENDTO, sockets.sendto(), net::Sockets, SOCKETS, "write on a connected socket; MSG_DONTWAIT, MSG_NOSIGNAL"),
    b!(nr::RECVFROM, sockets.recvfrom(), net::Sockets, SOCKETS, "read on a connected socket; MSG_DONTWAIT"),
    b!(nr::EVENTFD2, poll.eventfd2(), poll::Poll, POLL, "EFD_SEMAPHORE UNSUPPORTED"),
    b!(nr::EPOLL_CREATE1, poll.epoll_create1(), poll::Poll, POLL, ""),
    b!(nr::EPOLL_CTL, poll.epoll_ctl(), poll::Poll, POLL, "regular files → EPERM (as Linux); EPOLLET reported once per readiness change anywhere"),
    b!(nr::EPOLL_PWAIT, poll.epoll_pwait(), poll::Poll, POLL, "sleeps until a descriptor is ready or the timeout"),
    b!(nr::PPOLL, poll.ppoll(), poll::Poll, POLL, "sleeps until a descriptor is ready or the timeout"),
    b!(nr::PSELECT6, poll.pselect6(), poll::Poll, POLL, "as ppoll, with fd_set bitmaps; nothing is ever exceptional"),
    // Signals, time, randomness.
    r!(nr::RT_SIGACTION, signal::rt_sigaction_ignore, "accepted; signals are never delivered"),
    r!(nr::RT_SIGPROCMASK, signal::rt_sigprocmask_ignore, "accepted; signals are never delivered"),
    r!(nr::SIGALTSTACK, signal::sigaltstack_ignore, "accepted; signals are never delivered"),
    r!(nr::CLOCK_GETTIME, time::clock_gettime, "wall clock starts at 2026-01-01 at boot"),
    r!(nr::CLOCK_GETTIME, time::clock_gettime_host, "the host's real time (for TLS certificates; grant sparingly)"),
    r!(nr::GETTIMEOFDAY, time::gettimeofday, "wall clock as CLOCK_REALTIME (starts at 2026-01-01 at boot); time zone UTC"),
    r!(nr::GETTIMEOFDAY, time::gettimeofday_host, "the host's real time (as clock_gettime_host); time zone UTC"),
    r!(nr::CLOCK_GETRES, time::clock_getres, "one hardware counter tick, for every clock"),
    r!(nr::GETRANDOM, random::getrandom_deterministic, "same bytes every run"),
    b!(nr::GETRANDOM, entropy.getrandom(), random::Entropy, ENTROPY, "real randomness from the host (virtio-rng)"),
];

/// The ready-made handlers for syscall `nr` (several when a subsystem
/// offers its own, e.g. `sys::console::write` and `fds.write()`).
pub fn find(nr: usize) -> impl Iterator<Item = &'static Ready> {
    ALL.iter().filter(move |r| r.nr == nr)
}

/// The shortcut note for ready-made handler `path` registered for syscall
/// `nr` (the same handler can mean different things for different syscalls,
/// e.g. `sys::ignore`). `None` for custom handlers.
pub fn note_for(nr: usize, path: &str) -> Option<&'static str> {
    ALL.iter().find(|r| r.nr == nr && r.path == path && !r.note.is_empty()).map(|r| r.note)
}
