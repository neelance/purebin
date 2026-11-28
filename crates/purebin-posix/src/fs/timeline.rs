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

    /// The node that steps through the versions as `observer` observes
    /// them: after each of its runs,
    /// `report(step, status, next)` with the version's index, the run's
    /// status and the next version's label (`None` after the last); its
    /// status, once the last version was observed, is the observer's.
    pub fn observed_by(&'static self, observer: &'static Program, report: impl Fn(usize, u32, Option<&'static str>) + 'static) -> &'static dyn ExitCode {
        Box::leak(Box::new(Observed { timeline: self, observer, report: Box::new(report), done: Cell::new(None) }))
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

/// A timeline stepped by its observer ([`Timeline::observed_by`]).
struct Observed {
    timeline: &'static Timeline,
    observer: &'static Program,
    report: Box<dyn Fn(usize, u32, Option<&'static str>)>,
    /// The observer's status for the last version, once observed.
    done: Cell<Option<u32>>,
}

impl Node for Observed {
    fn current(&self) -> bool {
        self.done.get().is_some()
    }
    /// The observer: its run against the version the timeline holds.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.observer);
    }
    /// The observer has run (not just started): report, then the next
    /// version and the observer again, or done.
    fn advance(&self) -> bool {
        let Some(status) = self.observer.status() else { return false };
        let step = self.timeline.at.get();
        let next = self.timeline.versions.get(step + 1).map(|(label, _)| *label);
        (self.report)(step, status, next);
        if next.is_some() {
            self.timeline.at.set(step + 1);
            self.observer.rerun();
        } else {
            self.done.set(Some(status));
        }
        true
    }
}

impl ExitCode for Observed {
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}
