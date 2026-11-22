//! Kernel for the dev-server scenario, as a test: npm installs the app's
//! dependencies and a Node server runs (see `scenario.rs`); the app lives
//! in RAM, and an editor in the harness changes it step by step whenever
//! everything has settled. Which edits restart what is the test. See
//! NOTES.md.

#![no_std]
#![no_main]

mod scenario;

use core::cell::Cell;

use purebin::sys::fs::{FileSystem, Ram};
use purebin::{Kernel, Subsystem, println};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let app = Ram::new();
    app.file("/package.json", include_bytes!("../app/package.json"));
    app.file("/package-lock.json", include_bytes!("../app/package-lock.json"));
    app.file("/server.js", include_bytes!("../app/server.js"));
    app.file("/lib/greet.js", include_bytes!("../app/lib/greet.js"));
    app.file("/README.md", include_bytes!("../app/README.md"));
    let s = scenario::setup(k, app);
    let editor: &'static Editor = alloc_editor(Editor { app, s, step: Cell::new(0) });
    purebin::register_subsystem(editor);
}

/// Edits the app, one step each time the kernel is idle with npm done and
/// the server up (registered after the rerun rules, so it acts only when
/// they found nothing to restart).
struct Editor {
    app: &'static Ram,
    s: scenario::Scenario,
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
        if s.npm.exit_status().is_none() || s.server.exit_status().is_some() {
            return false; // not settled
        }
        let step = self.step.get();
        self.step.set(step + 1);
        println!(
            "   [npm ran {}x, {} published; server ran {}x]",
            s.npm_rule.restarts() + 1,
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
            _ => {
                println!("-- done");
                purebin::exit(0);
            }
        }
        true
    }
}

fn alloc_editor(e: Editor) -> &'static Editor {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new(e))
}
