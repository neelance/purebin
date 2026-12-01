//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `scenario.rs`); the app is a
//! timeline of versions, each an edit of the last, stepped through as a
//! client fetches from the server serving each one. Which edits restart
//! what is the test. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

mod scenario;

use purebin_posix::fs::Tree;
use purebin_timeline::Timeline;
use purebin::{Kernel, Program, println};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // The app's versions, one after another: each a tree made from the
    // last one by one edit (labelled: what changed, and what should
    // happen). They're values, declared here; the timeline holds one at a
    // time.
    let v0 = Tree::empty()
        .file("/package.json", include_bytes!("../app/package.json"))
        .file("/package-lock.json", include_bytes!("../app/package-lock.json"))
        .file("/server.js", include_bytes!("../app/server.js"))
        .file("/lib/greet.js", include_bytes!("../app/lib/greet.js"))
        .file("/README.md", include_bytes!("../app/README.md"));
    let v1 = v0.file("/lib/greet.js", include_bytes!("../edits/greet.js"));
    let v2 = v1.file("/README.md", include_bytes!("../edits/README.md"));
    let v3 = v2.file("/package-lock.json", include_bytes!("../edits/package-lock-reformatted.json"));
    let v4 = v3.file("/package.json", include_bytes!("../edits/package.json")).file("/package-lock.json", include_bytes!("../edits/package-lock.json"));
    let v5 = v4.file("/server.js", include_bytes!("../edits/server.js"));
    let v6 = v5
        .file("/package.json", include_bytes!("../app/package.json"))
        .file("/package-lock.json", include_bytes!("../app/package-lock.json"))
        .file("/server.js", include_bytes!("../app/server.js"));
    let v7 = v6.file("/package.json", include_bytes!("../edits/package-unpinned.json"));
    let v8 = v7.file("/package.json", include_bytes!("../app/package.json"));
    let v9 = v8.file("/package.json", include_bytes!("../edits/package-unpinned.json"));
    let app = Timeline::new(&[
        ("the app", v0),
        ("edit lib/greet.js (the server read it)", v1),
        ("edit README.md (nobody read it)", v2),
        ("reformat package-lock.json (npm read it; it installs the same files)", v3),
        ("add semver to package.json and package-lock.json (npm read them)", v4),
        ("edit server.js to use semver", v5),
        ("put back the first package.json, package-lock.json and server.js (npm's first run read them)", v6),
        ("add semver to package.json only (the lockfile doesn't pin it: npm fails)", v7),
        ("put back package.json (a cache hit)", v8),
        ("the same package.json without semver pinned again (the failure from the cache)", v9.clone()),
        (FILE_TREE, v9),
    ]);
    // Node and npm from nodejs.org (the first time; then from the cache).
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let net = purebin_net::Net::new();
    let node = purebin_node::Node::v26(purebin_fetch::download::Downloads::new(k, cache, net));
    let s = scenario::setup(k, app, cache, &node, net, scenario::Lockfile::Complete);

    // The observer: a client in the server's network, GET / once the
    // server serves the version the timeline holds (its execution on it,
    // listening); for the last version, the file tree program's view of a
    // directory.
    let (files, fetch) = fetch_program(k, s.net, &["fetch"]);
    // What it observes: inputs it waits for (it starts once they're ready).
    files.mount("/serving/8080", s.net.serving(8080, s.server));
    files.mount("/serving/files", s.net.serving(purebin_dashboard_files::PORT, s.files));
    let last = 10;
    k.exit_code(purebin_timeline::steps(fetch, app.len(), move |step, _| {
        if step == last {
            println!("-- done");
            return;
        }
        let npm = s.npm.last_execution();
        let npm_last = match npm.state {
            purebin_posix::run::execution::State::Exited(code) => code,
            _ => 999, // not a run that ended
        };
        println!(
            "   [npm ran {}x, {} cache hits, {} published, last exit {npm_last}{}; server ran {}x]",
            s.npm.executions(),
            s.npm.hits(),
            s.npm.publishes(),
            if npm.cached { " from the cache" } else { "" },
            s.server.executions()
        );
        if let Some(next) = app.next(step) {
            println!("-- {next}");
            if next == FILE_TREE {
                fetch.set_argv(&["fetch", "7001", "/api/files?path=/node_modules/is-odd"]);
            }
            fetch.rerun(); // it runs again once the server serves the next version
        }
    }));
}

/// The last version: the app unchanged, the client asking the file tree
/// program instead.
const FILE_TREE: &str = "the file tree's view of /node_modules/is-odd";

/// An HTTP client program (`bin/fetch`) in network `net`, and its files.
fn fetch_program(k: &mut Kernel, net: &'static purebin_net::Net, argv: &'static [&'static str]) -> (&'static sys::fs::Files, &'static Program) {
    let p = k.program(purebin::include_aligned!("../bin/fetch"), argv);
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, Tree::empty());
    purebin_net::Sockets::new(net, fds).register(p);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        READ            => fds.read(),
        EXIT_GROUP      => sys::process::exit,
    });
    (files, p)
}

