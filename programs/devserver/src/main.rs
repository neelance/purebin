//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `lib.rs`). The app is a
//! source set to versions, each an edit of the last, stepped through as a
//! client's run fetches from the server serving each one; the run's input
//! is what's served. Which edits restart what is the test. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;

use purebin_fetch::download::Downloads;
use purebin_graph::{ExitCode, Node};
use purebin_machine::{Bytes, Kernel, print, println};
use purebin_net::{Net, Serving, Sockets};
use purebin_posix::fs::{Source, Tree, Var};
use purebin_posix::{fd, fs, process};
use purebin_run::execution::State;
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    // The app's versions, each a tree made from the last one by one edit,
    // labelled with what changed and what should happen.
    let v0 = Tree::empty()
        .file("/package.json", include_bytes!("../app/package.json"))
        .file(
            "/package-lock.json",
            include_bytes!("../app/package-lock.json"),
        )
        .file("/server.js", include_bytes!("../app/server.js"))
        .file("/lib/greet.js", include_bytes!("../app/lib/greet.js"))
        .file("/README.md", include_bytes!("../app/README.md"));
    let v1 = v0.file("/lib/greet.js", include_bytes!("../edits/greet.js"));
    let v2 = v1.file("/README.md", include_bytes!("../edits/README.md"));
    let v3 = v2.file(
        "/package-lock.json",
        include_bytes!("../edits/package-lock-reformatted.json"),
    );
    let v4 = v3
        .file("/package.json", include_bytes!("../edits/package.json"))
        .file(
            "/package-lock.json",
            include_bytes!("../edits/package-lock.json"),
        );
    let v5 = v4.file("/server.js", include_bytes!("../edits/server.js"));
    let v6 = v5
        .file("/package.json", include_bytes!("../app/package.json"))
        .file(
            "/package-lock.json",
            include_bytes!("../app/package-lock.json"),
        )
        .file("/server.js", include_bytes!("../app/server.js"));
    let v7 = v6.file(
        "/package.json",
        include_bytes!("../edits/package-unpinned.json"),
    );
    let v8 = v7.file("/package.json", include_bytes!("../app/package.json"));
    let v9 = v8.file(
        "/package.json",
        include_bytes!("../edits/package-unpinned.json"),
    );
    let app = Source::new();
    app.set(v0);
    let edits = [
        ("edit lib/greet.js (the server read it)", v1),
        ("edit README.md (nobody read it)", v2),
        (
            "reformat package-lock.json (npm read it; it installs the same files)",
            v3,
        ),
        (
            "add semver to package.json and package-lock.json (npm read them)",
            v4,
        ),
        ("edit server.js to use semver", v5),
        (
            "put back the first package.json, package-lock.json and server.js (npm's first run read them)",
            v6,
        ),
        (
            "add semver to package.json only (the lockfile doesn't pin it: npm fails)",
            v7,
        ),
        ("put back package.json (a cache hit)", v8),
        (
            "the same package.json without semver pinned again (the failure from the cache)",
            v9,
        ),
    ];
    // Node and npm from the Nix binary cache the first time, then from the
    // action cache.
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let node = purebin_node::Node::v26(Downloads::new(k, cache, net));
    let s = devserver::setup(k, app, cache, &node, net, None);

    // The observer: `fetch`, a client in the server's network, gets `/`;
    // for the last version, the file tree program's view of a directory.
    // Its response (its stdout) is its output. Its input is what the port
    // serves (`net.serving`), so it executes again only when that changes,
    // and is answered from the cache when it's what was served before.
    let fetch = Tool::new(k, "/bin/fetch", &["/serving"], move |p, fds, _files| {
        Sockets::new(s.net, fds).register(p);
        process::startup(p);
        fd::io(p, fds);
    })
    .files(
        "/bin",
        Tree::empty().file("/fetch", purebin_machine::include_aligned!("../bin/fetch")),
    );
    fetch.stdout_to("/response");
    let serving = s.net.serving(8080, s.server);
    let get = fetch.run(&[], &[serving.into()]);
    let tree = fetch.run(
        &["7401", "/api/files?path=/node_modules/is-odd"],
        &[s.net.serving(purebin_dashboard_files::PORT, s.files).into()],
    );
    // Each version is observed once the client has its answer, the server
    // serves and said so (it prints after it listens, maybe on another
    // core), and npm has its result for it. A standing or cached answer
    // doesn't wait for either (the server's answer may not change while npm
    // runs), but the test does, because what restarts is what it shows.
    let observed: &'static Observed = Box::leak(Box::new(Observed {
        run: get,
        serving,
        server: s.server,
        npm: s.npm,
    }));
    purebin_run::task(async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            purebin_run::wait(observed).await;
            print!("{}", response(get));
            let npm = s.npm.last_execution();
            let npm_last = match npm.state {
                State::Exited(code) => code,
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
            // What npm installed with semver, compared file by file with what
            // npm installs on Linux from the same lockfile
            // (expected_files/app/node_modules, and its listing).
            if step == SEMVER {
                fs::export_tree_from(&Var::tree(s.npm.output()), "/app/node_modules");
            }
            let Some((next, tree)) = edits.next() else {
                break;
            };
            app.set(tree);
            println!("-- {next}");
            step += 1;
        }
        println!("-- {FILE_TREE}");
        let status = purebin_run::wait(tree).await;
        print!("{}", response(tree));
        println!("-- done");
        status
    })
}

/// What `run`, a `fetch`, printed: its output's `/response`.
fn response(run: &'static Run) -> String {
    let out = run.outcome().map(|(_, t)| t).unwrap_or_else(Tree::empty);
    String::from_utf8_lossy(&out.read("/response").unwrap_or(Bytes::EMPTY)).into_owned()
}

/// A client's answer for the version being observed: its run's status,
/// once it has its result, the server serves and npm has its result.
struct Observed {
    run: &'static Run,
    serving: &'static Serving,
    server: &'static Run,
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
        let said = self
            .server
            .last_execution()
            .terminal
            .windows(LISTENING.len())
            .any(|w| w == LISTENING);
        if self.serving.ready() && said && self.npm.status().is_some() {
            self.run.status()
        } else {
            None
        }
    }
}

/// What the server prints once it listens.
const LISTENING: &[u8] = b"server: listening";

/// The step of the version with semver in
/// package.json and package-lock.json.
const SEMVER: usize = 4;

/// The step after the last version: the client asking the file tree
/// program.
const FILE_TREE: &str = "the file tree's view of /node_modules/is-odd";
