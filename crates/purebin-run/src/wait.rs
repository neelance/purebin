//! The graph's results as futures: what the kernel polls (setup returns
//! them, `k.serve`), and what a harness's own steps await, written as the
//! `async` block setup returns. A run's exit code ([`wait`], several
//! runs' at once: [`first_failure`]) or a value's tree ([`tree`]), as a
//! result: `Ok`, or a [`Failure`]. All are [`until`], nodes evaluated
//! until each is ready or has failed, then a reading of them. [`keep`]
//! never answers: its nodes stay goals, for a harness that watches.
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
//! ([`graph`]). The goals are what the pending waits wait
//! for (and the library's few for good): a node no step has waited for
//! yet isn't needed, so it isn't evaluated before (a later step's run). A
//! wait answers only after a step that moved nothing, taken since it
//! asked: a step that changes an
//! input (`Source::set`) and waits again sees the code for the new
//! version, never an answer from before. Several codes that count
//! together are one wait ([`first_failure`]): read at once, after the
//! same step, they describe the same state.
//!
//! A future the block awaits that isn't one of these (a process ending,
//! `p.await`) is polled whenever the kernel's idle work runs.

use alloc::boxed::Box;
use core::fmt;
use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::task::{Context, Poll};

use purebin_graph::Node;
use purebin_machine::Failure;
use purebin_posix::fs::{Lost, MadeOf, Tree, Use, Var};

use crate::{Run, graph};

