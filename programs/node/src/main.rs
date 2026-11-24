//! Kernel for `node`: the official Node.js build (dynamically linked, glibc)
//! running `node --single-threaded -e ...` (with V8's JIT). Node is
//! downloaded from nodejs.org the first time (`dist.rs`). See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

mod dist;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let downloads = sys::download::Downloads::new(k, sys::cache::open(purebin::host_cache!()), sys::net::Net::new(), purebin::host_entropy!());
    let node = dist::Node::download(downloads);
    let p = node.program(
        k,
        // --single-threaded: V8 compiles and collects garbage on the main
        // thread. Its background threads would only run when the main
        // thread makes a syscall (no preemption), so optimized code would
        // arrive too late to matter (see NOTES.md).
        &["node", "--single-threaded", "-e", "console.log(\"Hello from Node\", process.version, 6 * 7)"],
    );

    // Files: glibc's dynamic loader and the libraries Node needs, where
    // Fedora keeps them; read-only, mapped in place.
    let root = sys::fs::ReadOnly::new();
    root.file("/lib/ld-linux-aarch64.so.1", purebin::include_aligned!("../bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", purebin::include_aligned!("../bin/lib/libc.so.6"));
    root.file("/lib64/libm.so.6", purebin::include_aligned!("../bin/lib/libm.so.6"));
    root.file("/lib64/libdl.so.2", purebin::include_aligned!("../bin/lib/libdl.so.2"));
    root.file("/lib64/libpthread.so.0", purebin::include_aligned!("../bin/lib/libpthread.so.0"));
    root.file("/lib64/libstdc++.so.6", purebin::include_aligned!("../bin/lib/libstdc++.so.6"));
    root.file("/lib64/libgcc_s.so.1", purebin::include_aligned!("../bin/lib/libgcc_s.so.1"));
    root.file("/lib64/libatomic.so.1", purebin::include_aligned!("../bin/lib/libatomic.so.1"));
    // Node asks for its own path (process.execPath) through /proc/self/exe.
    root.symlink("/proc/self/exe", "/usr/bin/node");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // The dynamic loader: open, read and map each library.
    purebin::syscalls!(p, {
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(), // anonymous memory and file mappings
        OPENAT          => files.openat(),
        READ            => fds.read(),
        FSTAT           => fds.fstat(),
        CLOSE           => fds.close(),
        FACCESSAT       => files.faccessat(),
        // Shortcut: all pages stay accessible (shared ones are copied on write).
        MPROTECT        => sys::ignore,
        MUNMAP          => sys::mem::munmap,
        // Shortcut: guard pages (MADV_GUARD_INSTALL) and other hints change nothing here.
        MADVISE         => sys::ignore,

        // glibc's startup and threads (V8's platform workers, libuv's pool).
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        GETRANDOM       => sys::random::getrandom_deterministic,
        CLONE3          => sys::thread::clone3,
        FUTEX           => sys::thread::futex,
        EXIT            => sys::thread::exit_thread,
        GETTID          => sys::thread::gettid,
        GETPID          => sys::process::getpid,
        // Shortcut: thread names (pthread_setname_np) aren't kept.
        PRCTL           => sys::ignore,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,

        // Clocks (libuv's hrtime, Date).
        CLOCK_GETTIME   => sys::time::clock_gettime,
        CLOCK_GETRES    => sys::time::clock_getres,
        GETTIMEOFDAY    => sys::time::gettimeofday,

        // Who am I: environment variables are trusted only without privileges
        // (no capabilities, real = effective ids); Node's path and directory.
        CAPGET          => sys::process::capget_none,
        GETUID          => sys::process::getuid_root,
        GETEUID         => sys::process::getuid_root,
        GETGID          => sys::process::getuid_root,
        GETEGID         => sys::process::getuid_root,
        READLINKAT      => files.readlinkat(),
        GETCWD          => sys::fs::getcwd,
        UNAME           => sys::process::uname,
        SYSINFO         => sys::process::sysinfo,

        // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
        // without io_uring it uses epoll and its thread pool.
        EPOLL_CREATE1   => poll.epoll_create1(),
        EPOLL_CTL       => poll.epoll_ctl(),
        EPOLL_PWAIT     => poll.epoll_pwait(),
        EVENTFD2        => poll.eventfd2(),
        PIPE2           => pipes.pipe2(),
        IO_URING_SETUP  => sys::unavailable,

        // Output: stdio checks (not a terminal, so stdout is written synchronously).
        FCNTL           => fds.fcntl(),
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
}
