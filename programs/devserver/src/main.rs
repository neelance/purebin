//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `scenario.rs`); the app is a
//! timeline of versions, each an edit of the last, stepped through as a
//! client's run fetches from the server serving each one (its input:
//! what's served). Which edits restart
//! what is the test. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

mod scenario;

use purebin_posix::fs::Tree;
use purebin_timeline::Timeline;
use alloc::string::String;

use purebin_graph::ExitCode;
use purebin_graph::Node;
use purebin_machine::{Kernel, print, println};
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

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

    // The observer: a client in the server's network (`fetch`, a tool),
    // GET / ; for the last version, the file tree program's view of a
    // directory. Its response (its stdout) is its output; its input is
    // what the port serves (`net.serving`), so it executes again only
    // when that changes, and is answered from the cache when it's what
    // was served before.
    let fetch = Tool::new(k, "fetch", purebin_machine::include_aligned!("../bin/fetch"), &["/serving"], move |p, fds, _files| {
        purebin_net::Sockets::new(s.net, fds).register(p);
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            READ            => fds.read(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    fetch.stdout_to("/out/response");
    let serving = s.net.serving(8080, s.server);
    let get = fetch.run(&["fetch"], &[serving.into()]);
    let tree = fetch.run(&["fetch", "7001", "/api/files?path=/node_modules/is-odd"], &[s.net.serving(purebin_dashboard_files::PORT, s.files).into()]);
    // Each version observed once the client has its answer, the server
    // serves, and npm has its result for it: a standing or cached answer
    // doesn't wait for either (the server's answer may not change while
    // npm runs), the test does: what restarts is what it shows.
    let observed: &'static Observed = alloc::boxed::Box::leak(alloc::boxed::Box::new(Observed { run: get, serving, npm: s.npm }));
    let last = app.len() - 1;
    let versions = purebin_timeline::steps(observed, last, move |step, _| {
        print!("{}", response(get));
        let npm = s.npm.last_execution();
        let npm_last = match npm.state {
            purebin_posix::run::execution::State::Exited(code) => code,
            _ => 999, // not a run that ended
        };
        println!(
            "   [npm ran {}x, {} cache hits, {} published, last exit {npm_last}{}; server ran {}x; fetch ran {}x]",
            s.npm.executions(),
            s.npm.hits(),
            s.npm.publishes(),
            if npm.cached { " from the cache" } else { "" },
            s.server.executions(),
            get.executions(),
        );
        if let Some(next) = app.next(step) {
            println!("-- {next}");
        }
    });
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(versions), purebin_posix::evaluate(tree)], move |i, _| {
        if i == 1 {
            print!("{}", response(tree));
            println!("-- done");
        }
    }));
}

/// What `run` (a `fetch`) printed: its output's `/out/response`.
fn response(run: &'static Run) -> String {
    let out = run.outcome().map(|(_, t)| t).unwrap_or_else(Tree::empty);
    String::from_utf8_lossy(&out.read("/out/response").unwrap_or(purebin_machine::Bytes::EMPTY)).into_owned()
}

/// A client's answer for the version being observed: its run's status
/// once it has its result, the server serves and npm has its result (see
/// `setup`).
struct Observed {
    run: &'static Run,
    serving: &'static purebin_net::Serving,
    npm: &'static Run,
}

impl Node for Observed {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.run);
        each(self.serving);
        each(self.npm);
    }
}

impl ExitCode for Observed {
    fn status(&self) -> Option<u32> {
        if self.serving.ready() && self.npm.status().is_some() { self.run.status() } else { None }
    }
}

/// The last version: the app unchanged, the client asking the file tree
/// program instead.
const FILE_TREE: &str = "the file tree's view of /node_modules/is-odd";
