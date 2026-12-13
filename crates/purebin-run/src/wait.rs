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
//!
//! A future the block awaits that isn't a [`wait`] (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_graph::{BEHIND_FAILURE, ExitCode, status_of};

use crate::graph;

/// `code`'s exit code, once known: the module's docs. A node behind a
/// failure is known as [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE).
/// A wait made in an `async` block is made after setup, which must have
/// made the kernel's evaluator: a tool or a node of the graph made there
/// does ([`Tool::new`](crate::Tool::new), [`graph::first_failure`]), and
/// so does a wait.
pub fn wait(code: &'static dyn ExitCode) -> Wait {
    graph::graph();
    Wait { code, asked: None }
}

/// A node's exit code as a future ([`wait`]).
pub struct Wait {
    code: &'static dyn ExitCode,
    /// While `code` is a goal (from the first poll until the code is
    /// known): how many steps had moved nothing when it became one
    /// ([`graph::still_steps`]).
    asked: Option<u64>,
}

impl Future for Wait {
    type Output = u32;
    /// The first poll makes the node a goal, and wakes the future: the
    /// kernel goes on to step. A later one answers once a step taken since
    /// moved nothing and the code is known. The kernel polls its pending
    /// goals at each round of its idle work, after the evaluator's step.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
        let Some(asked) = self.asked else {
            graph::graph().goal(self.code);
            self.asked = Some(graph::still_steps());
            cx.waker().wake_by_ref();
            return Poll::Pending;
        };
        if graph::still_steps() == asked {
            return Poll::Pending;
        }
        let code = self.code;
        let known = graph::in_pass(|| {
            let status = status_of(code);
            if status == Some(BEHIND_FAILURE) {
                graph::behind(code); // the goal ends here: why, while it reaches it
            }
            status
        });
        match known {
            Some(code) => {
                graph::graph().drop_goal(self.code);
                self.asked = None;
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
            graph::graph().drop_goal(self.code);
        }
    }
}
