//! The kernel's output: its exit code, computed from programs' exit
//! statuses. The harness names where it comes from, once
//! ([`Kernel::exit_code`](crate::Kernel::exit_code)), and that is the
//! kernel's goal: the programs it names run, and the kernel exits with the
//! code once nothing can run any more.
//!
//! ```ignore
//! k.exit_code(p);                                         // p's exit status
//! k.exit_code(purebin::exit_code::last(&[gen, wc]));      // both run; wc's status (a shell pipeline)
//! k.exit_code(purebin::exit_code::first_failure(&[a, b])); // 0 once both are; known at the first failure
//! k.exit_code(purebin::exit_code::merge(&[a, b], |codes| codes.iter().copied().max().unwrap()));
//! ```
//!
//! Running several programs that don't depend on each other means saying
//! how their codes merge: there is no implicit rule. A program another one
//! depends on (b mounts what a's action produces) needn't be named: b
//! needs it.

use crate::kernel::{Ended, Node, Program};

/// A source of the kernel's exit code: a node whose status is known once
/// it's done (see the [module docs](self)).
pub trait ExitCode: Node {
    /// The code, once known.
    fn status(&self) -> Option<u32>;
}

/// A program's exit status once its run ended;
/// [`EXIT_ABORTED`](crate::kernel::EXIT_ABORTED) for an aborted run.
impl ExitCode for Program {
    fn status(&self) -> Option<u32> {
        self.ended().map(|e| match e {
            Ended::Exited(status) => status,
            Ended::Aborted(_) => crate::kernel::EXIT_ABORTED,
        })
    }
}

/// The most sources one merge takes.
const MAX: usize = 32;

/// Several sources' codes, merged once all are known.
struct Merge {
    codes: [Option<&'static dyn ExitCode>; MAX],
    merge: fn(&[u32]) -> u32,
}

impl Node for Merge {
    fn current(&self) -> bool {
        self.codes.iter().flatten().all(|c| c.status().is_some())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in self.codes.iter().flatten() {
            each(*c);
        }
    }
}

impl ExitCode for Merge {
    fn status(&self) -> Option<u32> {
        let mut all = [0; MAX];
        let mut n = 0;
        for c in self.codes.iter().flatten() {
            all[n] = c.status()?;
            n += 1;
        }
        Some((self.merge)(&all[..n]))
    }
}

/// Every one of `codes` is computed; the kernel's code is `merge` of
/// theirs, in order.
pub fn merge(codes: &[&'static dyn ExitCode], merge: fn(&[u32]) -> u32) -> &'static dyn ExitCode {
    assert!(!codes.is_empty() && codes.len() <= MAX, "exit_code::merge: 1 to {MAX} sources");
    let mut all = [None; MAX];
    for (slot, c) in all.iter_mut().zip(codes) {
        *slot = Some(*c);
    }
    crate::kernel::leak_in_frames(Merge { codes: all, merge })
}

/// Every one of `codes` is computed; the code is the last one's, as a
/// shell pipeline's status.
pub fn last(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    merge(codes, |c| c[c.len() - 1])
}

/// 0 once every one of `codes` is 0; known as soon as one isn't, which
/// is then the code (the first such in order, of those known): what
/// waits behind a failure (a consumer of a failed run's output) never
/// becomes known, and needn't be.
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    assert!(!codes.is_empty() && codes.len() <= MAX, "exit_code::first_failure: 1 to {MAX} sources");
    let mut all = [None; MAX];
    for (slot, c) in all.iter_mut().zip(codes) {
        *slot = Some(*c);
    }
    crate::kernel::leak_in_frames(FirstFailure { codes: all })
}

/// Sources' codes: 0, or the first failure, known as soon as one is.
struct FirstFailure {
    codes: [Option<&'static dyn ExitCode>; MAX],
}

impl Node for FirstFailure {
    fn current(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in self.codes.iter().flatten() {
            each(*c);
        }
    }
}

impl ExitCode for FirstFailure {
    fn status(&self) -> Option<u32> {
        let mut all_zero = true;
        for c in self.codes.iter().flatten() {
            match c.status() {
                Some(0) => {}
                Some(code) => return Some(code),
                None => all_zero = false,
            }
        }
        all_zero.then_some(0)
    }
}
