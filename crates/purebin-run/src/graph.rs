//! The graph a kernel evaluates, glued to the machine (its types, `Node`,
//! `Step`, `ExitCode`, are `purebin_graph`'s, named there): one evaluator
//! per kernel, stepped by the futures that wait for its nodes
//! ([`wait`](crate::wait)).
//!
//! ```ignore
//! purebin_run::wait(tool.run(&[], &[src.into()]))  // returned by setup: a run's code
//! purebin_run::wait(purebin_run::graph::first_failure(&[a, b]))   // 0 once both are
//! async move { purebin_run::wait(a).await }        // the harness's steps
//! ```
//!
//! The machine knows none of this: it polls the futures it was given
//! while no thread can run, and a pending wait takes a step. The
//! evaluator is a [`Subsystem`] only for the kernel's decision to go on:
//! whether a node waits for the outside ([`Subsystem::keeps_alive`]: it
//! said [`Step::WaitsOutside`]), and what failed when it can't
//! ([`Subsystem::failed`]: the nodes behind a failure, exit code 105).

use alloc::boxed::Box;
use core::cell::Cell;
use core::fmt;

use purebin_graph::{Evaluator, ExitCode, FirstFailure, Node, Step};
use purebin_machine::{Subsystem, clock, cores, subsystem};

/// The kernel's evaluator: the goals, and the scheduler's state between
/// steps; and how many waits are pending, which step it.
struct Graph(Evaluator, Cell<usize>);

/// One step of the scheduler over what the goals need: the first needed
/// node that isn't ready while its inputs are and makes progress (a run
/// executes or is answered from the cache, a fetch starts). True if it
/// moved, or was cut short: a step over a big graph is cut after
/// [`SLICE_NS`] and goes on at the next call ([`Evaluator::step_for`]), so
/// the kernel polls its devices meanwhile. A pending [`wait`](crate::wait)
/// takes it, each time the kernel polls it.
pub(crate) fn step() -> bool {
    // From the first node asked: the walk before it isn't cut. The yield
    // to a waiting core counts from the last node that moved: a run
    // started takes about that long, and the step goes on to start the
    // runs after it (another goal's, beside a map's).
    let first = Cell::new(None);
    let moved = Cell::new(None);
    let step = graph().step_for(subsystem::changes(), &|went_on| {
        let now = clock::uptime_ns();
        let start = first.get().unwrap_or(now);
        first.set(Some(start));
        if went_on {
            moved.set(Some(now));
        }
        let since_move = now - moved.get().unwrap_or(start);
        now - start >= SLICE_NS || (since_move >= YIELD_NS && cores::contended())
    });
    !matches!(step, Some(Step::Waits | Step::WaitsOutside))
}

impl Subsystem for Graph {
    /// A needed node waits for something outside (the last step that
    /// moved nothing): a download waiting for DNS, a store path fetched.
    /// Only while a wait is pending: the waits step the evaluator, so
    /// with none, that step's answer is about goals gone.
    fn keeps_alive(&self) -> bool {
        self.1.get() > 0 && self.0.waits_outside()
    }
    /// Why each node the goals need failed, where a failure starts
    /// ([`Node::why_failed`]).
    fn failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        self.0.failures(report);
    }
}

const _: () =
    assert!(purebin_graph::BEHIND_FAILURE == purebin_machine::thread::EXIT_BEHIND_FAILURE);

/// The longest (ns) one call of the scheduler takes, past the node it is
/// at. The kernel acts in batches of calls while no thread can run, and
/// polls devices between batches; the calls must be short for that to
/// happen on time: a step asking hundreds of runs can take far longer than
/// a batch, and the network falls behind.
const SLICE_NS: u64 = 2_000_000;

/// How long (ns) one call of the scheduler goes on, past the node it is
/// at or the last that moved, before it stops for another core waiting
/// for the kernel lock. With several programs running, one nearly always
/// waits: stopping at once, a call would rarely get past the walk to the
/// run it could start, and the next call comes only after the idle pause.
/// Starting a run takes about this long.
const YIELD_NS: u64 = 500_000;

struct Slot(Cell<Option<&'static Graph>>);

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Slot {}

static GRAPH: Slot = Slot(Cell::new(None));

/// The kernel's evaluator, made and registered in setup with the first
/// tool or node of the graph made there ([`Tool::new`](crate::Tool::new),
/// [`first_failure`], [`goal`], [`wait`](crate::wait)): a wait in the
/// `async` block setup returns is made after setup.
pub(crate) fn graph() -> &'static Evaluator {
    if let Some(g) = GRAPH.0.get() {
        return &g.0;
    }
    assert!(
        subsystem::setting_up().is_none(),
        "the graph's first node is made in setup, not in a process's"
    );
    let g: &'static Graph = Box::leak(Box::new(Graph(Evaluator::new(), Cell::new(0))));
    purebin_machine::register_subsystem(g);
    GRAPH.0.set(Some(g));
    &g.0
}

/// Makes `code` the goal of a pending [`wait`](crate::wait), or drops
/// it as one (`pending` false): the waits pending step the evaluator.
pub(crate) fn wait_goal(code: &'static dyn ExitCode, pending: bool) {
    let g = GRAPH.0.get().expect("a wait makes the graph");
    if pending {
        g.0.goal(code);
        g.1.set(g.1.get() + 1);
    } else {
        g.0.drop_goal(code);
        g.1.set(g.1.get() - 1);
    }
}

/// Makes `node` a goal for good: it's kept ready whatever the waits need.
/// For library nodes only: a node that serves what isn't a node, which no
/// wait can reach (the downloads, asked for files by the mirror, a
/// subsystem, and through `Downloads::file`). A service nodes use is their
/// input instead, while they need it (git, of each checkout). Harnesses
/// name what they need with [`wait`](crate::wait) (returned by setup,
/// `k.serve`).
#[doc(hidden)]
pub fn goal(node: &'static dyn Node) {
    graph().goal(node);
}

/// Tells `each` every node the kernel's goals need, inputs first: what a
/// dashboard shows. Nothing before the first goal. Look at them in
/// [`in_pass`].
pub fn needed(each: &mut dyn FnMut(&'static dyn Node)) {
    if let Some(g) = GRAPH.0.get() {
        g.0.needed(each);
    }
}

/// `f`, which asks nodes and advances none, in a graph pass
/// ([`purebin_graph::in_pass`]): each node answers once, as in a step.
/// Outside a pass nothing is kept, and a run asks again through all its
/// inputs each time: a dashboard asking 53 runs that mount a map's tree
/// asked the map's 1633 runs 53 times (3.5 s).
pub fn in_pass<R>(f: impl FnOnce() -> R) -> R {
    purebin_graph::in_pass(subsystem::changes(), f)
}

/// 0 once every one of `codes` is 0; known as soon as one isn't, which
/// is then the code (the first such in order, of those known): what is
/// behind a failure (a consumer of a failed run's output) is known as
/// [`EXIT_BEHIND_FAILURE`](purebin_machine::thread::EXIT_BEHIND_FAILURE)
/// ([`purebin_graph::FirstFailure`]).
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    graph();
    Box::leak(Box::new(FirstFailure::new(codes)))
}

/// [`first_failure`] of `codes`, a step named `name` made of them: a
/// dashboard shows them as one group ([`Node::group`]), as a map's runs.
pub fn group(name: &'static str, codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    graph();
    Box::leak(Box::new(FirstFailure::named(name, codes)))
}
