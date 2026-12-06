//! The dev-server scenario, shared by `devserver`'s kernel (the test:
//! the app in RAM, edited by the harness) and `devserver-host` (the app
//! is a host directory, edited by you).
//!
//! Two programs, each with its own files and syscall table:
//! - `npm ci` installs the app's dependencies, fetching the tarballs its
//!   lockfile pins from a registry mirror the kernel serves in a `Net` of
//!   npm's own (with a snapshot of its metadata, `npm install
//!   --no-save`), into `/app/node_modules`: a run of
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
//! (`/tmp/npm-cache`, and anything else under `/tmp`: not in its output)
//! is gone at the next, so a run depends only on what it reads of its inputs
//! (the store, npm, `/app`: what the action cache keys it by). Packages
//! come from the mirror's cache instead.

#![no_std]

use purebin_cache::Cache;
use purebin_dashboard::Dashboard;
use purebin_dashboard_files::FileTree;
use purebin_machine::Kernel;
use purebin_net::{Net, Sockets};
use purebin_node::Node;
use purebin_posix::fs;
use purebin_posix::fs::Mounted;
use purebin_run::Run;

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

/// Sets up npm (its registry's metadata snapshot `snapshot`, if any:
/// [`purebin_node::Node::npm_tool`]) and the server on the app directory
/// `app`, in network `net`.
pub fn setup(
    k: &mut Kernel,
    app: impl Into<Mounted>,
    cache: &'static Cache,
    node: &Node,
    net: &'static Net,
    snapshot: Option<&'static str>,
) -> Scenario {
    let app = app.into();
    let node = *node;
    cache.use_for_runs(); // runs (npm's) answered from the cache when they can be
    // npm: a tool with Node's binary from the store; its registry a
    // mirror of registry.npmjs.org in a `Net` of npm's own (the kernel
    // fetches and caches what npm asks for); its inputs the store,
    // npm itself and the app; a root of its own (its cache and logs, in
    // its layer: gone at the next execution); its output what it wrote
    // (in /app/node_modules).
    let npm_tool = node.npm_tool(k, snapshot, &["/app"], |_, fds, _| {
        // Its summary ("added 2 packages in 774ms") isn't the kernel's output.
        fds.stdout_to_stderr();
    });
    // Executed only if the cache has no execution with the same inputs
    // (what it read of them); else the recorded node_modules is its result.
    // Its errors and summary, on the dashboard.
    let npm = npm_tool.install(&["--prefix", "/app", "--loglevel=error"], &[app.into()]);

    // The server: a tool too, on the store, the app and npm's last good
    // node_modules (a failed install changes nothing for it); its sockets
    // in the scenario's network namespace. It starts once npm has its
    // result the first time.
    let server_tool = node.node_tool(
        k,
        &["/nix/store", "/app", "/app/node_modules"],
        move |p, fds, _| {
            Sockets::new(net, fds).register(p);
        },
    );
    let node_modules = npm.output().at("/app/node_modules");
    let server = server_tool.run(
        &["/app/server.js"],
        &[
            node.store().into(),
            app.into(),
            fs::last_ready(node_modules).into(),
        ],
    );
    k.serve(purebin_run::evaluate(server));

    // A dashboard: what each program read, why it restarted, what its
    // last run printed; and a program showing the app and the published
    // node_modules, live, linked from it.
    let dashboard = purebin_dashboard::serve(k, net);
    dashboard.run(npm).run(server);
    let files = purebin_dashboard_files::serve(k, net);
    files.show("/app", app).show("/node_modules", node_modules);
    dashboard.link("Files", purebin_dashboard_files::PORT);

    Scenario {
        npm,
        server,
        net,
        dashboard,
        files,
    }
}
