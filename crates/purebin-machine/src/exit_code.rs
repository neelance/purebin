//! The kernel's output: its exit code. The harness names where it comes
//! from, once ([`Kernel::exit_code`](crate::Kernel::exit_code)): an
//! [`ExitSource`], a process or a graph. The kernel begins it at boot and
//! exits with its code once that is known and nothing more can happen.
//!
//! ```ignore
//! k.exit_code(p);                                                  // p's exit status
//! k.exit_code(purebin::evaluate(tool.run(&["make"], &[src.into()]))); // a graph's code
//! k.exit_code(purebin::evaluate(purebin::exit_code::first_failure(&[a, b]))); // 0 once both are; known at the first failure
//! k.exit_code(purebin::exit_code::phases(&[p], |_, status| { /* report */ })); // p's status, after a report
//! k.exit_code(purebin::exit_code::phases(&[evaluate(read), evaluate(write)], |i, status| ..)); // one after the other
//! ```
//!
//! A process and a graph meet only here: a process isn't a node of the
//! graph. It starts when begun (at boot, or when its phase comes:
//! [`phases`]), so what it mounts must be ready then; a program that
//! waits for what the graph computes is a tool's run, and several runs
//! whose codes merge are a graph ([`merge`], [`first_failure`]): there
//! is no implicit rule.

use core::cell::Cell;

use crate::process::{Ended, Process};
pub use purebin_graph::ExitCode;
use purebin_graph::{FirstFailure, Merge};

/// Where an exit code comes from ([`Kernel::exit_code`](crate::Kernel::exit_code)), or a
/// server ([`Kernel::serve`](crate::Kernel::serve)): begun once (at boot, or a later
/// phase: [`phases`]); asked for
/// its code whenever the kernel is idle.
pub trait ExitSource {
    /// Starts it: once, at boot after setup, or when its phase comes.
    fn begin(&self);
    /// Its code, once known.
    fn status(&self) -> Option<u32>;
}

/// A process: started when begun (what it mounts must be ready: a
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
        crate::goals::began();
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

/// `sources` one after another, phases: each begins once the one before
/// it has its code and `report(i, code)` ran for it (source `i`); the code
/// is the last one's. One source is a report once its code is known (what
/// a process read, a run's output). Outside the graph: what a later phase
/// needs isn't evaluated before it begins, and a phase's code is final
/// once reported. Phases of a version of an input (a `Timeline`) are
/// inside the graph: `purebin_timeline::steps`.
pub fn phases(sources: &[&'static dyn ExitSource], report: impl Fn(usize, u32) + 'static) -> &'static dyn ExitSource {
    assert!(!sources.is_empty(), "phases: at least one source");
    let size = core::mem::size_of_val(sources);
    let ptr = crate::mmu::alloc_contiguous(size).expect("out of memory for phases") as *mut &'static dyn ExitSource;
    // SAFETY: fresh memory for `sources.len()` entries, never freed.
    let sources: &'static [&'static dyn ExitSource] = unsafe {
        core::ptr::copy_nonoverlapping(sources.as_ptr(), ptr, sources.len());
        core::slice::from_raw_parts(ptr, sources.len())
    };
    crate::kernel::leak_in_frames(Phases { sources, report, at: Cell::new(0), code: Cell::new(None) })
}

struct Phases<F> {
    sources: &'static [&'static dyn ExitSource],
    report: F,
    /// The phase begun last.
    at: Cell<usize>,
    /// The last phase's code, once reported.
    code: Cell<Option<u32>>,
}

impl<F: Fn(usize, u32)> ExitSource for Phases<F> {
    fn begin(&self) {
        self.sources[0].begin();
    }
    fn status(&self) -> Option<u32> {
        while self.code.get().is_none() {
            let at = self.at.get();
            let code = self.sources[at].status()?;
            (self.report)(at, code);
            if at + 1 == self.sources.len() {
                self.code.set(Some(code));
            } else {
                self.at.set(at + 1);
                self.sources[at + 1].begin();
            }
        }
        self.code.get()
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
