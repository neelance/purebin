//! The dev-server scenario, shared by `devserver` (the test: the app in
//! RAM, edited by the harness) and `devserver-host` (the app is a host
//! directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci` installs the app's dependencies, fetching the tarballs its
//!   lockfile pins from a registry mirror the kernel serves in a `Net` of
//!   npm's own (`node.npm_registry()`), into `/app/node_modules`: the writer of an [`Output`], so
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
//!
//! Each run starts with a fresh root (as every program's does): npm's cache
//! (`/tmp/npm-cache`) and anything else a run wrote outside its output are
//! gone when it runs again, so a run depends only on what it reads of
//! `/app` (what the action cache keys it by). Packages come from the
//! mirror's cache instead.

use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Output, Publish};
use purebin_dashboard::Dashboard;
use purebin_dashboard_files::FileTree;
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
    pub server_rule: &'static Rerun,
    pub deps: &'static Output,
    /// The server's network namespace.
    pub net: &'static Net,
    /// The dashboard, on port 7000 in `net` (`purebin_dashboard::PORT`).
    pub dashboard: &'static Dashboard,
    /// The file tree program (`app` and the published `node_modules`), on
    /// port 7001 (`purebin_dashboard_files::PORT`).
    pub files: &'static FileTree,
}

/// What npm may install.
#[allow(dead_code)] // each kernel uses one
pub enum Lockfile {
    /// Only what `package-lock.json` pins (`npm ci`): the registry
    /// mirror serves tarballs, no package metadata.
    Complete,
    /// Also packages it doesn't pin (`npm install --no-save`), resolved
    /// from a snapshot of the registry's metadata with this label
    /// (`node.npm_registry_unpinned`): frozen when first fetched; a new
    /// label, a new snapshot. The lockfile isn't rewritten (`/app` is
    /// read-only for npm).
    Unpinned(&'static str),
}

/// Sets up npm and the server on the app directory `app`, in network `net`.
pub fn setup(k: &mut Kernel, app: &'static dyn FileSystem, cache: &'static Cache, node: &purebin_node::Node, net: &'static Net, lockfile: Lockfile) -> Scenario {
    // npm's registry: a mirror of registry.npmjs.org in a `Net` of npm's
    // own (the kernel fetches and caches what npm asks for).
    let (registry, command): (_, &'static [&'static str]) = match lockfile {
        Lockfile::Complete => (node.npm_registry(), &["ci"]),
        Lockfile::Unpinned(label) => (node.npm_registry_unpinned(label), &["install", "--no-save"]),
    };
    let mut argv = alloc::vec!["node", "--single-threaded", "/usr/lib/node_modules/npm/bin/npm-cli.js"];
    argv.extend_from_slice(command);
    argv.extend_from_slice(&[
        "--registry",
        purebin_node::NPM_REGISTRY,
        "--prefix",
        "/app",
        "--cache",
        "/tmp/npm-cache",
        "--logs-dir",
        "/tmp/npm-logs",
        "--no-audit",
        "--no-fund",
        "--no-update-notifier",
        "--loglevel=error", // its errors and summary, on the dashboard
    ]);
    let npm = node.program(k, alloc::boxed::Box::leak(argv.into_boxed_slice()));
    npm.named("npm").env(ENV);
    let npm_env = NodeEnv::new(node);
    npm_env.register(node, npm);
    // Its summary ("added 2 packages in 774ms") isn't the kernel's output.
    npm_env.fds.stdout_to_stderr();
    // npm: sockets in the registry's `Net`, where only the mirror is.
    purebin_net::Sockets::new(registry, npm_env.fds).register(npm);
    let deps = Output::new(Publish::Exit);
    let npm_files = npm_env.files;
    npm_files.mount("/usr/lib/node_modules/npm", node.npm());
    npm_files.mount("/app", app);
    npm_files.output("/app/node_modules", deps);
    // npm runs only if the cache has no run with the same inputs (what it
    // read of /app); else the recorded node_modules is published.
    let npm_rule = cache.action("npm", npm, npm_files, deps);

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
    let server_rule = sys::rerun::when_changed(server, server_files);

    // A dashboard: what each program read, why it restarted, what its
    // last run printed; and a program showing the app and the published
    // node_modules, live, linked from it.
    let dashboard = purebin_dashboard::serve(k, net);
    dashboard.rerun(npm_rule).rerun(server_rule);
    let files = purebin_dashboard_files::serve(k, net);
    files.show("/app", app).show("/node_modules", deps.reader());
    dashboard.link("Files", purebin_dashboard_files::PORT);

    Scenario { npm, server, npm_rule, server_rule, deps, net, dashboard, files }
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
    fn register(&self, node: &purebin_node::Node, p: &'static Program) {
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
