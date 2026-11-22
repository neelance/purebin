//! Kernel for `esbuild` (v0.28.2, Go), bundling a small TypeScript project
//! from `files/` into `/out/bundle.js` and `/out/meta.json`. See NOTES.md for
//! the shortcuts taken.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(
        include_bytes!("../bin/esbuild"),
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
    k.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    k.syscall(nr::FCNTL, fds.fcntl());
    k.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    // Memory: demand-zero mmap. Shortcut: memory is never freed (Go unmaps
    // after failed address hints; madvise only returns memory to the OS).
    k.syscall(nr::MMAP, sys::mem::mmap);
    k.syscall(nr::MUNMAP, sys::ignore);
    k.syscall(nr::MADVISE, sys::ignore);
    // Signals: Go installs handlers for every signal; none is ever delivered.
    k.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    k.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    k.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Threads (sysmon and spare Ms), futexes, the network poller (Go
    // registers every opened fd with epoll; files and directories get EPERM,
    // as on Linux).
    k.syscall(nr::CLONE, sys::thread::clone);
    k.syscall(nr::GETTID, sys::thread::gettid);
    k.syscall(nr::FUTEX, sys::thread::futex);
    k.syscall(nr::NANOSLEEP, sys::thread::nanosleep);
    k.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    // Not called in a normal run; Go uses them under contention / to preempt.
    k.syscall(nr::SCHED_YIELD, sys::thread::sched_yield);
    k.syscall(nr::TGKILL, sys::thread::tgkill_drop_sigurg);
    k.syscall(nr::GETPID, sys::process::getpid);
    k.syscall(nr::EXIT, sys::thread::exit_thread);
    k.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    k.syscall(nr::EVENTFD2, poll.eventfd2());
    k.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    k.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());

    // Files and directories. esbuild resolves imports by listing directories
    // (os.Open + getdents64) and lstat-ing entries, reads files with
    // os.ReadFile, and writes out/ with os.MkdirAll + os.WriteFile.
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::CLOSE, fds.close());
    k.syscall(nr::FSTAT, fds.fstat());
    k.syscall(nr::NEWFSTATAT, files.newfstatat());
    k.syscall(nr::GETCWD, sys::fs::getcwd); // "/": relative paths start there
    k.syscall(nr::GETDENTS64, fds.getdents64());
    k.syscall(nr::MKDIRAT, files.mkdirat());

    // esbuild checks whether stdin/stderr are terminals (colors, stdin input).
    k.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
