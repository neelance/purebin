//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `scenario.rs`); the app lives
//! in RAM, and an editor in the harness changes it step by step, each
//! time a client has fetched from the server serving the last change.
//! Which edits restart what is the test. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

mod scenario;

use core::cell::Cell;

use purebin_posix::fs::Source;
use purebin::{Kernel, Next, Program, println};
use purebin_posix as sys;
use purebin_posix::rerun::Rule;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let app = Source::new();
    app.file("/package.json", include_bytes!("../app/package.json"));
    app.file("/package-lock.json", include_bytes!("../app/package-lock.json"));
    app.file("/server.js", include_bytes!("../app/server.js"));
    app.file("/lib/greet.js", include_bytes!("../app/lib/greet.js"));
    app.file("/README.md", include_bytes!("../app/README.md"));
    // Node and npm from nodejs.org (the first time; then from the cache).
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let net = purebin_net::Net::new();
    let node = purebin_node::Node::v26(purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!()));
    let s = scenario::setup(k, app, cache, &node, net, scenario::Lockfile::Complete);

    // A client in the server's network: GET / once the server serves the
    // app as it is (its rule up to date, listening), again after every
    // edit; at the end, the file tree program's view of a directory. Its
    // exit code is the output the editor waits for.
    let fetch = fetch_program(k, s.net, &["fetch"]);
    fetch.0.connects_to(s.net.serving(8080, Some(s.server_rule)));
    fetch.0.connects_to(s.net.serving(purebin_dashboard_files::PORT, None));
    let fetch = fetch.1;
    k.exit_code(fetch);

    let editor: &'static Editor = alloc_editor(Editor { app, s, fetch, finishing: Cell::new(false), step: Cell::new(0) });
    k.when_exit_code(move |_| editor.next());
}

/// Each time the client has fetched: reports, edits the app one step,
/// and runs the client again (through the graph: once the server serves
/// the edit).
struct Editor {
    app: &'static Source,
    s: scenario::Scenario,
    fetch: &'static Program,
    /// The edits are done: the file tree's view was fetched last.
    finishing: Cell<bool>,
    step: Cell<usize>,
}

impl Editor {
    fn next(&self) -> Next {
        if self.finishing.get() {
            println!("-- done");
            return Next::Exit;
        }
        let s = &self.s;
        let step = self.step.get();
        self.step.set(step + 1);
        let npm = s.npm_rule.last_run();
        let npm_last = match npm.state {
            purebin_posix::run::State::Exited(code) => code,
            _ => 999, // not a run that ended
        };
        println!(
            "   [npm ran {}x, {} cache hits, {} published, last exit {npm_last}{}; server ran {}x]",
            s.npm_rule.runs(),
            s.npm_rule.hits(),
            s.deps.publishes(),
            if npm.cached { " from the cache" } else { "" },
            s.server_rule.restarts() + 1
        );
        match step {
            0 => {
                println!("-- edit lib/greet.js (the server read it)");
                self.app.file("/lib/greet.js", include_bytes!("../edits/greet.js"));
            }
            1 => {
                println!("-- edit README.md (nobody read it)");
                self.app.file("/README.md", include_bytes!("../edits/README.md"));
            }
            2 => {
                println!("-- reformat package-lock.json (npm read it; it installs the same files)");
                self.app.file("/package-lock.json", include_bytes!("../edits/package-lock-reformatted.json"));
            }
            3 => {
                println!("-- add semver to package.json and package-lock.json (npm read them)");
                self.app.file("/package.json", include_bytes!("../edits/package.json"));
                self.app.file("/package-lock.json", include_bytes!("../edits/package-lock.json"));
            }
            4 => {
                println!("-- edit server.js to use semver");
                self.app.file("/server.js", include_bytes!("../edits/server.js"));
            }
            5 => {
                println!("-- put back the first package.json, package-lock.json and server.js (npm's first run read them)");
                self.app.file("/package.json", include_bytes!("../app/package.json"));
                self.app.file("/package-lock.json", include_bytes!("../app/package-lock.json"));
                self.app.file("/server.js", include_bytes!("../app/server.js"));
            }
            6 => {
                println!("-- add semver to package.json only (the lockfile doesn't pin it: npm fails)");
                self.app.file("/package.json", include_bytes!("../edits/package-unpinned.json"));
            }
            7 => {
                println!("-- put back package.json (a cache hit)");
                self.app.file("/package.json", include_bytes!("../app/package.json"));
            }
            8 => {
                println!("-- the same package.json without semver pinned again (the failure from the cache)");
                self.app.file("/package.json", include_bytes!("../edits/package-unpinned.json"));
            }
            _ => {
                println!("-- the file tree's view of /node_modules/is-odd");
                self.finishing.set(true);
                self.fetch.set_argv(&["fetch", "7001", "/api/files?path=/node_modules/is-odd"]);
            }
        }
        self.fetch.rerun();
        Next::Again
    }
}

/// An HTTP client program (`bin/fetch`) in network `net`, and its sockets.
fn fetch_program(k: &mut Kernel, net: &'static purebin_net::Net, argv: &'static [&'static str]) -> (&'static purebin_net::Sockets, &'static Program) {
    let p = k.program(purebin::include_aligned!("../bin/fetch"), argv);
    let fds = sys::fd::Fds::new(p);
    let sockets = purebin_net::Sockets::new(net, fds);
    sockets.register(p);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        READ            => fds.read(),
        EXIT_GROUP      => sys::process::exit,
    });
    (sockets, p)
}

fn alloc_editor(e: Editor) -> &'static Editor {
    alloc::boxed::Box::leak(alloc::boxed::Box::new(e))
}
