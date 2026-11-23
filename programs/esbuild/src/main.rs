//! Kernel for `esbuild` (v0.28.2, Go), bundling a small TypeScript project
//! from `files/` into `/out/bundle.js` and `/out/meta.json`. See NOTES.md for
//! the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(
        purebin::include_aligned!("../bin/esbuild"),
        &[
            "esbuild",
            "src/main.ts",
            "--bundle",
            "--format=esm",
            "--outfile=out/bundle.js",
            "--metafile=out/meta.json",
            "--log-level=warning",
        ],
    );

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files), the path syscalls over them, and
    // eventfd/epoll.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);

    // The project to bundle, at the same paths under `/`.
    root.file("/src/main.ts", include_bytes!("../files/src/main.ts"));
    root.file("/src/components/index.ts", include_bytes!("../files/src/components/index.ts"));
    root.file("/src/components/shout.ts", include_bytes!("../files/src/components/shout.ts"));
    root.file("/src/data/config.json", include_bytes!("../files/src/data/config.json"));
    root.file("/node_modules/tiny-format/package.json", include_bytes!("../files/node_modules/tiny-format/package.json"));
    root.file("/node_modules/tiny-format/lib/index.js", include_bytes!("../files/node_modules/tiny-format/lib/index.js"));
    files.export("/out/bundle.js");
    files.export("/out/meta.json");

    // Go runtime startup: CPU count (GOMAXPROCS = 1), std fd checks
    // (F_GETFL), rlimit for os.
    purebin::syscalls!(p, {
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        FCNTL             => fds.fcntl(),
        PRLIMIT64         => sys::process::prlimit64,
        // Memory: demand-zero mmap. Shortcut: memory is never freed (Go unmaps
        // after failed address hints; madvise only returns memory to the OS).
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::ignore,
        MADVISE           => sys::ignore,
        // Signals: Go installs handlers for every signal; none is ever delivered.
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => sys::signal::sigaltstack_ignore,

        // Threads (sysmon and spare Ms), futexes, the network poller (Go
        // registers every opened fd with epoll; files and directories get EPERM,
        // as on Linux).
        CLONE             => sys::thread::clone,
        GETTID            => sys::thread::gettid,
        FUTEX             => sys::thread::futex,
        NANOSLEEP         => sys::thread::nanosleep,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        // Not called in a normal run; Go uses them under contention / to preempt.
        SCHED_YIELD       => sys::thread::sched_yield,
        TGKILL            => sys::thread::tgkill_drop_sigurg,
        GETPID            => sys::process::getpid,
        EXIT              => sys::thread::exit_thread,
        EPOLL_CREATE1     => poll.epoll_create1(),
        EVENTFD2          => poll.eventfd2(),
        EPOLL_CTL         => poll.epoll_ctl(),
        EPOLL_PWAIT       => poll.epoll_pwait(),

        // Files and directories. esbuild resolves imports by listing directories
        // (os.Open + getdents64) and lstat-ing entries, reads files with
        // os.ReadFile, and writes out/ with os.MkdirAll + os.WriteFile.
        OPENAT            => files.openat(),
        READ              => fds.read(),
        WRITE             => fds.write(),
        CLOSE             => fds.close(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        GETCWD            => sys::fs::getcwd, // "/": relative paths start there
        GETDENTS64        => fds.getdents64(),
        MKDIRAT           => files.mkdirat(),

        // esbuild checks whether stdin/stderr are terminals (colors, stdin input).
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
}
