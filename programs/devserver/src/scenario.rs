//! The dev-server scenario, shared by `devserver` (the test: the app in
//! RAM, edited by the harness) and `devserver-host` (the app is a host
//! directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci --offline` installs the app's dependencies from an npm cache
//!   the kernel makes from the app's lockfile (`purebin_node::npm`) into
//!   `/app/node_modules`: the writer of an [`Output`], so
//!   the tree is published only when npm exits successfully. It's a
//!   cached action: it runs (again) whenever what it read of `/app`
//!   changed (in practice `package.json` and `package-lock.json`), unless
//!   the action cache has a run with the same reads, whose tree is then
//!   published instead.
//! - `node /app/server.js` sees the last published `node_modules`,
//!   read-only. It starts once npm has published the first time, and
//!   serves HTTP on port 8080 of the scenario's [`Net`](purebin_net::Net)
//!   (npm's `socket` fails: no network). It restarts whenever a file it read changed: in `/app`, or
//!   in `node_modules` after npm published a new tree.
//!
//! `node_modules` never reaches the app directory itself: it is mounted
//! over `/app/node_modules` in each program's own namespace.

use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Output, Publish};
use purebin_dashboard::Dashboard;
use purebin_dashboard::files::FileTree;
use purebin_net::Net;
use purebin_posix::pipe::Pipes;
use purebin_posix::poll::Poll;
use purebin_host::cache::{Cache, Cached};
use purebin_posix::rerun::Rerun;
use purebin::{Kernel, Program};
use purebin_posix as sys;

/// The two programs, their rerun rules, and npm's output.
#[allow(dead_code)] // devserver-host only sets it up
pub struct Scenario {
    pub npm: &'static Program,
    pub server: &'static Program,
    pub npm_rule: &'static Cached,
    /// npm's cache, made from the app's lockfile.
    pub packages: &'static purebin_node::npm::NpmCache,
    pub server_rule: &'static Rerun,
    pub deps: &'static Output,
    /// The server's network namespace.
    pub net: &'static Net,
    /// The dashboard, on port 7000 in `net` (`purebin_dashboard::PORT`).
    pub dashboard: &'static Dashboard,
    /// The file tree program (`app` and the published `node_modules`), on
    /// port 7001 (`purebin_dashboard::files::PORT`).
    pub files: &'static FileTree,
}

/// Sets up npm and the server on the app directory `app`, in network `net`.
pub fn setup(k: &mut Kernel, app: &'static dyn FileSystem, cache: &'static Cache, node: &purebin_node::Node, net: &'static Net) -> Scenario {
    // npm's cache: the packages the app's package-lock.json pins (fetched
    // from registry.npmjs.org if the cache doesn't have them; again when
    // the lockfile changes, before npm runs).
    let packages = node.npm_packages(app, "package-lock.json");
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
    let npm_env = NodeEnv::new(node);
    npm_env.register(node, npm);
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
    let server_env = NodeEnv::new(node);
    server_env.register(node, server);
    // The server: sockets in the scenario's network namespace.
    purebin_net::Sockets::new(net, server_env.fds).register(server);
    // It starts once npm has published node_modules the first time.
    server.start_after(deps);
    let server_files = server_env.files;
    server_files.mount("/app", app);
    server_files.mount("/app/node_modules", deps.reader());
    let server_rule = sys::rerun::when_changed(server, &[server_files.track(app), server_files.track(deps.reader())]);

    // A dashboard: what each program read and why it restarted, when npm
    // published; and a program showing the app and the published
    // node_modules, live, linked from it.
    let dashboard = purebin_dashboard::serve(k, net);
    dashboard.rerun(npm_rule).rerun(server_rule);
    dashboard.output("node_modules", deps);
    let files = purebin_dashboard::files::serve(k, net);
    files.show("/app", app).show("/node_modules", deps.reader());
    dashboard.link("Files", purebin_dashboard::files::PORT);

    Scenario { npm, server, npm_rule, packages, server_rule, deps, net, dashboard, files }
}

const ENV: &[&str] = &["HOME=/root", "PATH=/usr/bin"];

/// What a Node program gets of its own (as in `programs/npm-install`): a
/// root in RAM with the Nix store (Node, glibc, its libraries), descriptors,
/// epoll, pipes.
struct NodeEnv {
    files: &'static Files,
    fds: &'static Fds,
    poll: &'static Poll,
    pipes: &'static Pipes,
}

impl NodeEnv {
    fn new(node: &purebin_node::Node) -> NodeEnv {
        let root = sys::fs::Ram::new();
        root.dir("/root");
        root.dir("/tmp");
        let fds = sys::fd::Fds::new();
        let files = sys::fs::Files::new(fds, root);
        node.mount(root, files); // the store (Node, its loader and libraries), /proc/self/exe
        NodeEnv { files, fds, poll: sys::poll::Poll::new(fds), pipes: sys::pipe::Pipes::new(fds) }
    }

    /// Registers what every Node program needs of program `p`, on these
    /// files and descriptors. Not sockets: each program decides.
    fn register(&self, node: &purebin_node::Node, p: &Program) {
        let NodeEnv { files, fds, poll, pipes } = *self;
        node.register(p, fds, files, poll, pipes); // what Node itself needs
        purebin::syscalls!(p, {
            // Who am I.
            GETGROUPS         => sys::process::getgroups_none,

            // Module resolution, Node's compile cache, process info.
            STATX             => files.statx(),
            MKDIRAT           => files.mkdirat(),
            PWRITEV           => fds.pwritev(),
            RENAMEAT          => files.renameat(),
            GETPPID           => sys::process::getppid,

            // npm ci: the cache, extracting packages, links, removing the old tree.
            GETDENTS64        => fds.getdents64(),
            PREAD64           => fds.pread64(),
            SYMLINKAT         => files.symlinkat(),
            UNLINKAT          => files.unlinkat(),
            // Shortcut: modes aren't kept (npm marks bin scripts executable).
            FCHMODAT          => files.fchownat_fchmodat_ignore(),
            UMASK             => sys::process::umask,
            GETRUSAGE         => sys::process::getrusage,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        });
    }
}
