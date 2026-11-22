//! Kernel for `npm install --offline`: npm installs a small project's
//! dependencies (is-odd, is-number, semver) from an embedded npm cache,
//! and the resulting `node_modules` tree is compared with Linux's. See
//! NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(
        purebin::include_aligned!("../../node/bin/node"),
        &[
            "node",
            "--single-threaded",
            "/usr/lib/node_modules/npm/bin/npm-cli.js",
            "install",
            "--offline",
            "--prefix",
            "/proj",
            "--cache",
            "/cache",
            "--logs-dir",
            "/tmp/npm-logs",
            "--no-audit",
            "--no-fund",
            "--silent",
        ],
    );
    p.env(&["HOME=/root", "PATH=/usr/bin"]);

    // Files: a writable root with glibc's loader and Node's libraries
    // (embedded page-aligned, so still mapped in place), a home directory,
    // and npm's ~2,000 files from one tar archive.
    let root = sys::fs::Ram::new();
    root.file("/lib/ld-linux-aarch64.so.1", purebin::include_aligned!("../../node/bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", purebin::include_aligned!("../../node/bin/lib/libc.so.6"));
    root.file("/lib64/libm.so.6", purebin::include_aligned!("../../node/bin/lib/libm.so.6"));
    root.file("/lib64/libdl.so.2", purebin::include_aligned!("../../node/bin/lib/libdl.so.2"));
    root.file("/lib64/libpthread.so.0", purebin::include_aligned!("../../node/bin/lib/libpthread.so.0"));
    root.file("/lib64/libstdc++.so.6", purebin::include_aligned!("../../node/bin/lib/libstdc++.so.6"));
    root.file("/lib64/libgcc_s.so.1", purebin::include_aligned!("../../node/bin/lib/libgcc_s.so.1"));
    root.file("/lib64/libatomic.so.1", purebin::include_aligned!("../../node/bin/lib/libatomic.so.1"));
    root.symlink("/proc/self/exe", "/usr/bin/node");
    root.dir("/root");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    files.mount("/usr/lib/node_modules/npm", sys::fs::ReadOnly::from_tar(include_bytes!("../../node/bin/npm.tar")));
    // The project, and npm's cache (filled once on Linux, read-only here;
    // npm's logs go to /tmp instead of the cache).
    root.file("/proj/package.json", include_bytes!("../files/package.json"));
    root.file("/proj/package-lock.json", include_bytes!("../files/package-lock.json"));
    files.mount("/cache", sys::fs::ReadOnly::from_tar(include_bytes!("../files/cache.tar")));
    // What npm installed, compared with programs/npm-install/expected_files/.
    files.export_tree("/proj/node_modules");
    files.export("/proj/package-lock.json");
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
    p.syscall(nr::READLINKAT, files.readlinkat());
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

    // npm itself: module resolution (statx on many candidate paths), Node's
    // compile cache in /tmp (written with pwritev, then renamed into place),
    // process.ppid, and os.networkInterfaces() (no networking here).
    p.syscall(nr::STATX, files.statx());
    p.syscall(nr::MKDIRAT, files.mkdirat());
    p.syscall(nr::PWRITEV, fds.pwritev());
    p.syscall(nr::RENAMEAT, files.renameat());
    p.syscall(nr::GETPPID, sys::process::getppid);
    p.syscall(nr::SOCKET, sys::no_sockets);

    // npm install: reading the cache (pread64, listing directories),
    // extracting the packages into /proj/node_modules, linking
    // .bin/semver and marking it executable, timing and resource reports.
    p.syscall(nr::GETDENTS64, fds.getdents64());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::SYMLINKAT, files.symlinkat());
    // Shortcut: modes aren't kept (npm marks bin scripts executable).
    p.syscall(nr::FCHMODAT, files.fchownat_fchmodat_ignore());
    p.syscall(nr::UMASK, sys::process::umask);
    p.syscall(nr::GETRUSAGE, sys::process::getrusage);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);

    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
