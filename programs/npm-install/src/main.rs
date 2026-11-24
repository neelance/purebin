//! Kernel for `npm install --offline`: npm installs a small project's
//! dependencies (is-odd, is-number, semver) from a cache the kernel makes
//! from its lockfile (packages downloaded and checked by the kernel), and
//! the resulting `node_modules` tree is compared with Linux's. See
//! NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

#[path = "../../node/src/dist.rs"]
mod dist;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // Node and npm from nodejs.org (the first time; then from the cache).
    let downloads = sys::download::Downloads::new(k, sys::cache::open(purebin::host_cache!()), sys::net::Net::new(), purebin::host_entropy!());
    let node = dist::Node::download(downloads);

    // Files: a writable root with glibc's loader and Node's libraries
    // (embedded page-aligned, so still mapped in place), a home directory,
    // and npm's ~2,000 files from Node's archive.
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
    files.mount("/usr/lib/node_modules/npm", node.npm());
    // The project, and npm's cache (read-only; npm's logs go to /tmp).
    root.file("/proj/package.json", include_bytes!("../files/package.json"));
    root.file("/proj/package-lock.json", include_bytes!("../files/package-lock.json"));
    // The packages the lockfile pins, as npm's cache (from
    // registry.npmjs.org the first time; the fetcher is made before npm,
    // whose exit code is the kernel's).
    let packages = node.npm_packages(root, "proj/package-lock.json");
    let p = node.program(
        k,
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
    p.start_after(packages);

    files.mount("/cache", packages.files());
    // What npm installed, compared with programs/npm-install/expected_files/.
    files.export_tree("/proj/node_modules");
    files.export("/proj/package-lock.json");
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // The dynamic loader: open, read and map each library.
    purebin::syscalls!(p, {
        BRK               => sys::mem::brk,
        MMAP              => fds.mmap(), // anonymous memory and file mappings
        OPENAT            => files.openat(),
        READ              => fds.read(),
        FSTAT             => fds.fstat(),
        CLOSE             => fds.close(),
        FACCESSAT         => files.faccessat(),
        // Shortcut: all pages stay accessible (shared ones are copied on write).
        MPROTECT          => sys::ignore,
        MUNMAP            => sys::mem::munmap,
        // Shortcut: guard pages (MADV_GUARD_INSTALL) and other hints change nothing here.
        MADVISE           => sys::ignore,

        // glibc's startup and threads (V8's platform workers, libuv's pool).
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SET_ROBUST_LIST   => sys::thread::set_robust_list,
        RSEQ              => sys::thread::rseq_unavailable,
        PRLIMIT64         => sys::process::prlimit64,
        GETRANDOM         => sys::random::getrandom_deterministic,
        CLONE3            => sys::thread::clone3,
        FUTEX             => sys::thread::futex,
        EXIT              => sys::thread::exit_thread,
        GETTID            => sys::thread::gettid,
        GETPID            => sys::process::getpid,
        // Shortcut: thread names (pthread_setname_np) aren't kept.
        PRCTL             => sys::ignore,
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,

        // Clocks (libuv's hrtime, Date).
        CLOCK_GETTIME     => sys::time::clock_gettime,
        CLOCK_GETRES      => sys::time::clock_getres,
        GETTIMEOFDAY      => sys::time::gettimeofday,

        // Who am I: environment variables are trusted only without privileges
        // (no capabilities, real = effective ids); Node's path and directory.
        CAPGET            => sys::process::capget_none,
        GETUID            => sys::process::getuid_root,
        GETEUID           => sys::process::getuid_root,
        GETGID            => sys::process::getuid_root,
        GETEGID           => sys::process::getuid_root,
        READLINKAT        => files.readlinkat(),
        GETCWD            => sys::fs::getcwd,
        UNAME             => sys::process::uname,
        SYSINFO           => sys::process::sysinfo,

        // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
        // without io_uring it uses epoll and its thread pool.
        EPOLL_CREATE1     => poll.epoll_create1(),
        EPOLL_CTL         => poll.epoll_ctl(),
        EPOLL_PWAIT       => poll.epoll_pwait(),
        EVENTFD2          => poll.eventfd2(),
        PIPE2             => pipes.pipe2(),
        IO_URING_SETUP    => sys::unavailable,

        // Output: stdio checks (not a terminal, so stdout is written synchronously).
        FCNTL             => fds.fcntl(),
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITE             => fds.write(),

        // npm itself: module resolution (statx on many candidate paths), Node's
        // compile cache in /tmp (written with pwritev, then renamed into place),
        // process.ppid, and os.networkInterfaces() (no networking here).
        STATX             => files.statx(),
        MKDIRAT           => files.mkdirat(),
        PWRITEV           => fds.pwritev(),
        RENAMEAT          => files.renameat(),
        // A failed install removes what it extracted (e.g. a package the
        // kernel couldn't fetch: npm reports it isn't cached).
        UNLINKAT          => files.unlinkat(),
        GETPPID           => sys::process::getppid,
        SOCKET            => sys::no_sockets,

        // npm install: reading the cache (pread64, listing directories),
        // extracting the packages into /proj/node_modules, linking
        // .bin/semver and marking it executable, timing and resource reports.
        GETDENTS64        => fds.getdents64(),
        PREAD64           => fds.pread64(),
        NEWFSTATAT        => files.newfstatat(),
        SYMLINKAT         => files.symlinkat(),
        // Shortcut: modes aren't kept (npm marks bin scripts executable).
        FCHMODAT          => files.fchownat_fchmodat_ignore(),
        UMASK             => sys::process::umask,
        GETRUSAGE         => sys::process::getrusage,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,

        EXIT_GROUP        => sys::process::exit,
    });
}
