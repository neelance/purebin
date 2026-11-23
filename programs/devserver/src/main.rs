//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `scenario.rs`); the app lives
//! in RAM, and an editor in the harness changes it step by step whenever
//! everything has settled. Which edits restart what is the test. See
//! NOTES.md.

#![no_std]
#![no_main]

mod scenario;
#[path = "../../node/src/dist.rs"]
mod dist;

use core::cell::Cell;

use purebin::sys::fs::{FileSystem, Ram};
use purebin::{Kernel, Program, StartSignal, Subsystem, println, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let app = Ram::new();
    app.file("/package.json", include_bytes!("../app/package.json"));
    app.file("/package-lock.json", include_bytes!("../app/package-lock.json"));
    app.file("/server.js", include_bytes!("../app/server.js"));
    app.file("/lib/greet.js", include_bytes!("../app/lib/greet.js"));
    app.file("/README.md", include_bytes!("../app/README.md"));
    // Node and npm from nodejs.org (the first time; then from the cache).
    let cache = sys::cache::open(purebin::host_cache!());
    let net = sys::net::Net::new();
    let node = dist::Node::download(k, cache, net);
    let s = scenario::setup(k, app, cache, &node, net);

    // Clients in the server's network: GET / once per run (the editor runs
    // it after every change), and the dashboard's view of a directory at
    // the end.
    let fetch = fetch_program(k, s.net, &["fetch"]);
    let dash_fetch = fetch_program(k, s.net, &["fetch", "7000", "/api/files?path=/node_modules/is-odd"]);
    dash_fetch.named("dash-fetch");

    let editor: &'static Editor = alloc_editor(Editor { app, s, fetch, dash_fetch, fetched: Cell::new(false), finishing: Cell::new(false), step: Cell::new(0) });
    purebin::register_subsystem(editor);
}

/// A start signal that never comes: the editor starts the client itself.
struct Never;

impl StartSignal for Never {
    fn add_waiting(&self, _: &'static Program) {}
}

/// Edits the app, one step each time the kernel is idle with npm done and
/// the server up, and fetches from the server before each edit
/// (registered after the rerun rules, so it acts only when they found
/// nothing to restart).
struct Editor {
    app: &'static Ram,
    s: scenario::Scenario,
    fetch: &'static Program,
    dash_fetch: &'static Program,
    /// The edits are done: fetching from the dashboard, then exiting.
    finishing: Cell<bool>,
    /// The client ran since the last edit.
    fetched: Cell<bool>,
    step: Cell<usize>,
}

impl Editor {
    fn replace(&self, path: &'static str, data: &'static [u8]) {
        let _ = self.app.unlink(&path.as_bytes()[1..]);
        self.app.file(path, data);
    }
}

impl Subsystem for Editor {
    fn idle(&self) -> bool {
        let s = &self.s;
        let fetching = !self.fetch.is_waiting() && self.fetch.exit_status().is_none();
        // npm not running (it may not have run at all: a cache hit), nor
        // waiting for packages being fetched.
        let npm_running = !s.npm.is_waiting() && s.npm.exit_status().is_none() || s.packages.catching_up();
        if npm_running || s.server.is_waiting() || s.server.exit_status().is_some() || fetching {
            return false; // not settled
        }
        if self.finishing.get() {
            if self.dash_fetch.is_waiting() {
                self.dash_fetch.start();
                return true;
            }
            if self.dash_fetch.exit_status().is_none() {
                return false;
            }
            println!("-- done");
            purebin::exit(0);
        }
        if !self.fetched.get() {
            self.fetched.set(true);
            if self.fetch.is_waiting() { self.fetch.start() } else { self.fetch.restart() }
            return true;
        }
        self.fetched.set(false);
        let step = self.step.get();
        self.step.set(step + 1);
        println!(
            "   [npm ran {}x, {} cache hits, {} published; server ran {}x]",
            s.npm_rule.runs(),
            s.npm_rule.hits(),
            s.deps.publishes(),
            s.server_rule.restarts() + 1
        );
        match step {
            0 => {
                println!("-- edit lib/greet.js (the server read it)");
                self.replace("/lib/greet.js", include_bytes!("../edits/greet.js"));
            }
            1 => {
                println!("-- edit README.md (nobody read it)");
                self.replace("/README.md", include_bytes!("../edits/README.md"));
            }
            2 => {
                println!("-- reformat package-lock.json (npm read it; it installs the same files)");
                self.replace("/package-lock.json", include_bytes!("../edits/package-lock-reformatted.json"));
            }
            3 => {
                println!("-- add semver to package.json and package-lock.json (npm read them)");
                self.replace("/package.json", include_bytes!("../edits/package.json"));
                self.replace("/package-lock.json", include_bytes!("../edits/package-lock.json"));
            }
            4 => {
                println!("-- edit server.js to use semver");
                self.replace("/server.js", include_bytes!("../edits/server.js"));
            }
            5 => {
                println!("-- put back the first package.json, package-lock.json and server.js (npm's first run read them)");
                self.replace("/package.json", include_bytes!("../app/package.json"));
                self.replace("/package-lock.json", include_bytes!("../app/package-lock.json"));
                self.replace("/server.js", include_bytes!("../app/server.js"));
            }
            _ => {
                println!("-- the dashboard's view of /node_modules/is-odd");
                self.finishing.set(true);
            }
        }
        true
    }
}

/// An HTTP client program (`bin/fetch`) in network `net`, started by the editor.
fn fetch_program(k: &mut Kernel, net: &'static sys::net::Net, argv: &'static [&'static str]) -> &'static Program {
    let p = k.program(purebin::include_aligned!("../bin/fetch"), argv);
    let fds = sys::fd::Fds::new();
    sys::net::Sockets::new(net, fds).register(p);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        READ            => fds.read(),
        EXIT_GROUP      => sys::process::exit,
    });
    p.start_after(&Never);
    p
}

fn alloc_editor(e: Editor) -> &'static Editor {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new(e))
}
