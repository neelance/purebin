//! The dev-server scenario, shared by `devserver` (the test: the app in
//! RAM, edited by the harness) and `devserver-host` (the app is a host
//! directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci --offline` installs the app's dependencies from an npm cache
//!   the kernel makes from the app's lockfile (`sys::npm`) into
//!   `/app/node_modules`: the writer of an [`Output`], so
//!   the tree is published only when npm exits successfully. It's a
//!   cached action: it runs (again) whenever what it read of `/app`
//!   changed (in practice `package.json` and `package-lock.json`), unless
//!   the action cache has a run with the same reads, whose tree is then
//!   published instead.
//! - `node /app/server.js` sees the last published `node_modules`,
//!   read-only. It starts once npm has published the first time, and
//!   serves HTTP on port 8080 of the scenario's [`Net`](sys::net::Net)
//!   (npm's `socket` fails: no network). It restarts whenever a file it read changed: in `/app`, or
//!   in `node_modules` after npm published a new tree.
//!
//! `node_modules` never reaches the app directory itself: it is mounted
//! over `/app/node_modules` in each program's own namespace.

use purebin::sys::fd::Fds;
use purebin::sys::fs::{FileSystem, Files, Output, Publish};
use purebin::sys::dashboard::Dashboard;
use purebin::sys::net::Net;
use purebin::sys::pipe::Pipes;
use purebin::sys::poll::Poll;
use purebin::sys::cache::{Cache, Cached};
use purebin::sys::rerun::Rerun;
use purebin::{Kernel, Program, sys};

/// The two programs, their rerun rules, and npm's output.
#[allow(dead_code)] // devserver-host only sets it up
pub struct Scenario {
    pub npm: &'static Program,
    pub server: &'static Program,
    pub npm_rule: &'static Cached,
    /// npm's cache, made from the app's lockfile.
    pub packages: &'static sys::npm::NpmCache,
    pub server_rule: &'static Rerun,
    pub deps: &'static Output,
    /// The server's network namespace.
    pub net: &'static Net,
    /// The dashboard, on port 7000 in `net`.
    pub dashboard: &'static Dashboard,
}