/// Done once every one of `nodes` is ready or has failed
/// ([`Node::failed`]), at a step that moved nothing taken since the first
/// poll. The nodes are goals from the first poll until then, or until the
/// future is dropped. Read them after the `.await`: it goes on in the
/// same poll, with no step in between, so what they say is the state that
/// answered, kept by the nodes since ([`purebin_graph::revision`]). For a
/// harness's own nodes (anything that isn't a run or a variable):
///
/// ```ignore
/// purebin_run::until(asks).await;
/// println!("{} answered", asks.len());
/// ```
///
/// Made in setup, which makes the kernel's evaluator, or after it: a tool
/// or a node of the graph made there does ([`Tool::new`](crate::Tool::new)),
/// and so does an `until`.
pub fn until(nodes: Box<[&'static dyn Node]>) -> impl Future<Output = ()> + 'static {
    graph::graph();
    Until { nodes, asked: None }
}

/// Keeps `nodes` goals for as long as the kernel runs: they're made, and
/// made again when what they read changes, whatever their results. It
/// never answers. For [`Kernel::serve`](purebin_machine::Kernel::serve) in
/// a harness that watches its inputs: a [`wait`] served instead answers
/// once its run has a result, and the run is no goal from then on, so
/// it's neither made again nor shown on a dashboard.
///
/// ```ignore
/// k.serve(purebin_run::keep(Box::new([check, tests.reader()])));
/// ```
pub fn keep(nodes: Box<[&'static dyn Node]>) -> impl Future<Output = Result<(), Failure>> + 'static {
    graph::graph();
    Kept { nodes, kept: false }
}

/// `run`'s exit code, once known: `Ok(())`, its failure, or
/// [`Failure::BEHIND_FAILURE`] once it's behind a failure (it never
/// executed). The module's docs.
pub async fn wait(run: &'static Run) -> Result<(), Failure> {
    first_failure(&[run]).await
}

/// `Ok(())` once every one of `runs` is; else the first failure in
/// order, known once every code is: the same inputs give the same code,
/// whichever failed first, and the runs after a failure finish too
/// (reported, cached); those behind it are known at once (105). One wait
/// for them all: they're goals together, evaluated side by side, and
/// their codes are read at once, so none is from before a change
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
///
/// It borrows `runs`, so it's awaited where they are. A future kept for
/// later (returned, or served) owns them:
///
/// ```ignore
/// let runs = [build, test];
/// async move { purebin_run::first_failure(&runs).await }
/// ```
///
/// A failure behind another is about its run
/// ([`Failure::behind`](purebin_machine::Failure::behind)): the kernel's
/// report names what failed if it exits with it.
pub async fn first_failure(runs: &[&'static Run]) -> Result<(), Failure> {
    until(runs.iter().map(|&r| r as &'static dyn Node).collect()).await;
    for &run in runs {
        // Settled, so it ended or is behind a failure: only a startup's
        // run, held where it stopped, has no status, and harnesses can't
        // get one (`Tool::startup`).
        run.status().expect("first_failure: a run without a status")?;
    }
    Ok(())
}

/// A status as a harness prints it: "ok", the failure ("exit 3"), or
/// "unknown" while it isn't settled (`shown(run.status())`).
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
/// needs failed, as a run behind a failure gets 105. [`until`] over it,
/// then its tree, all of it here ([`Tree::whole`]), so what comes after
/// reads it without waiting; a part of it is a variable of its own
/// ([`fs::at`](purebin_posix::fs::at)). Reading it here is a use
/// ([`Var::used`]), so a later boot has it too, which a harness that reads
/// a run's `output().tree()` itself can't count on.
///
/// ```ignore
/// async move {
///     let tree = purebin_run::tree(map.reader()).await?;
///     println!("{} files", tree.files().len());
///     Ok(())
/// }
/// ```
pub fn tree(var: &'static dyn Var) -> impl Future<Output = Result<Tree, Failure>> + 'static {
    graph::graph();
    async move {
        loop {
            until(Box::new([var as &'static dyn Node])).await;
            if !var.ready() {
                break;
            }
            let tree = var.tree();
            let of = MadeOf::now(&tree);
            match poll_fn(|_| tree.whole()).await {
                Ok(()) => {
                    var.used(&tree, b"", Use::Contents);
                    return Ok(tree);
                }
                Err(Lost) if MadeOf::now(&var.tree()) != of => {} // another by now
                Err(Lost) => break,
            }
        }
        Err(Failure::behind(Box::leak(Box::new(Behind(var)))))
    }
}

/// A node behind a failure, as a failure's cause: what it's behind.
struct Behind(&'static dyn Node);

impl purebin_machine::exit::Cause for Behind {
    fn why(&'static self, each: &mut dyn FnMut(fmt::Arguments<'_>)) {
        failed_behind(self.0, each);
    }
}

/// Tells `each` where the failures `node` is behind start
/// ([`Node::why_failed`]).
pub(crate) fn failed_behind(node: &'static dyn Node, each: &mut dyn FnMut(fmt::Arguments<'_>)) {
    let mut list = purebin_graph::List::new();
    purebin_graph::walk(&[node], &mut list);
    purebin_graph::failures(&list, each);
}

/// The nodes a wait waits for, goals while it's pending.
struct Until {
    nodes: Box<[&'static dyn Node]>,
    /// While `nodes` are goals (from the first poll until the answer):
    /// how many steps had moved nothing when they became goals
    /// ([`graph::still_steps`]).
    asked: Option<u64>,
}

impl Future for Until {
    type Output = ();
    /// The first poll makes the nodes goals, and wakes the future: the
    /// kernel goes on to step. A later one is ready once a step taken
    /// since moved nothing and each node is ready
    /// or has failed; the nodes are no goals then. The kernel polls its
    /// pending goals at each round of its idle work, after the
    /// evaluator's step.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let Some(asked) = this.asked else {
            for &n in this.nodes.iter() {
                graph::graph().goal(n);
            }
            this.asked = Some(graph::still_steps());
            cx.waker().wake_by_ref();
            return Poll::Pending;
        };
        if graph::still_steps() == asked {
            return Poll::Pending;
        }
        if this.nodes.iter().all(|n| n.ready() || n.failed()) {
            this.drop_goals();
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl Until {
    fn drop_goals(&mut self) {
        for &n in self.nodes.iter() {
            graph::graph().drop_goal(n);
        }
        self.asked = None;
    }
}

/// The nodes [`keep`] keeps: goals from its first poll until it's dropped.
struct Kept {
    nodes: Box<[&'static dyn Node]>,
    kept: bool,
}

impl Future for Kept {
    type Output = Result<(), Failure>;
    /// The first poll makes the nodes goals and wakes the future, so the
    /// kernel goes on to step; it's never ready.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if !this.kept {
            for &n in this.nodes.iter() {
                graph::graph().goal(n);
            }
            this.kept = true;
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.kept {
            for &n in self.nodes.iter() {
                graph::graph().drop_goal(n);
            }
        }
    }
}

/// A wait dropped while pending: what it waited for is no goal any more.
impl Drop for Until {
    fn drop(&mut self) {
        if self.asked.is_some() {
            self.drop_goals();
        }
    }
}
