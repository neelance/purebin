//! The kernel's output: its exit code, computed from programs' exit
//! statuses. The harness names where it comes from, once
//! ([`Kernel::exit_code`](crate::Kernel::exit_code)), and that is the
//! kernel's goal: the programs it names run, and the kernel exits with the
//! code once nothing can run any more.
//!
//! ```ignore
//! k.exit_code(p);                                         // p's exit status
//! k.exit_code(purebin::exit_code::last(&[lua, wc]));      // both run; wc's status (a shell pipeline)
//! k.exit_code(purebin::exit_code::first_failure(&[a, b])); // both run; 0, or the first failure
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

/// Every one of `codes` is computed; the code is 0 if all are, else the
/// first one that isn't (in order).
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    merge(codes, |c| c.iter().copied().find(|&c| c != 0).unwrap_or(0))
}

/// `source` observed `count` times, one after another: each time its
/// status is known, `next(step, status)` (step 0, 1, ...) reports what it
/// shows and, unless it was the last step, changes what `source` depends
/// on for the next (moves a timeline on, sets a program's next arguments
/// and [reruns](Program::rerun) it), which makes its status unknown until
/// it's computed again. Its own status, after the last step, is
/// `source`'s.
///
/// How a test advances in phases: the phases are data (versions of an
/// input, a program's runs), and this node is the one place that moves
/// from one to the next, once the last one's result is known. If `next`
/// changes nothing `source` depends on, the next step is observed at once.
pub fn steps(source: &'static dyn ExitCode, count: usize, next: impl Fn(usize, u32) + 'static) -> &'static dyn ExitCode {
    assert!(count > 0, "exit_code::steps: at least one");
    crate::kernel::leak_in_frames(Steps { source, count, next, step: core::cell::Cell::new(0), done: core::cell::Cell::new(None) })
}

/// `source`'s status, once `then(status)` has run with it: a report of
/// what it shows ([`steps`] with one step).
pub fn then(source: &'static dyn ExitCode, then: impl Fn(u32) + 'static) -> &'static dyn ExitCode {
    steps(source, 1, move |_, status| then(status))
}

/// A source observed step by step ([`steps`]).
struct Steps<F> {
    source: &'static dyn ExitCode,
    count: usize,
    next: F,
    step: core::cell::Cell<usize>,
    /// The last step's status, once observed.
    done: core::cell::Cell<Option<u32>>,
}

impl<F: Fn(usize, u32)> Node for Steps<F> {
    fn current(&self) -> bool {
        self.done.get().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.source);
    }
    /// The source's status is known for this step: report, then the next
    /// step or done.
    fn advance(&self) -> bool {
        let Some(status) = self.source.status() else { return false };
        let step = self.step.get();
        (self.next)(step, status);
        if step + 1 < self.count {
            self.step.set(step + 1);
        } else {
            self.done.set(Some(status));
        }
        true
    }
}

impl<F: Fn(usize, u32)> ExitCode for Steps<F> {
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}
