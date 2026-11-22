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
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    // Memory: demand-zero mmap. Shortcut: memory is never freed (Go unmaps
    // after failed address hints; madvise only returns memory to the OS).
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::MADVISE, sys::ignore);
    // Signals: Go installs handlers for every signal; none is ever delivered.
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Threads (sysmon and spare Ms), futexes, the network poller (Go
    // registers every opened fd with epoll; files and directories get EPERM,
    // as on Linux).
    p.syscall(nr::CLONE, sys::thread::clone);
    p.syscall(nr::GETTID, sys::thread::gettid);
    p.syscall(nr::FUTEX, sys::thread::futex);
    p.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    // Not called in a normal run; Go uses them under contention / to preempt.
    p.syscall(nr::SCHED_YIELD, sys::thread::sched_yield);
    p.syscall(nr::TGKILL, sys::thread::tgkill_drop_sigurg);
    p.syscall(nr::GETPID, sys::process::getpid);
    p.syscall(nr::EXIT, sys::thread::exit_thread);
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EVENTFD2, poll.eventfd2());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());

    // Files and directories. esbuild resolves imports by listing directories
    // (os.Open + getdents64) and lstat-ing entries, reads files with
    // os.ReadFile, and writes out/ with os.MkdirAll + os.WriteFile.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::GETCWD, sys::fs::getcwd); // "/": relative paths start there
    p.syscall(nr::GETDENTS64, fds.getdents64());
    p.syscall(nr::MKDIRAT, files.mkdirat());

    // esbuild checks whether stdin/stderr are terminals (colors, stdin input).
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
