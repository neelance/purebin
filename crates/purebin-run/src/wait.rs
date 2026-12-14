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

use purebin_machine::Failure;
use core::fmt;

use purebin_graph::Node;
use purebin_posix::fs::{Tree, Var};

use crate::graph;

/// `code`'s exit code, once known: the module's docs. A node behind a
/// failure is known as [`Failure::BEHIND_FAILURE`] ([`status_of`]).
/// A wait made in an `async` block is made after setup, which must have
/// made the kernel's evaluator: a tool or a node of the graph made there
/// does ([`Tool::new`](crate::Tool::new)), and so does a wait.
pub fn wait(code: &'static dyn ExitCode) -> Wait {
    first_failure(&[code])
}

/// `Ok(())` once every one of `codes` is 0; else the first one's code, in
/// order, that isn't, known once every code is: the same inputs give the
/// same code, whichever failed first, and the runs after a failure finish
/// too (reported, cached); those behind it are known at once
/// ([`status_of`]). One wait for them all: they're
/// goals together, evaluated side by side, and their codes are taken
/// from one step, so none is from before a change another's run made
/// (awaited one after another, each would be needed only once the one
/// before it had its code).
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

/// A node with an exit code, known once it's done: a tool's run once it
/// has its result. [`wait`] makes one the kernel's exit code.
pub trait ExitCode: Node {
    /// The code, once known.
    fn status(&self) -> Option<Result<(), Failure>>;
}

/// `code`'s status, or [`Failure::BEHIND_FAILURE`] once it's behind a
/// failure ([`Node::failed`]) without a code of its own: a run that never
/// executed.
pub fn status_of(code: &dyn ExitCode) -> Option<Result<(), Failure>> {
    code.status()
        .or_else(|| code.failed().then_some(Err(Failure::BEHIND_FAILURE)))
}

/// `Ok(())` once every one of `codes` is; else the first failure in
/// order, known once every code is. So the code doesn't depend on which
/// finished first, and once known it stays; the codes after a failure are
/// waited for too, so independent runs finish (reported, cached) rather
/// than being left. One behind the failure is known at once
/// ([`status_of`]), so that wait costs nothing.
fn first_of(
    codes: impl IntoIterator<Item = Option<Result<(), Failure>>>,
) -> Option<Result<(), Failure>> {
    let mut first = Ok(());
    for code in codes {
        let code = code?;
        if first.is_ok() {
            first = code;
        }
    }
    Some(first)
}

/// A status as a harness prints it: "ok", the failure ("exit 3"), or
/// "unknown" while it isn't known (`shown(run.status())`).
pub fn shown(status: Option<Result<(), Failure>>) -> impl fmt::Display {
    struct Shown(Option<Result<(), Failure>>);
    impl fmt::Display for Shown {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self.0 {
                Some(Ok(())) => f.write_str("ok"),
                Some(Err(e)) => write!(f, "{e}"),
                None => f.write_str("unknown"),
            }
        }
    }
    Shown(status)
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
            if status == Err(Failure::BEHIND_FAILURE) {
                // The goal ends here: why, while it reaches it.
                let first = codes.iter().find(|&&c| status_of(c) != Some(Ok(())));
                graph::behind(*first.expect("a code behind a failure"));
            }
            Some(status)
        })
    }
}

/// `var`'s tree once it's ready, [`Failure::BEHIND_FAILURE`] once it
/// failed (a map with no tree for its input, a checkout that can't be had,
/// or behind a failure): the value can't be made because something it
/// needs failed, as a run behind a failure gets 105 ([`status_of`]). A
/// value made by the graph, waited for as a code is ([`wait`]), and the
/// tree taken from the step that answers.
///
/// ```ignore
/// async move {
///     let tree = purebin_run::tree(map.reader()).await?;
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
    type Output = Result<Tree, Failure>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Tree, Failure>> {
        let var = self.var;
        self.goals.poll(cx, || {
            if var.ready() {
                Some(Ok(var.tree()))
            } else {
                var.failed().then_some(Err(Failure::BEHIND_FAILURE))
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
