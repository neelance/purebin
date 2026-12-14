//! The graph's results as futures: what the kernel polls (setup returns
//! them, `k.serve`), and what a harness's own steps await, written as the
//! `async` block setup returns. A run's exit code ([`wait`], several
//! runs' at once: [`first_failure`]) or a value's tree ([`tree`]), as a
//! result: `Ok`, or a [`Failure`]. All are [`until`]: nodes to evaluate,
//! and a reading of them once they are.
//!
//! ```ignore
//! async move {                                  // returned by setup
//!     purebin_run::wait(build).await?;          // build is evaluated, then this goes on
//!     println!("built");
//!     purebin_run::wait(test).await             // test only now: the kernel's exit code
//! }
//! ```
//!
//! The kernel polls the futures it was given, and an [`until`] polled
//! makes its nodes goals of the evaluator while it's pending; the
//! evaluator takes its steps whenever the kernel is idle
//! ([`graph`](crate::graph)). The goals are what the pending waits wait
//! for (and the library's few for good): a node no step has waited for
//! yet isn't needed, so it isn't evaluated before (a later step's run). A
//! wait answers only after a step that moved nothing, taken since it
//! asked, with what its reading says in a pass: a step that changes an
//! input (`Source::set`) and waits again sees the code for the new
//! version, never an answer from before. Several codes that count
//! together are one wait ([`first_failure`]): read in one pass, they
//! describe the same state.
//!
//! A future the block awaits that isn't one of these (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use alloc::boxed::Box;
use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_graph::Node;
use purebin_machine::Failure;
use purebin_posix::fs::{Tree, Var};

use crate::{Run, graph};

/// `nodes` evaluated, then read: the answer of `read` once a step that
/// moved nothing was taken since the first poll and `read`, asked in a
/// graph pass, has one. The nodes are goals from the first poll until the
/// answer, or until the future is dropped. For a harness's own nodes
/// (anything that isn't a run or a variable), with its own reading:
///
/// ```ignore
/// let asks: Box<[&'static dyn Node]> = ...;
/// let all = purebin_run::until(asks.clone(), move || {
///     asks.iter().all(|a| a.ready()).then_some(())
/// });
/// ```
///
/// Made in setup, which makes the kernel's evaluator, or after it: a tool
/// or a node of the graph made there does ([`Tool::new`](crate::Tool::new)),
/// and so does an `until`.
pub fn until<T>(
    nodes: Box<[&'static dyn Node]>,
    read: impl FnMut() -> Option<T> + Unpin + 'static,
) -> impl Future<Output = T> + 'static {
    graph::graph();
    Until {
        goals: Goals::new(nodes),
        read,
    }
}

struct Until<F> {
    goals: Goals,
    read: F,
}

impl<T, F: FnMut() -> Option<T> + Unpin> Future for Until<F> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let Until { goals, read } = self.get_mut();
        goals.poll(cx, read)
    }
}

/// `run`'s exit code, once known: `Ok(())`, its failure, or
/// [`Failure::BEHIND_FAILURE`] once it's behind a failure (it never
/// executed). The module's docs.
pub fn wait(run: &'static Run) -> impl Future<Output = Result<(), Failure>> + 'static {
    first_failure(&[run])
}

/// `Ok(())` once every one of `runs` is; else the first failure in
/// order, known once every code is: the same inputs give the same code,
/// whichever failed first, and the runs after a failure finish too
/// (reported, cached); those behind it are known at once (105). One wait
/// for them all: they're goals together, evaluated side by side, and
/// their codes are read in one pass, so none is from before a change
/// another's run made (awaited one after another, each would be needed
/// only once the one before it had its code, and each would answer at a
/// step of its own).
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
pub fn first_failure(
    runs: &[&'static Run],
) -> impl Future<Output = Result<(), Failure>> + use<> {
    let runs: Box<[&'static Run]> = runs.into();
    let nodes = runs.iter().map(|&r| r as &'static dyn Node).collect();
    until(nodes, move || first_failure_now(&runs))
}

/// What [`first_failure`] answers, read now; `None` while a code isn't
/// known. For the reading of an [`until`] that waits for runs and more
/// at once, read in one pass:
///
/// ```ignore
/// let nodes = runs.iter().map(|&r| r as &'static dyn Node).chain([var as _]).collect();
/// purebin_run::until(nodes, move || {
///     let code = purebin_run::first_failure_now(&runs)?;
///     let tree = purebin_run::tree_now(var)?;
///     Some(code.and(tree.map(drop)))
/// })
/// ```
///
/// A failure behind another is kept for the kernel's report, which names
/// what failed if it exits with that code.
pub fn first_failure_now(runs: &[&'static Run]) -> Option<Result<(), Failure>> {
    let mut first = Ok(());
    let mut behind = None;
    for &run in runs {
        let code = code_of(run)?;
        if first.is_ok() && code.is_err() {
            first = code;
            behind = Some(run);
        }
    }
    if first == Err(Failure::BEHIND_FAILURE) {
        // The goals end with the answer: why, while they reach it.
        graph::behind(behind.expect("a code behind a failure"));
    }
    Some(first)
}

/// `run`'s code as a wait reads it: its status, or
/// [`Failure::BEHIND_FAILURE`] once it's behind a failure
/// ([`Node::failed`]) without a status of its own.
fn code_of(run: &Run) -> Option<Result<(), Failure>> {
    run.status()
        .or_else(|| run.failed().then_some(Err(Failure::BEHIND_FAILURE)))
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

/// `var`'s tree once it's ready, [`Failure::BEHIND_FAILURE`] once it
/// failed (a map with no tree for its input, a checkout that can't be had,
/// or behind a failure): the value can't be made because something it
/// needs failed, as a run behind a failure gets 105. A value made by the
/// graph, waited for as a code is ([`until`]), and the tree taken from
/// the pass that answers.
///
/// ```ignore
/// async move {
///     let tree = purebin_run::tree(map.reader()).await?;
///     println!("{} files", tree.files().len());
///     Ok(())
/// }
/// ```
pub fn tree(var: &'static dyn Var) -> impl Future<Output = Result<Tree, Failure>> + 'static {
    until(Box::new([var as &'static dyn Node]), move || tree_now(var))
}

/// What [`tree`] answers, read now; `None` while it isn't known. For the
/// reading of an [`until`] ([`first_failure_now`] shows one).
pub fn tree_now(var: &dyn Var) -> Option<Result<Tree, Failure>> {
    if var.ready() {
        Some(Ok(var.tree()))
    } else {
        var.failed().then_some(Err(Failure::BEHIND_FAILURE))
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
