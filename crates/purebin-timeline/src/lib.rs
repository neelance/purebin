//! A test that advances in phases: the phases are data (versions of an
//! input, a program's runs), and one node moves from one to the next, once
//! the last one's result is known.
//!
//! - [`Timeline`]: versions of a tree, one after another, as a variable
//!   ([`Var`]): mounted like any other.
//! - [`steps`]: what depends on it observed once per version, a report
//!   each time, and the move to the next. [`then`]: one report.
//! - [`sequence`]: sources (a tool's runs) observed one after another,
//!   each started only once the one before it was reported.
//!
//! ```ignore
//! let v0 = Tree::empty().file("/server.js", SERVER_JS);
//! let v1 = v0.file("/lib/greet.js", NEW_GREET_JS);
//! let app = purebin_timeline::Timeline::new(&[("the app", v0), ("edit lib/greet.js", v1)]);
//! server_files.mount("/app", app);           // the server sees one version, then the next
//! k.exit_code(purebin_timeline::steps(fetch, app.len(), move |step, status| {
//!     /* report */
//!     if let Some(label) = app.next(step) {  // the next version
//!         println!("-- {label}");
//!         fetch.rerun();                     // a program observes it again
//!     }
//! }));
//! ```
//!
//! A test of how programs react to a change (a server restarting, a run
//! executing again, a map's runs) declares the versions up front, as values,
//! instead of editing an input from a callback. The one thing that changes
//! over time is which version the timeline holds, and only the observing
//! node moves it ([`next`](Timeline::next)): once what it observes is
//! known for version *n*. A program observing it is put back to waiting
//! ([`Program::rerun`](purebin::Program::rerun)), and the scheduler starts it again once what it
//! needs is ready for the new version (a server serving it); a map or a
//! tool's run notices the change itself.
//!
//! Built on the public graph only ([`Node`], [`ExitCode`], [`Var`]): no
//! kernel internals.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin::exit_code::ExitCode;
use purebin::kernel::Node;
use purebin_posix::fs::{Mounted, Tree, Var};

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
    /// their next run on, tools' runs notice what changed.
    pub fn next(&self, step: usize) -> Option<&'static str> {
        let (label, _) = self.versions.get(step + 1)?;
        self.at.set(step + 1);
        Some(label)
    }
}

/// Always there: it holds a version.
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

/// `source` observed `count` times, one after another: each time its
/// status is known, `next(step, status)` (step 0, 1, ...) reports what it
/// shows and, unless it was the last step, changes what `source` depends
/// on for the next (moves a timeline on, sets a program's next arguments
/// and [reruns](purebin::Program::rerun) it), which makes its status unknown until
/// it's computed again. Its own status, after the last step, is
/// `source`'s. If `next` changes nothing `source` depends on, the next
/// step is observed at once.
pub fn steps(source: &'static dyn ExitCode, count: usize, next: impl Fn(usize, u32) + 'static) -> &'static dyn ExitCode {
    assert!(count > 0, "steps: at least one");
    Box::leak(Box::new(Steps { source, count, next, step: Cell::new(0), done: Cell::new(None) }))
}

/// `source`'s status, once `then(status)` has run with it: a report of
/// what it shows ([`steps`] with one step).
pub fn then(source: &'static dyn ExitCode, then: impl Fn(u32) + 'static) -> &'static dyn ExitCode {
    steps(source, 1, move |_, status| then(status))
}

/// `sources` observed one after another: each is needed (so started)
/// only once the one before it was reported, `report(i, status)` for
/// source `i`; its status, after the last report, is the last source's.
/// For runs that must happen in order (one each, with its own arguments:
/// a program's runs as a tool's), each one's result reported before the
/// next starts.
pub fn sequence(sources: &[&'static dyn ExitCode], report: impl Fn(usize, u32) + 'static) -> &'static dyn ExitCode {
    assert!(!sources.is_empty(), "sequence: at least one source");
    let current: &'static Current = Box::leak(Box::new(Current { sources: sources.to_vec(), at: Cell::new(0) }));
    steps(current, sources.len(), move |i, status| {
        report(i, status);
        if i + 1 < current.sources.len() {
            current.at.set(i + 1);
        }
    })
}

/// The source of a [`sequence`] being observed.
struct Current {
    sources: Vec<&'static dyn ExitCode>,
    at: Cell<usize>,
}

impl Node for Current {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.sources[self.at.get()]);
    }
}

impl ExitCode for Current {
    fn status(&self) -> Option<u32> {
        self.sources[self.at.get()].status()
    }
}

/// A source observed step by step ([`steps`]).
struct Steps<F> {
    source: &'static dyn ExitCode,
    count: usize,
    next: F,
    step: Cell<usize>,
    /// The last step's status, once observed.
    done: Cell<Option<u32>>,
}

impl<F: Fn(usize, u32)> Node for Steps<F> {
    fn ready(&self) -> bool {
        self.done.get().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.source);
    }
    /// The source's status is known for this step: report, then the next
    /// step or done.
    fn advance(&self) -> purebin::Step {
        let Some(status) = self.source.status() else { return purebin::Step::Waits };
        let step = self.step.get();
        (self.next)(step, status);
        if step + 1 < self.count {
            self.step.set(step + 1);
        } else {
            self.done.set(Some(status));
        }
        purebin::Step::Moved
    }
}

impl<F: Fn(usize, u32)> ExitCode for Steps<F> {
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}
