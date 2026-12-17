//! The graph a kernel evaluates, glued to the machine (its types, `Node`
//! and `Step`, are `purebin_graph`'s, named there): one evaluator
//! per kernel, a [`Subsystem`] that takes a step whenever the kernel is
//! idle, over the nodes the futures that wait for them make goals
//! ([`wait`](crate::wait())) and what they need.
//!
//! ```ignore
//! purebin_run::wait(tool.mount("/src", src).run(&[])) // returned by setup: a run's code
//! purebin_run::first_failure(&[a, b])                // 0 once both are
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
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::fmt;

use purebin_graph::{Evaluator, List, Node, Step, address, walk};
use purebin_machine::{KernelLocked, Subsystem, clock, cores, subsystem};

use crate::Run;

/// The kernel's evaluator and what its subsystem keeps beside it.
struct Graph {
    /// The goals, and the scheduler's state between steps.
    evaluator: Evaluator,
    /// How many steps moved nothing, which a wait counts.
    still: Cell<u64>,
    /// Runs whose aborted execution is retried, and when (ms since boot):
    /// the timer of their backoff ([`retry_at`]).
    retries: RefCell<Vec<(u64, &'static Run)>>,
    /// Runs whose outputs are made again ([`Run::make_again`]), each a goal.
    making_again: RefCell<Vec<&'static Run>>,
    /// The runs those need, by address: as of the last step.
    needed_again: RefCell<BTreeSet<usize>>,
}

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
    let step = graph().step_for(&|went_on| {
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
    /// Retries that came due first: each run asks again, a change from
    /// outside the graph as an edit is ([`subsystem::changed`]).
    fn idle(&self) -> bool {
        let now = crate::now_ms();
        let mut due = Vec::new();
        self.retries.borrow_mut().retain(|&(at, run)| {
            let keep = at > now;
            if !keep {
                due.push(run);
            }
            keep
        });
        if !due.is_empty() {
            due.iter().for_each(|run| run.retry());
            subsystem::changed();
        }
        self.look_at_making_again();
        let moved = step();
        if !moved {
            self.still.set(self.still.get() + 1);
        }
        moved
    }
    /// A needed node waits for something outside (the last step that
    /// moved nothing): a download waiting for DNS, a store path fetched.
    fn keeps_alive(&self) -> bool {
        self.evaluator.waits_outside()
    }
    /// Why each node the goals need failed, where a failure starts
    /// ([`Node::why_failed`]).
    fn failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        self.evaluator.failures(report);
    }
}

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
/// [`goal`], [`wait`](crate::wait())): a wait in the
/// `async` block setup returns is made after setup.
pub(crate) fn graph() -> &'static Evaluator {
    if let Some(g) = GRAPH.get() {
        return &g.evaluator;
    }
    assert!(
        subsystem::setting_up().is_none(),
        "the graph's first node is made in setup, not in a process's"
    );
    let g: &'static Graph = Box::leak(Box::new(Graph {
        evaluator: Evaluator::new(),
        still: Cell::new(0),
        retries: RefCell::default(),
        making_again: RefCell::default(),
        needed_again: RefCell::default(),
    }));
    purebin_machine::register_subsystem(g);
    // What nodes said holds until a change from outside too.
    purebin_graph::count_changes_with(subsystem::changes);
    GRAPH.set(Some(g));
    &g.evaluator
}

/// `run`, whose execution was aborted to be retried, asks again at
/// `due_ms` (ms since boot): the graph's subsystem checks at each round of
/// the kernel's idle work, at least every
/// `purebin_duty::IDLE_POLL_NS`. Meanwhile the run waits
/// for the outside, which keeps the kernel up while it's needed.
pub(crate) fn retry_at(due_ms: u64, run: &'static Run) {
    graph();
    let g = GRAPH.get().expect("the graph is made");
    g.retries.borrow_mut().push((due_ms, run));
}

impl Graph {
    /// Notes what the outputs made again need, and gives up those behind a
    /// failure. There are hardly ever any.
    fn look_at_making_again(&self) {
        if self.making_again.borrow().is_empty() {
            return;
        }
        let runs = self.making_again.borrow().clone();
        for run in &runs {
            if run.cannot_make_again() {
                run.give_up_making_again();
            }
        }
        let runs = self.making_again.borrow().clone();
        let goals: Vec<&'static dyn Node> =
            runs.iter().map(|r| r.making_again_node() as &'static dyn Node).collect();
        let mut list = List::new();
        walk(&goals, &mut list);
        *self.needed_again.borrow_mut() = list
            .iter()
            .map(|&n| address(n))
            .chain(runs.iter().map(|&r| address(r)))
            .collect();
    }
}

/// `run`'s output is to be made again: a goal until
/// [`no_longer_want_made_again`].
pub(crate) fn want_made_again(run: &'static Run) {
    graph().goal(run.making_again_node());
    let g = GRAPH.get().expect("the graph is made");
    g.making_again.borrow_mut().push(run);
}

pub(crate) fn no_longer_want_made_again(run: &'static Run) {
    graph().drop_goal(run.making_again_node());
    let g = GRAPH.get().expect("the graph is made");
    g.making_again.borrow_mut().retain(|r| !core::ptr::eq(*r, run));
    g.needed_again.borrow_mut().clear(); // noted anew at the next step
}

/// True if an output made again needs `run`.
pub(crate) fn needed_again(run: &Run) -> bool {
    let at = core::ptr::from_ref(run) as usize;
    GRAPH.get().is_some_and(|g| g.needed_again.borrow().contains(&at))
}

/// How many steps moved nothing so far: a [`wait`](crate::wait()) answers
/// after one taken since it asked.
pub(crate) fn still_steps() -> u64 {
    GRAPH.get().map_or(0, |g| g.still.get())
}

/// Makes `node` a goal for good: it's kept ready whatever the waits need.
/// For library nodes only: a node that serves what isn't a node, which no
/// wait can reach (the downloads, asked for files by the mirror, a
/// subsystem, and through `Downloads::file`). A service nodes use is their
/// input instead, while they need it (git, of each checkout). Harnesses
/// name what they need with [`wait`](crate::wait()) (returned by setup,
/// `k.serve`).
#[doc(hidden)]
pub fn goal(node: &'static dyn Node) {
    graph().goal(node);
}

/// Tells `each` every node the kernel's goals need, inputs first: what a
/// dashboard shows. Nothing before the first goal.
pub fn needed(each: &mut dyn FnMut(&'static dyn Node)) {
    if let Some(g) = GRAPH.get() {
        g.evaluator.needed(each);
    }
}
