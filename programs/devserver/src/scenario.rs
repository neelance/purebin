//! The dev-server scenario, shared by `devserver` (the test: the app in
//! RAM, edited by the harness) and `devserver-host` (the app is a host
//! directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci` installs the app's dependencies, fetching the tarballs its
//!   lockfile pins from a registry mirror the kernel serves in a `Net` of
//!   npm's own (`node.npm_registry()`), into `/app/node_modules`: a run of
//!   the tool `npm` ([`Run`]), whose output readers see only once it
//!   succeeded (a failure leaves the last good tree). It's executed
//!   (again) whenever what it read of `/app` changed (in practice
//!   `package.json` and `package-lock.json`), unless the action cache has
//!   an execution with the same reads, whose tree is then its result.
//! - `node /app/server.js`, a run of the tool `server` whose execution
//!   doesn't end, sees npm's last good `node_modules` (`last_ready(npm)`:
//!   a failed install leaves it serving the last one), read-only. It
//!   starts once npm has its result the first time, and serves HTTP on
//!   port 8080 of the scenario's [`Net`](purebin_net::Net). Its execution
//!   is cancelled and started again whenever a file it read changed: in
//!   `/app`, or in `node_modules` once npm installed a new tree.
//!
//! `node_modules` never reaches the app directory itself: it is mounted
//! over `/app/node_modules` in each program's own namespace.
//!
//! Each execution writes in a layer of its own: npm's cache
//! (`/tmp/npm-cache`) and anything else it wrote outside its output
//! (`tool.keep(written_under(&["/app/node_modules"]))`) are gone at the
//! next, so a run depends only on what it reads of its inputs
//! (the store, npm, `/app`: what the action cache keys it by). Packages
//! come from the mirror's cache instead.

use purebin_posix::fd::Fds;
use purebin_posix::fs::Files;
use purebin_posix::run::{Run, Tool};
use purebin_dashboard::Dashboard;
use purebin_dashboard_files::FileTree;
use purebin_net::Net;
use purebin_host::cache::Cache;

use purebin_machine::{Kernel, Process};

/// npm's run (its output: `node_modules`) and the server's.
#[allow(dead_code)] // devserver-host only sets it up
pub struct Scenario {
    pub npm: &'static Run,
    pub server: &'static Run,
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
pub fn setup(k: &mut Kernel, app: impl Into<purebin_posix::fs::Mounted>, cache: &'static Cache, node: &purebin_node::Node, net: &'static Net, lockfile: Lockfile) -> Scenario {
    let app = app.into();
    let node = *node;
    cache.use_for_runs(); // runs (npm's) answered from the cache when they can be
    // npm's registry: a mirror of registry.npmjs.org in a `Net` of npm's
    // own (the kernel fetches and caches what npm asks for).
    let (registry, command): (_, &'static [&'static str]) = match lockfile {
        Lockfile::Complete => (node.npm_registry(), &["ci"]),
        Lockfile::Unpinned(label) => (node.npm_registry_unpinned(label), &["install", "--no-save"]),
    };
    let mut argv = alloc::vec!["node", "/usr/lib/node_modules/npm/bin/npm-cli.js"];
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
    // npm: a tool with Node's binary from the store; its inputs the store,
    // npm itself and the app; a root of its own (its cache and logs, in
    // its layer: gone at the next execution); its output what it wrote in
    // /app/node_modules.
    let scratch = purebin_posix::fs::Tree::empty().dir("/root").dir("/tmp").symlink("/proc/self/exe", node.exe());
    let npm_tool = Tool::at(k, "npm", node.exe(), &["/nix/store", "/usr/lib/node_modules/npm", "/app"], move |p, fds, files| {
        register(&node, p, fds, files);
        // Its summary ("added 2 packages in 774ms") isn't the kernel's output.
        fds.stdout_to_stderr();
        // Sockets in the registry's `Net`, where only the mirror is.
        purebin_net::Sockets::new(registry, fds).register(p);
    });
    npm_tool.env(ENV).root(scratch).keep(purebin_posix::fs::written_under(&["/app/node_modules"]));
    // Executed only if the cache has no execution with the same inputs
    // (what it read of them); else the recorded node_modules is its result.
    let npm = npm_tool.run(&argv, &[node.store().into(), node.npm().into(), app.into()]);

    // The server: a tool too, on the store, the app and npm's last good
    // node_modules (a failed install changes nothing for it); its sockets
    // in the scenario's network namespace. It starts once npm has its
    // result the first time.
    let scratch = purebin_posix::fs::Tree::empty().dir("/root").dir("/tmp").symlink("/proc/self/exe", node.exe());
    let server_tool = Tool::at(k, "server", node.exe(), &["/nix/store", "/app", "/app/node_modules"], move |p, fds, files| {
        register(&node, p, fds, files);
        purebin_net::Sockets::new(net, fds).register(p);
    });
    server_tool.env(ENV).root(scratch);
    let node_modules = npm.output().at("/app/node_modules");
    let server = server_tool.run(&["node", "/app/server.js"], &[node.store().into(), app.into(), purebin_posix::fs::last_ready(node_modules).into()]);
    k.serve(purebin_posix::evaluate(server));

    // A dashboard: what each program read, why it restarted, what its
    // last run printed; and a program showing the app and the published
    // node_modules, live, linked from it.
    let dashboard = purebin_dashboard::serve(k, net);
    dashboard.run(npm).run(server);
    let files = purebin_dashboard_files::serve(k, net);
    files.show("/app", app).show("/node_modules", node_modules);
    dashboard.link("Files", purebin_dashboard_files::PORT);

    Scenario { npm, server, net, dashboard, files }
}

const ENV: &[&str] = &["HOME=/root", "PATH=/usr/bin"];

/// Registers what every Node program here needs of program `p`, on these
/// files and descriptors. Not sockets: each program decides.
fn register(node: &purebin_node::Node, p: &'static Process, fds: &'static Fds, files: &'static Files) {
    node.register(p, fds, files); // what Node itself needs
    purebin_machine::syscalls!(p, {
        // Who am I.
        GETGROUPS         => purebin_posix::process::getgroups_none,

        // Module resolution, Node's compile cache, process info.
        STATX             => files.statx(),
        MKDIRAT           => files.mkdirat(),
        PWRITEV           => fds.pwritev(),
        RENAMEAT          => files.renameat(),
        GETPPID           => purebin_posix::process::getppid,

        // npm ci: the cache, extracting packages, links, removing the old tree.
        GETDENTS64        => fds.getdents64(),
        PREAD64           => fds.pread64(),
        SYMLINKAT         => files.symlinkat(),
        UNLINKAT          => files.unlinkat(),
        // Shortcut: modes aren't kept (npm marks bin scripts executable).
        FCHMODAT          => files.fchownat_fchmodat_ignore(),
        UMASK             => purebin_posix::process::umask,
        GETRUSAGE         => purebin_posix::process::getrusage,
    });
}
