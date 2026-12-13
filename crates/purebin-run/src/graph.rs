//! The graph a kernel evaluates, glued to the machine (its types, `Node`,
//! `Step`, `ExitCode`, are `purebin_graph`'s, named there): one evaluator
//! per kernel, a [`Subsystem`] that takes a step whenever the kernel is
//! idle, over the nodes the futures that wait for them make goals
//! ([`wait`](crate::wait)) and what they need.
//!
//! ```ignore
//! purebin_run::wait(tool.mount("/src", src).run(&[])) // returned by setup: a run's code
//! purebin_run::wait(purebin_run::graph::first_failure(&[a, b]))   // 0 once both are
//! async move { purebin_run::wait(a).await }        // the harness's steps
//! ```
//!
//! The machine knows none of this: while no thread can run, it asks its
//! subsystems to act ([`Subsystem::idle`]: the evaluator's step) and polls
//! the futures it was given (a wait answers once a step moved nothing).
//! The kernel's decision to go on asks the evaluator too: whether a node
//! waits for the outside ([`Subsystem::keeps_alive`]: the last step that
//! moved nothing found one that said [`Step::WaitsOutside`]), and what
//! failed when it can't ([`Subsystem::failed`]: the nodes behind a
//! failure, exit code 105). The step is the only one, taken whatever the
//! goals are, so that answer is always about the goals there are.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::fmt;

use purebin_graph::{Evaluator, ExitCode, FirstFailure, Node, Step};
use purebin_machine::{KernelLocked, Subsystem, clock, cores, subsystem};

/// The kernel's evaluator: the goals, and the scheduler's state between
/// steps; how many steps moved nothing, which a wait counts; and what
/// failed behind the last wait that answered
/// [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE) ([`behind`]).
struct Graph(Evaluator, Cell<u64>, RefCell<Vec<String>>);

/// One step of the scheduler over what the goals need: the first needed
/// node that isn't ready while its inputs are and makes progress (a run
/// executes or is answered from the cache, a fetch starts). True if it
/// moved, or was cut short: a step over a big graph is cut after
/// [`SLICE_NS`] and goes on at the next call ([`Evaluator::step_for`]), so
/// the kernel polls its devices meanwhile. The graph's
/// [`Subsystem::idle`] takes it.
fn step() -> bool {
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
    /// A step ([`step`]): it acted if it moved or was cut short.
    fn idle(&self) -> bool {
        let moved = step();
        if !moved {
            self.1.set(self.1.get() + 1);
        }
        moved
    }
    /// A needed node waits for something outside (the last step that
    /// moved nothing): a download waiting for DNS, a store path fetched.
    fn keeps_alive(&self) -> bool {
        self.0.waits_outside()
    }
    /// Why each node the goals need failed, where a failure starts
    /// ([`Node::why_failed`]), and what failed behind the last wait that
    /// answered with a failure ([`behind`]).
    fn failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        self.0.failures(report);
        for why in self.2.borrow().iter() {
            report(format_args!("{why}"));
        }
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

static GRAPH: KernelLocked<Cell<Option<&'static Graph>>> = KernelLocked::new(Cell::new(None));

/// The kernel's evaluator, made and registered in setup with the first
/// tool or node of the graph made there ([`Tool::new`](crate::Tool::new),
/// [`first_failure`], [`goal`], [`wait`](crate::wait)): a wait in the
/// `async` block setup returns is made after setup.
pub(crate) fn graph() -> &'static Evaluator {
    if let Some(g) = GRAPH.get() {
        return &g.0;
    }
    assert!(
        subsystem::setting_up().is_none(),
        "the graph's first node is made in setup, not in a process's"
    );
    let g: &'static Graph = Box::leak(Box::new(Graph(
        Evaluator::new(),
        Cell::new(0),
        RefCell::default(),
    )));
    purebin_machine::register_subsystem(g);
    GRAPH.set(Some(g));
    &g.0
}

/// `code`, a wait's node, is known as behind a failure: keeps why, for
/// the kernel's report if it exits with that code. The wait's answer
/// ends its goal, so the goals no longer reach what failed by then.
pub(crate) fn behind(code: &'static dyn Node) {
    let Some(g) = GRAPH.get() else {
        return;
    };
    let mut list = purebin_graph::List::new();
    purebin_graph::walk(&[code], &mut list);
    let mut why = Vec::new();
    purebin_graph::failures(&list, &mut |line| why.push(alloc::format!("{line}")));
    *g.2.borrow_mut() = why;
}

/// How many steps moved nothing so far: a [`wait`](crate::wait) answers
/// after one taken since it asked.
pub(crate) fn still_steps() -> u64 {
    GRAPH.get().map_or(0, |g| g.1.get())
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
    if let Some(g) = GRAPH.get() {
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

/// 0 once every one of `codes` is 0; else the first one's code, in order,
/// that isn't, known once it is and every one before it is known (so the
/// same inputs give the same code, whichever failed first): what is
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
