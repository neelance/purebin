//! The dev-server scenario, shared by `devserver` (the test: the app in
//! RAM, edited by the harness) and `devserver-host` (the app is a host
//! directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci --offline` installs the app's dependencies from an embedded
//!   npm cache into `/app/node_modules`: the writer of an [`Output`], so
//!   the tree is published only when npm exits successfully. It runs
//!   again whenever what it read of `/app` changed (in practice
//!   `package.json` and `package-lock.json`).
//! - `node /app/server.js` sees the last published `node_modules`,
//!   read-only. It starts once npm has published the first time, and
//!   serves HTTP on port 8080 of the scenario's [`Net`](sys::net::Net)
//!   (npm gets no sockets at all). It restarts whenever a file it read changed: in `/app`, or
//!   in `node_modules` after npm published a new tree.
//!
//! `node_modules` never reaches the app directory itself: it is mounted
//! over `/app/node_modules` in each program's own namespace.

use purebin::sys::fd::Fds;
use purebin::sys::fs::{FileSystem, Files, Output, Publish};
use purebin::sys::net::Net;
use purebin::sys::rerun::Rerun;
use purebin::{Kernel, Program, nr, sys};

/// The two programs, their rerun rules, and npm's output.
#[allow(dead_code)] // devserver-host only sets it up
pub struct Scenario {
    pub npm: &'static Program,
    pub server: &'static Program,
    pub npm_rule: &'static Rerun,
    pub server_rule: &'static Rerun,
    pub deps: &'static Output,
    /// The server's network namespace.
    pub net: &'static Net,
}

/// Sets up npm and the server on the app directory `app`.
pub fn setup(k: &mut Kernel, app: &'static dyn FileSystem) -> Scenario {
    let npm = k.program(
        purebin::include_aligned!("../../node/bin/node"),
        &[
            "node",
            "--single-threaded",
            "/usr/lib/node_modules/npm/bin/npm-cli.js",
            "ci",
            "--offline",
            "--prefix",
            "/app",
            "--cache",
            "/cache",
            "--logs-dir",
            "/tmp/npm-logs",
            "--no-audit",
            "--no-fund",
            "--silent",
        ],
    );
    let server = k.program(purebin::include_aligned!("../../node/bin/node"), &["node", "--single-threaded", "/app/server.js"]);
    npm.named("npm");
    server.named("server");

    let deps = Output::new(npm, Publish::Exit);

    let (npm_files, _) = node(npm);
    npm_files.mount("/usr/lib/node_modules/npm", sys::fs::ReadOnly::from_tar(include_bytes!("../../node/bin/npm.tar")));
    npm_files.mount("/cache", sys::fs::ReadOnly::from_tar(include_bytes!("../../npm-install/files/cache.tar")));
    npm_files.mount("/app", app);
    npm_files.mount("/app/node_modules", deps.writer());
    let npm_rule = sys::rerun::when_changed(npm, &[npm_files.track(app)]);

    // The server starts once npm has published node_modules the first time.
    server.start_after(deps);
    let (server_files, server_fds) = node(server);
    let net = Net::new();
    let sockets = sys::net::Sockets::new(net, server_fds);
    server.syscall(nr::SOCKET, sockets.socket());
    server.syscall(nr::BIND, sockets.bind());
    server.syscall(nr::LISTEN, sockets.listen());
    server.syscall(nr::ACCEPT4, sockets.accept4());
    server.syscall(nr::SETSOCKOPT, sockets.setsockopt());
    server.syscall(nr::SHUTDOWN, sockets.shutdown());
    server_files.mount("/app", app);
    server_files.mount("/app/node_modules", deps.reader());
    let server_rule = sys::rerun::when_changed(server, &[server_files.track(app), server_files.track(deps.reader())]);

    Scenario { npm, server, npm_rule, server_rule, deps, net }
}

/// Files and syscalls for a Node program `p` (as in `programs/npm-install`):
/// its own root in RAM with glibc and Node's libraries, its own descriptors.
/// No sockets (`socket` fails with `EAFNOSUPPORT`).
fn node(p: &'static Program) -> (&'static Files, &'static Fds) {
    p.env(&["HOME=/root", "PATH=/usr/bin"]);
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
    root.dir("/tmp");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // The dynamic loader: open, read and map each library.
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, fds.mmap());
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FACCESSAT, files.faccessat());
    // Shortcut: all pages stay accessible (shared ones are copied on write).
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed within a run (all of it at a restart).
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::MADVISE, sys::ignore);

    // glibc's startup and threads.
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
    p.syscall(nr::PRCTL, sys::ignore);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);

    // Clocks.
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    p.syscall(nr::CLOCK_GETRES, sys::time::clock_getres);
    p.syscall(nr::GETTIMEOFDAY, sys::time::gettimeofday);

    // Who am I.
    p.syscall(nr::CAPGET, sys::process::capget_none);
    p.syscall(nr::GETUID, sys::process::getuid_root);
    p.syscall(nr::GETEUID, sys::process::getuid_root);
    p.syscall(nr::GETGID, sys::process::getuid_root);
    p.syscall(nr::GETEGID, sys::process::getuid_root);
    p.syscall(nr::READLINKAT, files.readlinkat());
    p.syscall(nr::GETCWD, sys::fs::getcwd);
    p.syscall(nr::UNAME, sys::process::uname);
    p.syscall(nr::SYSINFO, sys::process::sysinfo);

    // libuv's event loop.
    p.syscall(nr::EPOLL_CREATE1, poll.epoll_create1());
    p.syscall(nr::EPOLL_CTL, poll.epoll_ctl());
    p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
    p.syscall(nr::EVENTFD2, poll.eventfd2());
    p.syscall(nr::PIPE2, pipes.pipe2());
    p.syscall(nr::IO_URING_SETUP, sys::unavailable);

    // Output.
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::WRITE, fds.write());

    // Module resolution, Node's compile cache, process info.
    p.syscall(nr::STATX, files.statx());
    p.syscall(nr::MKDIRAT, files.mkdirat());
    p.syscall(nr::PWRITEV, fds.pwritev());
    p.syscall(nr::RENAMEAT, files.renameat());
    p.syscall(nr::GETPPID, sys::process::getppid);
    p.syscall(nr::SOCKET, sys::no_sockets);

    // npm ci: the cache, extracting packages, links, removing the old tree.
    p.syscall(nr::GETDENTS64, fds.getdents64());
    p.syscall(nr::PREAD64, fds.pread64());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::SYMLINKAT, files.symlinkat());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    // Shortcut: modes aren't kept (npm marks bin scripts executable).
    p.syscall(nr::FCHMODAT, files.fchownat_fchmodat_ignore());
    p.syscall(nr::UMASK, sys::process::umask);
    p.syscall(nr::GETRUSAGE, sys::process::getrusage);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);

    p.syscall(nr::EXIT_GROUP, sys::process::exit);
    (files, fds)
}
