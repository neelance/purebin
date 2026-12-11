//! A test that advances through versions of an input: the versions are
//! data, and one node moves from one to the next, once what depends on
//! the last one is known.
//!
//! - [`Timeline`]: versions of a tree, one after another, as a variable
//!   ([`Var`]), mounted like any other.
//! - [`steps`]: what depends on it observed once per version, a report
//!   each time, and the move to the next.
//!
//! Both are nodes in the graph like any other. Runs one after another (a
//! tool's, each with its own arguments) are phases of the kernel's exit
//! code instead, outside the graph (`purebin_machine::exit_code::phases`).
//!
//! ```ignore
//! let v0 = Tree::empty().file("/server.js", SERVER_JS);
//! let v1 = v0.file("/lib/greet.js", NEW_GREET_JS);
//! let app = purebin_timeline::Timeline::new(&[("the app", v0), ("edit lib/greet.js", v1)]);
//! server_files.mount("/app", app);           // the server sees one version, then the next
//! let get = fetch.run(&[], &[net.serving(8080, server).into()]); // executes again when what's served changes
//! k.exit_code(purebin_run::evaluate(purebin_timeline::steps(get, app.len(), move |step, status| {
//!     /* report */
//!     if let Some(label) = app.next(step) {  // the next version
//!         println!("-- {label}");
//!     }
//! })));
//! ```
//!
//! A test of how programs react to a change (a server restarting, a run
//! executing again, a map's runs) declares the versions up front, as
//! values, instead of editing an input from a callback. The one thing that
//! changes over time is which version the timeline holds, and only the
//! observing node moves it ([`next`](Timeline::next)), once what it
//! observes is known for version *n*. What depends on the timeline notices
//! the change itself: a tool's run whose inputs changed decides again, and
//! executes once what it needs is ready for the new version; a map's runs
//! too.
//!
//! Built on the public graph only ([`Node`], [`ExitCode`], [`Var`]), no
//! kernel internals.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin_graph::{ExitCode, Node, Step};
use purebin_posix::fs::{Mounted, Tree, Var};

/// Versions of a tree, one at a time, as a variable. The node observing
/// what depends on it moves it to the next ([`next`](Timeline::next)).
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

    /// Moves on from version `step` to the next and returns its label, if
    /// there is one. Programs mounting the timeline see the new version
    /// from their next run on; tools' runs notice what changed.
    pub fn next(&self, step: usize) -> Option<&'static str> {
        let (label, _) = self.versions.get(step + 1)?;
        self.at.set(step + 1);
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

/// `source` observed `count` times, one after another. Each time its status
/// is known, `next(step, status)` is called, with step 0, 1, and so on. It
/// reports what `source` shows and, unless it was the last step, changes
/// what `source` depends on (moves a timeline on), which makes its status
/// unknown until it's computed again. If `next` changes nothing `source`
/// depends on, the next step is observed at once. After the last step, the
/// status is `source`'s.
pub fn steps(
    source: &'static dyn ExitCode,
    count: usize,
    next: impl Fn(usize, u32) + 'static,
) -> &'static dyn ExitCode {
    assert!(count > 0, "steps: at least one");
    Box::leak(Box::new(Steps {
        source,
        count,
        next,
        step: Cell::new(0),
        done: Cell::new(None),
    }))
}

struct Steps<F> {
    source: &'static dyn ExitCode,
    count: usize,
    next: F,
    step: Cell<usize>,
    /// The last step's status, once observed.
    done: Cell<Option<u32>>,
}

impl<F: Fn(usize, u32) + 'static> Node for Steps<F> {
    fn ready(&self) -> bool {
        self.done.get().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.source);
    }
    /// Once the source's status is known for this step: reports it, then
    /// goes to the next step or is done.
    fn advance(&self) -> Step {
        let Some(status) = self.source.status() else {
            return Step::Waits;
        };
        let step = self.step.get();
        (self.next)(step, status);
        if step + 1 < self.count {
            self.step.set(step + 1);
        } else {
            self.done.set(Some(status));
        }
        Step::Moved
    }
}

impl<F: Fn(usize, u32) + 'static> ExitCode for Steps<F> {
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}
