//! The kernel's output: its exit code. The harness names where it comes
//! from, once ([`Kernel::exit_code`](crate::Kernel::exit_code)): an
//! [`ExitSource`], a process or a graph. The kernel begins it at boot and
//! exits with its code once that is known and nothing more can happen.
//!
//! ```ignore
//! k.exit_code(p);                                                  // p's exit status
//! k.exit_code(purebin::evaluate(tool.run(&["make"], &[src.into()]))); // a graph's code
//! k.exit_code(purebin::evaluate(purebin::exit_code::first_failure(&[a, b]))); // 0 once both are; known at the first failure
//! k.exit_code(purebin::exit_code::then(p, |status| { /* report */ })); // p's status, after a report
//! ```
//!
//! A process and a graph meet only here: a process isn't a node of the
//! graph. It starts at boot, so what it mounts must be ready then; a
//! program that waits for what the graph computes is a tool's run, and
//! several runs whose codes merge are a graph ([`merge`],
//! [`first_failure`]): there is no implicit rule.

use core::cell::Cell;

use crate::process::{Ended, Process};
pub use purebin_graph::ExitCode;
use purebin_graph::{FirstFailure, Merge};

/// Where an exit code comes from ([`Kernel::exit_code`](crate::Kernel::exit_code)), or a
/// server ([`Kernel::serve`](crate::Kernel::serve)): begun once, at boot; asked for
/// its code whenever the kernel is idle.
pub trait ExitSource {
    /// Starts it: once, at boot, after setup.
    fn begin(&self);
    /// Its code, once known.
    fn status(&self) -> Option<u32>;
}

/// A process: started at boot (what it mounts must be ready: a
/// process doesn't wait for the graph); its exit status once its run
/// ended, [`EXIT_ABORTED`](crate::process::EXIT_ABORTED) for an aborted run.
impl ExitSource for Process {
    fn begin(&self) {
        let mut waits = false;
        self.inputs(&mut |n| waits |= !n.ready());
        assert!(
            !waits,
            "[{}] what it mounts isn't ready at boot (a store path, a run's output): a process doesn't wait for the graph; make it a tool's run",
            self.name()
        );
        self.start();
    }
    fn status(&self) -> Option<u32> {
        self.ended().map(|e| match e {
            Ended::Exited(status) => status,
            Ended::Aborted(_) => crate::process::EXIT_ABORTED,
        })
    }
}

/// A graph as an exit source ([`evaluate`]).
pub struct Evaluated(&'static dyn ExitCode);

/// Its node becomes a goal: the scheduler evaluates it. Its code is the
/// node's.
impl ExitSource for Evaluated {
    fn begin(&self) {
        crate::goals::goal(self.0);
    }
    fn status(&self) -> Option<u32> {
        self.0.status()
    }
}

/// `code`, a node of the graph (a tool's run, a timeline's, [`merge`]
/// or [`first_failure`] of several), as an exit source: the scheduler
/// evaluates it.
pub fn evaluate(code: &'static dyn ExitCode) -> &'static Evaluated {
    crate::kernel::leak_in_frames(Evaluated(code))
}

/// `source` with a report: once its code is known, `report(code)` runs
/// (once), then the code is passed through. For what a test shows once
/// its process or graph is done (its reads, a run's output). Outside the
/// graph: a report a later phase must wait for is a step of
/// `purebin_timeline` (`steps`, `sequence`).
pub fn then(source: &'static dyn ExitSource, report: impl Fn(u32) + 'static) -> &'static dyn ExitSource {
    crate::kernel::leak_in_frames(Then { source, report, reported: Cell::new(None) })
}

struct Then<F> {
    source: &'static dyn ExitSource,
    report: F,
    reported: Cell<Option<u32>>,
}

impl<F: Fn(u32)> ExitSource for Then<F> {
    fn begin(&self) {
        self.source.begin();
    }
    fn status(&self) -> Option<u32> {
        if self.reported.get().is_none() {
            let code = self.source.status()?;
            (self.report)(code);
            self.reported.set(Some(code));
        }
        self.reported.get()
    }
}

/// Every one of `codes` is computed; the code is `merge` of theirs, in
/// order ([`purebin_graph::Merge`]).
pub fn merge(codes: &[&'static dyn ExitCode], merge: fn(&[u32]) -> u32) -> &'static dyn ExitCode {
    crate::kernel::leak_in_frames(Merge::new(codes, merge))
}

/// 0 once every one of `codes` is 0; known as soon as one isn't, which
/// is then the code (the first such in order, of those known): what
/// waits behind a failure (a consumer of a failed run's output) never
/// becomes known, and needn't be ([`purebin_graph::FirstFailure`]).
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    crate::kernel::leak_in_frames(FirstFailure::new(codes))
}
