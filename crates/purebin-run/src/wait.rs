//! A node's exit code as a future of a result (`Ok(())` or a
//! [`Failure`]): what the kernel polls (setup returns it, `k.serve`), and
//! what a harness's own steps await, written as the `async` block setup
//! returns.
//!
//! ```ignore
//! async move {                                  // returned by setup
//!     purebin_run::wait(build).await?;          // build is evaluated, then this goes on
//!     println!("built");
//!     purebin_run::wait(test).await             // test only now: the kernel's exit code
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
//! their codes are from the same step. A value the graph makes, a map's
//! tree or a checkout, is waited for as its tree ([`tree`]).
//!
//! A future the block awaits that isn't a [`wait`] (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_machine::exit::{self, Failure};
use purebin_graph::{BEHIND_FAILURE, ExitCode, Node, first_failure as first_of, status_of};
use purebin_posix::fs::{Tree, Var};

use crate::graph;

/// `code`'s exit code, once known: the module's docs. A node behind a
/// failure is known as [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE).
/// A wait made in an `async` block is made after setup, which must have
/// made the kernel's evaluator: a tool or a node of the graph made there
/// does ([`Tool::new`](crate::Tool::new)), and so does a wait.
pub fn wait(code: &'static dyn ExitCode) -> Wait {
    first_failure(&[code])
}

/// `Ok(())` once every one of `codes` is 0; else the first one's code, in
/// order, that isn't, known once it is and every one before it is known: the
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
///     let result = purebin_run::first_failure(&[build, test]).await;
///     if let Err(e) = result {
///         println!("{e}"); // "exit 3"
///     }
///     result
/// }
/// ```
pub fn first_failure<C: AsCode + ?Sized>(codes: &[&'static C]) -> Wait {
    graph::graph();
    let codes: Box<[_]> = codes.iter().map(|&c| c.as_code()).collect();
    Wait {
        goals: Goals::new(codes.iter().map(|&c| c as &'static dyn Node).collect()),
        codes,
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
    goals: Goals,
}

impl Future for Wait {
    type Output = Result<(), Failure>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Failure>> {
        let Wait { codes, goals } = &mut *self;
        goals.poll(cx, || {
            let status = first_of(codes.iter().map(|&c| status_of(c)))?;
            if status == BEHIND_FAILURE {
                // The goal ends here: why, while it reaches it.
                let first = codes.iter().find(|&&c| status_of(c) != Some(0));
                graph::behind(*first.expect("a code behind a failure"));
            }
            Some(exit::status(status))
        })
    }
}

/// `var`'s tree once it's ready, `None` once it failed (a map with no
/// tree for its input, a checkout that can't be had, or behind a
/// failure): a value made by the graph, waited for as a code is
/// ([`wait`]), and the tree taken from the step that answers.
///
/// ```ignore
/// async move {
///     let Some(tree) = purebin_run::tree(map.reader()).await else {
///         return Err(Failure::BEHIND_FAILURE);
///     };
///     println!("{} files", tree.files().len());
///     Ok(())
/// }
/// ```
pub fn tree(var: &'static dyn Var) -> TreeWait {
    graph::graph();
    TreeWait {
        var,
        goals: Goals::new(Box::new([var as &'static dyn Node])),
    }
}

/// A variable's tree as a future ([`tree`]).
pub struct TreeWait {
    var: &'static dyn Var,
    goals: Goals,
}

impl Future for TreeWait {
    type Output = Option<Tree>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Tree>> {
        let var = self.var;
        self.goals.poll(cx, || {
            if var.ready() {
                Some(Some(var.tree()))
            } else {
                var.failed().then_some(None)
            }
        })
    }
}

/// The nodes a wait waits for, goals while it's pending.
struct Goals {
    nodes: Box<[&'static dyn Node]>,
    /// While `nodes` are goals (from the first poll until the answer):
    /// how many steps had moved nothing when they became goals
    /// ([`graph::still_steps`]).
    asked: Option<u64>,
}

impl Goals {
    fn new(nodes: Box<[&'static dyn Node]>) -> Goals {
        Goals { nodes, asked: None }
    }

    /// The first poll makes the nodes goals, and wakes the future: the
    /// kernel goes on to step. A later one answers once a step taken since
    /// moved nothing and `answer` (asked in a graph pass) has one; the
    /// nodes are no goals then. The kernel polls its pending goals at
    /// each round of its idle work, after the evaluator's step.
    fn poll<T>(&mut self, cx: &mut Context<'_>, answer: impl FnOnce() -> Option<T>) -> Poll<T> {
        let Some(asked) = self.asked else {
            for &n in self.nodes.iter() {
                graph::graph().goal(n);
            }
            self.asked = Some(graph::still_steps());
            cx.waker().wake_by_ref();
            return Poll::Pending;
        };
        if graph::still_steps() == asked {
            return Poll::Pending;
        }
        match graph::in_pass(answer) {
            Some(answer) => {
                self.drop_goals();
                Poll::Ready(answer)
            }
            None => Poll::Pending,
        }
    }

    fn drop_goals(&mut self) {
        for &n in self.nodes.iter() {
            graph::graph().drop_goal(n);
        }
        self.asked = None;
    }
}

/// A wait dropped while pending: what it waited for is no goal any more.
impl Drop for Goals {
    fn drop(&mut self) {
        if self.asked.is_some() {
            self.drop_goals();
        }
    }
}