/// Sets up npm and the server on the app directory `app`, in network `net`.
pub fn setup(k: &mut Kernel, app: &'static dyn FileSystem, cache: &'static Cache, node: &crate::dist::Node, net: &'static Net) -> Scenario {
    // npm's cache: the packages the app's package-lock.json pins (fetched
    // from registry.npmjs.org if the cache doesn't have them; again when
    // the lockfile changes, before npm runs).
    let packages = crate::dist::npm_packages(k, cache, net, app, "package-lock.json");
    let npm = node.program(
        k,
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
    npm.named("npm").env(ENV).start_after(packages);
    let npm_env = NodeEnv::new();
    npm_env.register(npm);
    purebin::syscalls!(npm, {
        SOCKET => sys::no_sockets, // npm: no network
    });
    let deps = Output::new(npm, Publish::Exit);
    let npm_files = npm_env.files;
    npm_files.mount("/usr/lib/node_modules/npm", node.npm());
    npm_files.mount("/cache", packages.files());
    npm_files.mount("/app", app);
    npm_files.mount("/app/node_modules", deps.writer());
    // npm runs only if the cache has no run with the same inputs (what it
    // read of /app); else the recorded node_modules is published.
    let npm_rule = cache.action("npm-ci", npm, &[npm_files.track(app)], deps);

    let server = node.program(k, &["node", "--single-threaded", "/app/server.js"]);
    server.named("server").env(ENV);
    let server_env = NodeEnv::new();
    server_env.register(server);
    // The server: sockets in the scenario's network namespace.
    sys::net::Sockets::new(net, server_env.fds).register(server);
    // It starts once npm has published node_modules the first time.
    server.start_after(deps);
    let server_files = server_env.files;
    server_files.mount("/app", app);
    server_files.mount("/app/node_modules", deps.reader());
    let server_rule = sys::rerun::when_changed(server, &[server_files.track(app), server_files.track(deps.reader())]);

    // A dashboard: what each program read and why it restarted, when npm
    // published, and the app and the published node_modules, live.
    let dashboard = sys::dashboard::serve(net, 7000);
    dashboard.rerun(npm_rule).rerun(server_rule);
    dashboard.output("node_modules", deps);
    dashboard.files("/app", app).files("/node_modules", deps.reader());

    Scenario { npm, server, npm_rule, packages, server_rule, deps, net, dashboard }
}

const ENV: &[&str] = &["HOME=/root", "PATH=/usr/bin"];

/// What a Node program gets of its own (as in `programs/npm-install`): a
/// root in RAM with glibc and Node's libraries, descriptors, epoll, pipes.
struct NodeEnv {
    files: &'static Files,
    fds: &'static Fds,
    poll: &'static Poll,
    pipes: &'static Pipes,
}

impl NodeEnv {
    fn new() -> NodeEnv {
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
        NodeEnv { files: sys::fs::Files::new(fds, root), fds, poll: sys::poll::Poll::new(fds), pipes: sys::pipe::Pipes::new(fds) }
    }

    /// Registers what every Node program needs of program `p`, on these
    /// files and descriptors. Not sockets: each program decides.
    fn register(&self, p: &Program) {
        let NodeEnv { files, fds, poll, pipes } = *self;
        purebin::syscalls!(p, {
            // The dynamic loader: open, read and map each library.
            BRK               => sys::mem::brk,
            MMAP              => fds.mmap(),
            OPENAT            => files.openat(),
            READ              => fds.read(),
            FSTAT             => fds.fstat(),
            CLOSE             => fds.close(),
            FACCESSAT         => files.faccessat(),
            // Shortcut: all pages stay accessible (shared ones are copied on write).
            MPROTECT          => sys::ignore,
            // Shortcut: memory is never freed within a run (all of it at a restart).
            MUNMAP            => sys::ignore,
            MADVISE           => sys::ignore,

            // glibc's startup and threads.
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
            PRCTL             => sys::ignore,
            RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,

            // Clocks.
            CLOCK_GETTIME     => sys::time::clock_gettime,
            CLOCK_GETRES      => sys::time::clock_getres,
            GETTIMEOFDAY      => sys::time::gettimeofday,

            // Who am I.
            CAPGET            => sys::process::capget_none,
            GETUID            => sys::process::getuid_root,
            GETEUID           => sys::process::getuid_root,
            GETGID            => sys::process::getuid_root,
            GETEGID           => sys::process::getuid_root,
            READLINKAT        => files.readlinkat(),
            GETCWD            => sys::fs::getcwd,
            UNAME             => sys::process::uname,
            SYSINFO           => sys::process::sysinfo,

            // libuv's event loop.
            EPOLL_CREATE1     => poll.epoll_create1(),
            EPOLL_CTL         => poll.epoll_ctl(),
            EPOLL_PWAIT       => poll.epoll_pwait(),
            EVENTFD2          => poll.eventfd2(),
            PIPE2             => pipes.pipe2(),
            IO_URING_SETUP    => sys::unavailable,

            // Output.
            FCNTL             => fds.fcntl(),
            IOCTL             => sys::console::ioctl_not_a_tty,
            WRITE             => fds.write(),

            // Module resolution, Node's compile cache, process info.
            STATX             => files.statx(),
            MKDIRAT           => files.mkdirat(),
            PWRITEV           => fds.pwritev(),
            RENAMEAT          => files.renameat(),
            GETPPID           => sys::process::getppid,

            // npm ci: the cache, extracting packages, links, removing the old tree.
            GETDENTS64        => fds.getdents64(),
            PREAD64           => fds.pread64(),
            NEWFSTATAT        => files.newfstatat(),
            SYMLINKAT         => files.symlinkat(),
            UNLINKAT          => files.unlinkat(),
            // Shortcut: modes aren't kept (npm marks bin scripts executable).
            FCHMODAT          => files.fchownat_fchmodat_ignore(),
            UMASK             => sys::process::umask,
            GETRUSAGE         => sys::process::getrusage,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,

            EXIT_GROUP        => sys::process::exit,
        });
    }
}
