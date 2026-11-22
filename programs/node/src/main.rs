//! Kernel for `node`: the official Node.js build (dynamically linked, glibc)
//! running `node --single-threaded -e ...` (with V8's JIT). See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, FdNum, Kernel, SysResult, UserPtr, nr, sys};

purebin::entry!(setup);

/// Where the binary claims to be (`process.execPath`).
const EXE: &[u8] = b"/usr/bin/node";

purebin::handler! {
    /// `readlinkat(dirfd, path, buf, size)`. Shortcut: there are no
    /// symbolic links. `/proc/self/exe` names the binary ([`EXE`]); other
    /// existing paths aren't links (`EINVAL`, as on Linux); others `ENOENT`.
    fn readlinkat(files: &sys::fs::Files, ctx, _dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<u8>, size: usize) -> SysResult {
        let p = path.cstr(ctx, 4096)?;
        if p == b"/proc/self/exe" {
            let n = EXE.len().min(size);
            buf.bytes_mut(ctx, n)?.copy_from_slice(&EXE[..n]);
            return Ok(n as u64);
        }
        files.lookup(p)?;
        Err(Errno::EINVAL)
    }
}

fn setup(k: &mut Kernel) {
    let p = k.program(
        purebin::include_aligned!("../bin/node"),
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
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // The dynamic loader: open, read and map each library.
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, fds.mmap()); // anonymous memory and file mappings
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FACCESSAT, files.faccessat());
    // Shortcut: all pages stay accessible (shared ones are copied on write).
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);
    // Shortcut: guard pages (MADV_GUARD_INSTALL) and other hints change nothing here.
    p.syscall(nr::MADVISE, sys::ignore);

    // glibc's startup and threads (V8's platform workers, libuv's pool).
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SET_ROBUST_LIST, sys::thread::set_robust_list);
    p.syscall(nr::RSEQ, sys::thread::rseq_unavailable);
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    p.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);
    p.syscall(nr::CLONE3, sys::thread::clone3);
    p.syscall(nr::FUTEX, sys::thread::futex);
    p.syscall(nr::EXIT, sys::thread::exit_thread);
    p.syscall(nr::GETTID, sys::thread::gettid);
    p.syscall(nr::GETPID, sys::process::getpid);
    // Shortcut: thread names (pthread_setname_np) aren't kept.
    p.syscall(nr::PRCTL, sys::ignore);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);

    // Clocks (libuv's hrtime, Date).
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    p.syscall(nr::CLOCK_GETRES, sys::time::clock_getres);
    p.syscall(nr::GETTIMEOFDAY, sys::time::gettimeofday);

    // Who am I: environment variables are trusted only without privileges
    // (no capabilities, real = effective ids); Node's path and directory.
    p.syscall(nr::CAPGET, sys::process::capget_none);
    p.syscall(nr::GETUID, sys::process::getuid_root);
    p.syscall(nr::GETEUID, sys::process::getuid_root);
    p.syscall(nr::GETGID, sys::process::getuid_root);
    p.syscall(nr::GETEGID, sys::process::getuid_root);
    p.syscall(nr::READLINKAT, move |ctx, args| readlinkat(files, ctx, args));
    p.syscall(nr::GETCWD, sys::fs::getcwd);
    p.syscall(nr::UNAME, sys::process::uname);
    p.syscall(nr::SYSINFO, sys::process::sysinfo);

    // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
    // without io_uring it uses epoll and its thread pool.
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
    p.syscall(nr::EVENTFD2, poll.eventfd2());
    p.syscall(nr::PIPE2, pipes.pipe2());
    p.syscall(nr::IO_URING_SETUP, sys::unavailable);

    // Output: stdio checks (not a terminal, so stdout is written synchronously).
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
