//! [`Timeline`]: versions of a tree, one after another, as a variable
//! ([`Var`]); and the node that steps through them, each version once a
//! program has observed it ([`Timeline::observed_by`]).
//!
//! ```ignore
//! let v0 = Tree::empty().file("/server.js", SERVER_JS);
//! let v1 = v0.file("/lib/greet.js", NEW_GREET_JS);
//! let app = sys::fs::Timeline::new(&[("the app", v0), ("edit lib/greet.js", v1)]);
//! server_files.mount("/app", app);           // the server sees one version, then the next
//! k.exit_code(app.observed_by(fetch, move |step, status, next| { /* report */ }));
//! ```
//!
//! A test of how programs react to a change (a server restarting, a rule
//! running again) declares the versions up front, as values, instead of
//! editing an input from a callback. The one thing that changes over time
//! is which version the timeline holds, and only its observer node moves
//! it: once the observer program has run against version *n* (its status
//! known), the node reports, moves the timeline to version *n* + 1, and
//! puts the observer back to waiting ([`Program::rerun`]): the scheduler
//! starts it again once what it needs is current for the new version (a
//! server serving it). After the last version, its status is the
//! observer's: the kernel's exit code.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use super::{Tree, Var};
use purebin::Program;
use purebin::exit_code::ExitCode;
use purebin::kernel::Node;

/// Versions of a tree, one at a time, as a variable: the observer node
/// ([`observed_by`](Timeline::observed_by)) moves it to the next.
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

    /// The label of version `step`.
    pub fn label(&self, step: usize) -> &'static str {
        self.versions[step].0
    }

    /// Holds version `step` from now on: programs mounting it see it from
    /// their next run on, rules notice what changed.
    pub fn go_to(&self, step: usize) {
        assert!(step < self.versions.len(), "timeline: no version {step}");
        self.at.set(step);
    }

    /// The node that steps through the versions as program `observer`
    /// observes them ([`exit_code::steps`](purebin::exit_code::steps)):
    /// after each of its runs, `report(step, status, next)` with the
    /// version's index, the run's status and the next version's label
    /// (`None` after the last); then the next version, and the program
    /// again. Its status, once the last version was observed, is the
    /// program's.
    pub fn observed_by(&'static self, observer: &'static Program, report: impl Fn(usize, u32, Option<&'static str>) + 'static) -> &'static dyn ExitCode {
        purebin::exit_code::steps(observer, self.len(), move |step, status| {
            let next = (step + 1 < self.len()).then(|| self.label(step + 1));
            report(step, status, next);
            if next.is_some() {
                self.go_to(step + 1);
                observer.rerun();
            }
        })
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
