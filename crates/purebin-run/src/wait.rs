//! A node's exit code as a future: what the kernel polls (setup returns
//! it, `k.serve`), and what a harness's own steps await, written as the
//! `async` block setup returns.
//!
//! ```ignore
//! async move {                                       // returned by setup
//!     let status = purebin_run::wait(build).await;   // build is evaluated, then this goes on
//!     println!("build: exit {status}");
//!     purebin_run::wait(test).await                  // test only now: the kernel's exit code
//! }
//! ```
//!
//! The kernel polls the futures it was given, and a [`wait`] polled
//! makes its node a goal of the evaluator while it's pending; the
//! evaluator takes its steps whenever the kernel is idle
//! ([`graph`](crate::graph)). The goals are what the pending waits wait
//! for (and the library's few for good): a node no step has waited for
//! yet isn't needed, so it isn't evaluated before (a later step's run). A
//! wait answers only after a step that moved nothing, taken since it
//! asked: a step that changes an input (`Source::set`) and waits again
//! sees the code for the new version, never an answer from before.
//! Several codes that count together are one wait ([`first_failure`]):
//! their codes are from the same step.
//!
//! A future the block awaits that isn't a [`wait`] (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_graph::{BEHIND_FAILURE, ExitCode, first_failure as first_of, status_of};

use crate::graph;

/// `code`'s exit code, once known: the module's docs. A node behind a
/// failure is known as [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE).
/// A wait made in an `async` block is made after setup, which must have
/// made the kernel's evaluator: a tool or a node of the graph made there
/// does ([`Tool::new`](crate::Tool::new)), and so does a wait.
pub fn wait(code: &'static dyn ExitCode) -> Wait {
    first_failure(&[code])
}

/// 0 once every one of `codes` is 0; else the first one's code, in order,
/// that isn't, known once it is and every one before it is known: the
/// same inputs give the same code, whichever failed first
/// ([`purebin_graph::first_failure`]). One wait for them all: they're
/// goals together, evaluated side by side, and their codes are taken
/// from one step, so none is from before a change another's run made
/// (awaited one after another, each would be needed only once the one
/// before it had its code). Once it answers, what only the codes after
/// the failure needed isn't evaluated any more.
///
/// ```ignore
/// async move {
///     let status = purebin_run::first_failure(&[build, test]).await;
///     println!("exit {status}");
///     status
/// }
/// ```
pub fn first_failure<C: AsCode + ?Sized>(codes: &[&'static C]) -> Wait {
    graph::graph();
    Wait {
        codes: codes.iter().map(|&c| c.as_code()).collect(),
        asked: None,
    }
}

/// A node with an exit code, of a type ([`Run`](crate::Run)) or any
/// (`dyn ExitCode`): [`first_failure`] takes a slice of either.
pub trait AsCode {
    fn as_code(&'static self) -> &'static dyn ExitCode;
}

impl<T: ExitCode> AsCode for T {
    fn as_code(&'static self) -> &'static dyn ExitCode {
        self
    }
}

impl AsCode for dyn ExitCode {
    fn as_code(&'static self) -> &'static dyn ExitCode {
        self
    }
}

/// Nodes' exit code as a future ([`wait`], [`first_failure`]).
pub struct Wait {
    codes: Box<[&'static dyn ExitCode]>,
    /// While `codes` are goals (from the first poll until the code is
    /// known): how many steps had moved nothing when they became goals
    /// ([`graph::still_steps`]).
    asked: Option<u64>,
}

impl Wait {
    fn drop_goals(&mut self) {
        for &c in self.codes.iter() {
            graph::graph().drop_goal(c);
        }
        self.asked = None;
    }
}

impl Future for Wait {
    type Output = u32;
    /// The first poll makes the nodes goals, and wakes the future: the
    /// kernel goes on to step. A later one answers once a step taken since
    /// moved nothing and the code is known. The kernel polls its pending
    /// goals at each round of its idle work, after the evaluator's step.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
        let Some(asked) = self.asked else {
            for &c in self.codes.iter() {
                graph::graph().goal(c);
            }
            self.asked = Some(graph::still_steps());
            cx.waker().wake_by_ref();
            return Poll::Pending;
        };
        if graph::still_steps() == asked {
            return Poll::Pending;
        }
        let codes = &self.codes;
        let known = graph::in_pass(|| {
            let status = first_of(codes.iter().map(|&c| status_of(c)))?;
            if status == BEHIND_FAILURE {
                // The goal ends here: why, while it reaches it.
                let first = codes.iter().find(|&&c| status_of(c) != Some(0));
                graph::behind(*first.expect("a code behind a failure"));
            }
            Some(status)
        });
        match known {
            Some(code) => {
                self.drop_goals();
                Poll::Ready(code)
            }
            None => Poll::Pending,
        }
    }
}

/// A wait dropped while pending: what it waited for is no goal any more.
impl Drop for Wait {
    fn drop(&mut self) {
        if self.asked.is_some() {
            self.drop_goals();
        }
    }
}
