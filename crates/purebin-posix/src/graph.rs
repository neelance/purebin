//! The graph a kernel evaluates, glued to the machine (its types, `Node`,
//! `Step`, `ExitCode`, are `purebin_graph`'s, named there): one evaluator per kernel, a
//! [`Subsystem`] that takes the scheduler's step whenever the kernel is
//! idle, and a graph's code as the kernel's exit code ([`evaluate`]).
//!
//! ```ignore
//! k.exit_code(purebin_posix::evaluate(tool.run(&[], &[src.into()])));  // a run's code
//! k.exit_code(purebin_posix::evaluate(purebin_posix::graph::first_failure(&[a, b])));   // 0 once both are
//! ```
//!
//! The machine knows none of this: it asks its subsystems to act while
//! no thread can run ([`Subsystem::idle`]: one step), whether one waits
//! for the outside ([`Subsystem::keeps_alive`]: a node said
//! [`Step::WaitsOutside`]), and what failed when it can't go on
//! ([`Subsystem::failed`]: the nodes behind a failure, exit code 105).

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin_graph::{Evaluator, ExitCode, FirstFailure, Merge, Node, NodeList, Step};
use purebin_machine::{Job, Subsystem};

/// The evaluator's lists, on the heap, with the nodes' addresses as an
/// index: a step walks the graph again, a run's nodes are thousands (a
/// map's runs).
#[derive(Default)]
struct List(Vec<&'static dyn Node>, BTreeSet<usize>);

fn address(node: &'static dyn Node) -> usize {
    node as *const dyn Node as *const () as usize
}

impl NodeList for List {
    fn clear(&mut self) {
        self.0.clear();
        self.1.clear();
    }
    fn push(&mut self, node: &'static dyn Node) -> usize {
        self.0.push(node);
        self.1.insert(address(node));
        self.0.len() - 1
    }
    fn as_mut_slice(&mut self) -> &mut [&'static dyn Node] {
        &mut self.0
    }
    fn contains(&mut self, node: &'static dyn Node) -> bool {
        self.1.contains(&address(node))
    }
}

/// The kernel's evaluator: the goals, and the scheduler's state between
/// steps.
struct Graph(Evaluator<List>);

impl Subsystem for Graph {
    /// One step of the scheduler: the first needed node that isn't ready
    /// while its inputs are and makes progress (a run executes or is
    /// answered from the cache, a fetch starts).
    fn idle(&self) -> bool {
        self.0.step() == Step::Moved
    }
    /// A needed node waits for something outside (the last step that
    /// moved nothing): a download waiting for DNS, a store path fetched.
    fn keeps_alive(&self) -> bool {
        self.0.waits_outside()
    }
    /// Why each node the goals need failed ([`Node::failed`]).
    fn failed(&self, report: &mut dyn FnMut(core::fmt::Arguments)) {
        self.0.failures(report);
    }
}

struct Slot(Cell<Option<&'static Graph>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Slot {}

static GRAPH: Slot = Slot(Cell::new(None));

/// The kernel's evaluator, made and registered (in setup) the first time
/// something is evaluated or made a goal.
fn graph() -> &'static Graph {
    if let Some(g) = GRAPH.0.get() {
        return g;
    }
    assert!(purebin_machine::subsystem::setting_up().is_none(), "the graph's first goal is made in setup, not in a process's");
    let g: &'static Graph = Box::leak(Box::new(Graph(Evaluator::new(List::default(), List::default()))));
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

/// A graph as a job ([`evaluate`]).
pub struct Evaluated(&'static dyn ExitCode);

/// Its node becomes a goal: the evaluator computes it. Its code is the
/// node's.
impl Job for Evaluated {
    fn begin(&self) {
        goal(self.0);
    }
    fn status(&self) -> Option<u32> {
        self.0.status()
    }
}

/// `code`, a node of the graph (a tool's run, a timeline's, [`merge`] or
/// [`first_failure`] of several), as a job
/// (`k.exit_code`, `k.serve`, `purebin_machine::exit_code::phases`): the evaluator
/// computes it once it's begun.
pub fn evaluate(code: &'static dyn ExitCode) -> &'static Evaluated {
    graph();
    Box::leak(Box::new(Evaluated(code)))
}

/// Every one of `codes` is computed; the code is `merge` of theirs, in
/// order ([`purebin_graph::Merge`]).
pub fn merge(codes: &[&'static dyn ExitCode], merge: fn(&[u32]) -> u32) -> &'static dyn ExitCode {
    Box::leak(Box::new(Merge::new(codes, merge)))
}

/// 0 once every one of `codes` is 0; known as soon as one isn't, which
/// is then the code (the first such in order, of those known): what
/// waits behind a failure (a consumer of a failed run's output) never
/// becomes known, and needn't be ([`purebin_graph::FirstFailure`]).
pub fn first_failure(codes: &[&'static dyn ExitCode]) -> &'static dyn ExitCode {
    Box::leak(Box::new(FirstFailure::new(codes)))
}
