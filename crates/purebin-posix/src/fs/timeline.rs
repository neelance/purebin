//! [`Timeline`]: versions of a tree, one after another, as a variable
//! ([`Var`]), moved on by the node observing what depends on it
//! ([`exit_code::steps`](purebin::exit_code::steps)).
//!
//! ```ignore
//! let v0 = Tree::empty().file("/server.js", SERVER_JS);
//! let v1 = v0.file("/lib/greet.js", NEW_GREET_JS);
//! let app = sys::fs::Timeline::new(&[("the app", v0), ("edit lib/greet.js", v1)]);
//! server_files.mount("/app", app);           // the server sees one version, then the next
//! k.exit_code(exit_code::steps(fetch, app.len(), move |step, status| {
//!     /* report */
//!     if let Some(label) = app.next(step) {  // the next version
//!         println!("-- {label}");
//!         fetch.rerun();                     // a program observes it again
//!     }
//! }));
//! ```
//!
//! A test of how programs react to a change (a server restarting, a rule
//! running again, a map's runs) declares the versions up front, as values,
//! instead of editing an input from a callback. The one thing that changes
//! over time is which version the timeline holds, and only the observing
//! node moves it ([`next`](Timeline::next)): once what it observes is
//! known for version *n*. A program observing it is put back to waiting
//! ([`Program::rerun`](purebin::Program::rerun)), and the scheduler
//! starts it again once what it needs is current for the new version (a
//! server serving it); a map or an action notices the change itself.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use super::{Tree, Var};
use purebin::kernel::Node;

/// Versions of a tree, one at a time, as a variable: the node observing
/// what depends on it moves it to the next ([`next`](Timeline::next)).
pub struct Timeline {
    versions: Vec<(&'static str, Tree)>,
    at: Cell<usize>,
}

impl Timeline {
    /// The versions, each with a label (what changed), starting at the
    /// first. Lives for the rest of the run.
    pub fn new(versions: &[(&'static str, Tree)]) -> &'static Timeline {
        assert!(!versions.is_empty(), "timeline: at least one version");
        Box::leak(Box::new(Timeline { versions: versions.to_vec(), at: Cell::new(0) }))
    }

    /// How many versions it has.
    pub fn len(&self) -> usize {
        self.versions.len()
    }

    /// Moves on from version `step` to the next, if there is one: its
    /// label. Programs mounting the timeline see the new version from
    /// their next run on, rules notice what changed.
    pub fn next(&self, step: usize) -> Option<&'static str> {
        let (label, _) = self.versions.get(step + 1)?;
        self.at.set(step + 1);
        Some(label)
    }
}

/// Always there: it holds a version.
impl Node for Timeline {
    fn current(&self) -> bool {
        true
    }
}

impl Var for Timeline {
    fn tree(&self) -> Tree {
        self.versions[self.at.get()].1.clone()
    }
}
