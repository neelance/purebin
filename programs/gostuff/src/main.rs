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
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);

    // Memory: Go reserves ~600 MiB of address space; mmap is demand-zero.
    p.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed. Go unmaps after failed address hints.
    p.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: madvise hints (huge pages, MADV_DONTNEED) change nothing Go relies on.
    p.syscall(nr::MADVISE, sys::ignore);
    // Shortcut: prctl(PR_SET_VMA) only names mappings for /proc.
    p.syscall(nr::PRCTL, sys::ignore);

    // Signals: Go installs handlers for every signal; none is ever delivered.
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::SIGALTSTACK, sys::signal::sigaltstack_ignore);

    // Threads (Go's Ms): sysmon and spare Ms, synchronized with futexes.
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

    // Timers: Go's network poller sleeps in epoll_pwait until the next timer.
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EVENTFD2, poll.eventfd2());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
    p.syscall(nr::READ, fds.read()); // drains the eventfd
    p.syscall(nr::CLOSE, fds.close());

    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
