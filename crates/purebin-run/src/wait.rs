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
//! drives the evaluator: its node is a goal while the wait is pending,
//! and each poll takes a step. The goals are exactly what the pending
//! waits wait for: a node no step has waited for yet isn't needed, so it
//! isn't evaluated before (a later step's run). A wait answers only after
//! a step that moved nothing, taken on a later poll than the one that
//! asked: a step that changes an input (`Source::set`) and waits again
//! sees the code for the new version, never an answer from before.
//!
//! A future the block awaits that isn't a [`wait`] (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_graph::{ExitCode, status_of};

use crate::graph;

/// `code`'s exit code, once known: the module's docs. A node behind a
/// failure is known as [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE).
/// A wait made in an `async` block is made after setup, which must have
/// made the kernel's evaluator: a tool or a node of the graph made there
/// does ([`Tool::new`](crate::Tool::new), [`graph::first_failure`]), and
/// so does a wait.
pub fn wait(code: &'static dyn ExitCode) -> Wait {
    graph::graph();
    Wait { code, goal: false }
}

/// A node's exit code as a future ([`wait`]).
pub struct Wait {
    code: &'static dyn ExitCode,
    /// True while `code` is a goal: from the first poll until the code is
    /// known.
    goal: bool,
}

impl Future for Wait {
    type Output = u32;
    /// The first poll makes the node a goal; each later one takes a step,
    /// and answers once a step moved nothing and the code is known. A
    /// step that moved wakes the future: the kernel polls it again soon.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
        if !self.goal {
            graph::wait_goal(self.code, true);
            self.goal = true;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if graph::step() {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        match graph::in_pass(|| status_of(self.code)) {
            Some(code) => {
                graph::wait_goal(self.code, false);
                self.goal = false;
                Poll::Ready(code)
            }
            None => Poll::Pending,
        }
    }
}

/// A wait dropped while pending: what it waited for is no goal any more.
impl Drop for Wait {
    fn drop(&mut self) {
        if self.goal {
            graph::wait_goal(self.code, false);
        }
    }
}
