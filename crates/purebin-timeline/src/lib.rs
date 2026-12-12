//! A test that advances through versions of an input: the versions are
//! data, and the harness's task (`purebin_run::task`) moves from one to
//! the next once what depends on the last one is known.
//!
//! ```ignore
//! let v0 = Tree::empty().file("/server.js", SERVER_JS);
//! let v1 = v0.file("/lib/greet.js", NEW_GREET_JS);
//! let app = purebin_timeline::Timeline::new(&[("the app", v0), ("edit lib/greet.js", v1)]);
//! server_files.mount("/app", app);           // the server sees one version, then the next
//! let get = fetch.run(&[], &[net.serving(8080, server).into()]); // executes again when what's served changes
//! k.exit_code(purebin_run::task(async move {
//!     loop {
//!         let status = purebin_run::wait(get).await;
//!         /* report */
//!         let Some(label) = app.advance() else { return status };  // the next version
//!         println!("-- {label}");
//!     }
//! }));
//! ```
//!
//! A test of how programs react to a change (a server restarting, a run
//! executing again, a map's runs) declares the versions up front, as
//! values, instead of editing an input from a callback. The one thing that
//! changes over time is which version the timeline holds, and only the
//! task moves it ([`advance`](Timeline::advance)), once what it waited for
//! is known for version *n*. What depends on the timeline notices the
//! change itself: a tool's run whose inputs changed decides again, and
//! executes once what it needs is ready for the new version; a map's runs
//! too.
//!
//! Built on the public graph only ([`Node`], [`Var`]), no kernel
//! internals.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin_graph::Node;
use purebin_posix::fs::{Mounted, Tree, Var};

/// Versions of a tree, one at a time, as a variable. The harness's task
/// moves it to the next ([`advance`](Timeline::advance)).
pub struct Timeline {
    versions: Vec<(&'static str, Tree)>,
    at: Cell<usize>,
}

impl Timeline {
    /// The versions, each with a label saying what changed, starting at
    /// the first. Lives for the rest of the run.
    pub fn new(versions: &[(&'static str, Tree)]) -> &'static Timeline {
        assert!(!versions.is_empty(), "timeline: at least one version");
        Box::leak(Box::new(Timeline {
            versions: versions.to_vec(),
            at: Cell::new(0),
        }))
    }

    pub fn len(&self) -> usize {
        self.versions.len()
    }

    /// Never true: [`new`](Timeline::new) takes at least one version.
    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }

    /// The version it holds: 0 for the first.
    pub fn at(&self) -> usize {
        self.at.get()
    }

    /// Moves on to the next version and returns its label, if there is
    /// one. Programs mounting the timeline see the new version from their
    /// next run on; tools' runs notice what changed.
    pub fn advance(&self) -> Option<&'static str> {
        let next = self.at.get() + 1;
        let (label, _) = self.versions.get(next)?;
        self.at.set(next);
        Some(label)
    }
}

/// Always ready: it holds a version.
impl Node for Timeline {
    fn ready(&self) -> bool {
        true
    }
}

impl Var for Timeline {
    fn tree(&self) -> Tree {
        self.versions[self.at.get()].1.clone()
    }
}

impl From<&'static Timeline> for Mounted {
    fn from(var: &'static Timeline) -> Mounted {
        Mounted::Var(var)
    }
}
