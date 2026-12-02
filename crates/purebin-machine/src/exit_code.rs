//! The kernel's output: its exit code. The harness names where it comes
//! from, once ([`Kernel::exit_code`](crate::Kernel::exit_code)): a
//! [`Job`], a process or a graph (`purebin_posix::evaluate`). The
//! kernel begins it at boot and exits with its code once that is known
//! and nothing more can happen.
//!
//! ```ignore
//! k.exit_code(p);                                                  // p's exit status
//! k.exit_code(purebin_posix::evaluate(tool.run(&["make"], &[src.into()])));  // a graph's code
//! k.exit_code(purebin_posix::evaluate(purebin_posix::graph::first_failure(&[a, b])));   // 0 once both are; known at the first failure
//! k.exit_code(purebin_machine::exit_code::phases(&[p], |_, status| { /* report */ })); // p's status, after a report
//! k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(read), purebin_posix::evaluate(write)], |i, status| ..)); // one after the other
//! ```
//!
//! A process and a graph meet only here: a process isn't a node of the
//! graph. It starts when begun (at boot, or when its phase comes:
//! [`phases`]), so what it mounts must be ready then; a program that
//! waits for what the graph computes is a tool's run, and several runs
//! whose codes merge are a graph (`purebin_posix::graph::merge`, `first_failure`): there
//! is no implicit rule.

use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::process::{Ended, Process};

/// The most phases one [`phases`] takes.
pub const MAX: usize = 32;

/// A job: something begun once that ends with a code (a process, a graph
/// evaluated, [`phases`] of several). The kernel's exit code comes from
/// one ([`Kernel::exit_code`](crate::Kernel::exit_code)), and a server is
/// one ([`Kernel::serve`](crate::Kernel::serve)). Begun at boot, or when
/// its phase comes; asked for its code whenever the kernel is idle.
pub trait Job {
    /// Starts it: once, at boot after setup, or when its phase comes.
    fn begin(&self);
    /// Its code, once known.
    fn status(&self) -> Option<u32>;
}

/// A process: started when begun (what it mounts must be ready: a
/// process doesn't wait for the graph); its exit status once its run
/// ended, [`EXIT_ABORTED`](crate::process::EXIT_ABORTED) for an aborted run.
impl Job for Process {
    fn begin(&self) {
        self.start();
    }
    fn status(&self) -> Option<u32> {
        self.ended().map(|e| match e {
            Ended::Exited(status) => status,
            Ended::Aborted(_) => crate::process::EXIT_ABORTED,
        })
    }
}

/// `jobs` one after another, phases: each begins once the one before
/// it has its code and `report(i, code)` ran for it (job `i`); the code
/// is the last one's. One job is a report once its code is known (what
/// a process read, a run's output). Outside the graph: what a later phase
/// needs isn't evaluated before it begins, and a phase's code is final
/// once reported. Phases of a version of an input (a `Timeline`) are
/// inside the graph: `purebin_timeline::steps`.
pub fn phases(jobs: &[&'static dyn Job], report: impl Fn(usize, u32) + 'static) -> &'static dyn Job {
    assert!(!jobs.is_empty() && jobs.len() <= MAX, "phases: 1 to {MAX} jobs");
    let mut all = [jobs[0]; MAX];
    all[..jobs.len()].copy_from_slice(jobs);
    crate::kernel::leak_in_frames(Phases { jobs: all, len: jobs.len(), report, at: Cell::new(0), code: Cell::new(None) })
}

/// How many phases began after the first ([`phases`]): asking the exit
/// code may begin the next phase, which is progress (the kernel doesn't
/// report a deadlock between phases).
static PHASES_BEGUN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn phases_begun() -> usize {
    PHASES_BEGUN.load(Ordering::Relaxed)
}

struct Phases<F> {
    /// The first `len` are the phases.
    jobs: [&'static dyn Job; MAX],
    len: usize,
    report: F,
    /// The phase begun last.
    at: Cell<usize>,
    /// The last phase's code, once reported.
    code: Cell<Option<u32>>,
}

impl<F: Fn(usize, u32)> Job for Phases<F> {
    fn begin(&self) {
        self.jobs[0].begin();
    }
    fn status(&self) -> Option<u32> {
        while self.code.get().is_none() {
            let at = self.at.get();
            let code = self.jobs[at].status()?;
            (self.report)(at, code);
            if at + 1 == self.len {
                self.code.set(Some(code));
            } else {
                self.at.set(at + 1);
                PHASES_BEGUN.fetch_add(1, Ordering::Relaxed);
                self.jobs[at + 1].begin();
            }
        }
        self.code.get()
    }
}
