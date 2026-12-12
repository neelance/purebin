//! The graph a kernel evaluates, glued to the machine (its types, `Node`,
//! `Step`, `ExitCode`, are `purebin_graph`'s, named there): one evaluator per kernel, a
//! [`Subsystem`] that takes the scheduler's step whenever the kernel is
//! idle, and a graph's code as the kernel's exit code ([`evaluate`]).
//!
//! ```ignore
//! k.exit_code(purebin_run::evaluate(tool.run(&[], &[src.into()])));  // a run's code
//! k.exit_code(purebin_run::evaluate(purebin_run::graph::first_failure(&[a, b])));   // 0 once both are
//! k.exit_code(purebin_run::task(async move { purebin_run::wait(a).await }));         // the harness's steps
//! ```
//!
//! The machine knows none of this: it asks its subsystems to act while
//! no thread can run ([`Subsystem::idle`]: one step), whether one waits
//! for the outside ([`Subsystem::keeps_alive`]: a node said
//! [`Step::WaitsOutside`]), and what failed when it can't go on
//! ([`Subsystem::failed`]: the nodes behind a failure, exit code 105).

use alloc::boxed::Box;
use core::cell::Cell;
use core::fmt;

use purebin_graph::{Evaluator, ExitCode, FirstFailure, Node, Step};
use purebin_machine::{Job, Subsystem, clock, cores, subsystem};

/// The kernel's evaluator: the goals, and the scheduler's state between
/// steps.
pub(crate) struct Graph(Evaluator);

impl Subsystem for Graph {
    /// One step of the scheduler: the first needed node that isn't ready
    /// while its inputs are and makes progress (a run executes or is
    /// answered from the cache, a fetch starts). A step over a big graph is
    /// cut after [`SLICE_NS`] and goes on at the next call
    /// ([`Evaluator::step_for`]), so the kernel polls its devices meanwhile.
    fn idle(&self) -> bool {
        // From the first node asked: the walk before it isn't cut. The
        // yield to a waiting core counts from the last node that moved: a
        // run started takes about that long, and the step goes on to start
        // the runs after it (another goal's, beside a map's).
        let first = Cell::new(None);
        let moved = Cell::new(None);
        let step = self.0.step_for(subsystem::changes(), &|went_on| {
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
    /// A needed node waits for something outside (the last step that
    /// moved nothing): a download waiting for DNS, a store path fetched.
    fn keeps_alive(&self) -> bool {
        self.0.waits_outside()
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

/// The kernel's evaluator, made and registered (in setup) the first time
/// something is evaluated, made a goal or a task.
pub(crate) fn graph() -> &'static Graph {
    if let Some(g) = GRAPH.0.get() {
        return g;
    }
    assert!(
        subsystem::setting_up().is_none(),
        "the graph's first goal is made in setup, not in a process's"
    );
    let g: &'static Graph = Box::leak(Box::new(Graph(Evaluator::new())));
    purebin_machine::register_subsystem(g);
    GRAPH.0.set(Some(g));
    g
}

/// Makes `node` a goal: it's kept ready whatever the exit code needs.
/// For library nodes that must stay ready on their own: the downloads
/// and git, which serve whoever asks. Harnesses name their goals with
/// [`evaluate`] (`k.exit_code`, `k.serve`).
pub fn goal(node: &'static dyn Node) {
    graph().0.goal(node);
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

/// A graph as a job ([`evaluate`]).
pub struct Evaluated(&'static dyn ExitCode);

impl Job for Evaluated {
    fn begin(&self) {
        goal(self.0);
    }
    /// In a pass ([`purebin_graph::in_pass`]), the last step's when nothing
    /// changed since: a map's status asks each of its runs, several times,
    /// and the kernel asks after every step that moved nothing.
    fn status(&self) -> Option<u32> {
        in_pass(|| purebin_graph::status_of(self.0))
    }
}

/// `code`, a node of the graph (a tool's run, [`first_failure`] of
/// several, a [`task`](crate::task())), as a job for `k.exit_code` or
/// `k.serve`. The evaluator computes it once it's begun.
pub fn evaluate(code: &'static dyn ExitCode) -> &'static Evaluated {
    graph();
    Box::leak(Box::new(Evaluated(code)))
}

/// 0 once every one of `codes` is 0; known as soon as one isn't, which
/// is then the code (the first such in order, of those known): what is
/// behind a failure (a consumer of a failed run's output) is known as
/// [`EXIT_BEHIND_FAILURE`](purebin_machine::thread::EXIT_BEHIND_FAILURE)
/// ([`purebin_graph::FirstFailure`]).
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    Box::leak(Box::new(FirstFailure::new(codes)))
}

/// [`first_failure`] of `codes`, a step named `name` made of them: a
/// dashboard shows them as one group ([`Node::group`]), as a map's runs.
pub fn group(name: &'static str, codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    Box::leak(Box::new(FirstFailure::named(name, codes)))
}
