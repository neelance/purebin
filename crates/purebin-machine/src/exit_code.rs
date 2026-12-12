//! The kernel's output: its exit code. The harness names where it comes
//! from, once ([`Kernel::exit_code`](crate::Kernel::exit_code)): a
//! [`Job`], such as a process or a graph (`purebin_run::evaluate`). The
//! kernel begins it at boot and exits with its code once that is known
//! and nothing more can happen.
//!
//! ```ignore
//! k.exit_code(p);                                                  // p's exit status
//! k.exit_code(purebin_run::evaluate(tool.run(&[], &[src.into()])));  // a graph's code
//! k.exit_code(purebin_run::evaluate(purebin_run::graph::first_failure(&[a, b])));   // 0 once both are; known at the first failure
//! k.exit_code(purebin_run::task(async move { /* wait, report, return a code */ })); // steps one after another
//! ```
//!
//! A process and a graph meet only here: a process isn't a node of the
//! graph. It starts when begun (at boot, or when a task waits for it:
//! `purebin_run::job`), so what it mounts must be ready then. A program
//! that waits for what the graph computes is a tool's run, and several
//! runs whose codes combine are a graph
//! (`purebin_run::graph::first_failure`). There is no implicit rule.

use crate::process::{self, Process};

/// Something begun once that ends with a code: a process, a graph
/// evaluated. The kernel's exit code comes from one
/// ([`Kernel::exit_code`](crate::Kernel::exit_code)), and a server is one
/// ([`Kernel::serve`](crate::Kernel::serve)). It's begun at boot (a
/// process also when a task waits for it), and asked for its code
/// whenever the kernel is idle.
pub trait Job {
    /// Called once.
    fn begin(&self);
    /// Its code, once known.
    fn status(&self) -> Option<u32>;
}

/// Its code is its exit status, or
/// [`EXIT_ABORTED`](crate::process::EXIT_ABORTED) for an aborted run.
impl Job for Process {
    fn begin(&self) {
        self.start();
    }
    fn status(&self) -> Option<u32> {
        self.ended()
            .map(|e| e.status().unwrap_or(process::EXIT_ABORTED))
    }
}
