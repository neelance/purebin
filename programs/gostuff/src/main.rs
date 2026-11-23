//! Kernel for `gostuff`, a Go program (goroutines, channels, mutex,
//! WaitGroup, a timer, maps, panic/recover). See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/gostuff"), &["gostuff"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files), the path syscalls over them, and
    // eventfd/epoll.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);

    // Go runtime startup: CPU count (GOMAXPROCS = 1), huge-page size and
    // cgroup limits (both ENOENT), std fd check, rlimit for os.
    purebin::syscalls!(p, {
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        OPENAT            => files.openat(),
        FCNTL             => fds.fcntl(),
        PRLIMIT64         => sys::process::prlimit64,

        // Memory: Go reserves ~600 MiB of address space; mmap is demand-zero.
        MMAP              => sys::mem::mmap,
        // Shortcut: memory is never freed. Go unmaps after failed address hints.
        MUNMAP            => sys::ignore,
        // Shortcut: madvise hints (huge pages, MADV_DONTNEED) change nothing Go relies on.
        MADVISE           => sys::ignore,
        // Shortcut: prctl(PR_SET_VMA) only names mappings for /proc.
        PRCTL             => sys::ignore,

        // Signals: Go installs handlers for every signal; none is ever delivered.
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => sys::signal::sigaltstack_ignore,

        // Threads (Go's Ms): sysmon and spare Ms, synchronized with futexes.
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

        // Timers: Go's network poller sleeps in epoll_pwait until the next timer.
        EPOLL_CREATE1     => poll.epoll_create1(),
        EVENTFD2          => poll.eventfd2(),
        EPOLL_CTL         => poll.epoll_ctl(),
        EPOLL_PWAIT       => poll.epoll_pwait(),
        READ              => fds.read(), // drains the eventfd
        CLOSE             => fds.close(),

        WRITE             => fds.write(),
        EXIT_GROUP        => sys::process::exit,
    });
}
