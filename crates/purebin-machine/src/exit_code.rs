//! The kernel's output: its exit code, computed from programs' exit
//! statuses. The harness names where it comes from, once
//! ([`Kernel::exit_code`](crate::Kernel::exit_code)), and that is the
//! kernel's goal: the programs it names run, and the kernel exits with the
//! code once nothing can run any more.
//!
//! ```ignore
//! k.exit_code(p);                                         // p's exit status
//! k.exit_code(purebin::exit_code::first_failure(&[a, b])); // 0 once both are; known at the first failure
//! k.exit_code(purebin::exit_code::merge(&[a, b], |codes| codes.iter().copied().max().unwrap()));
//! ```
//!
//! Running several programs that don't depend on each other means saying
//! how their codes merge: there is no implicit rule. A program another one
//! depends on (b mounts what a's action produces) needn't be named: b
//! needs it.

use crate::process::{Ended, Process};
pub use purebin_graph::ExitCode;
use purebin_graph::{FirstFailure, Merge};

/// A program's exit status once its run ended;
/// [`EXIT_ABORTED`](crate::process::EXIT_ABORTED) for an aborted run.
impl ExitCode for Process {
    fn status(&self) -> Option<u32> {
        self.ended().map(|e| match e {
            Ended::Exited(status) => status,
            Ended::Aborted(_) => crate::process::EXIT_ABORTED,
        })
    }
}

/// Every one of `codes` is computed; the kernel's code is `merge` of
/// theirs, in order ([`purebin_graph::Merge`]).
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
