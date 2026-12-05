//! The graph a purebin kernel evaluates, and its scheduler's step: what
//! nodes are ([`Node`], [`Step`]), values with an exit code
//! ([`ExitCode`], merged with [`Merge`] and [`FirstFailure`]), the nodes
//! the goals need ([`walk`]), one step of evaluation ([`step`]), and the
//! goals with the scheduler's state between steps ([`Evaluator`]). No
//! processes, no memory management: `purebin-posix` keeps an
//! [`Evaluator`] as a subsystem of the machine (`purebin_posix::graph`), which
//! steps it when no thread can run; the machine itself doesn't know it.
//! A process isn't a node: the graph and processes meet only at the
//! kernel's exit code, which a process gives or a graph evaluated
//! (`purebin_posix::evaluate`), or several one after another
//! (`purebin_machine::exit_code::phases`). Tested on the host:
//! `cargo test -p purebin-graph`.
//!
//! The model is a lazy language's. *Leaves* change only from outside (a
//! harness's edits, the host, a fetch); *results* are functions of their
//! inputs (a tool's run, a map). **Evaluation pulls**: a goal (the
//! kernel's exit code, a served run, a library node that must stay
//! ready) needs what it mounts or waits for, and what no goal reaches
//! is never evaluated (an unused map doesn't run, an unmounted store path
//! isn't fetched: `programs/lazy`). **Changes only invalidate**: what
//! changes is a variable holding immutable trees, and a run is out of
//! date when a variable it read holds another tree *and* re-reading what
//! it saw finds a difference; checked on demand, as Salsa does with
//! revisions, not by marks pushed along reverse edges (that stays pull
//! based). **Early cutoff** comes from reads comparing contents: a result
//! recomputed to the same bytes changes nothing a consumer read.
//! **Effects stay at the edges**: a server, a program that prints, the
//! fetchers are goals or behind leaves, never values a run depends on; a
//! value's function is a tool's run, pure enough exactly when it's
//! cacheable.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// A node of the graph: a value (an output, a tool's run, a map's tree,
/// a checkout, a store path; see the [crate docs](crate)). Runs wait for
/// nodes before they execute (the values they mount); goals pull what
/// they need through them.
pub trait Node {
    /// Its value is there and up to date: a node needing it may advance. E.g. a repository's checkout
    /// once it is done (`purebin_git`).
    fn ready(&self) -> bool;
    /// What must be ready before it can advance (its inputs): each
    /// passed to `each`.
    fn inputs(&self, _each: &mut dyn FnMut(&'static dyn Node)) {}
    /// It's needed (a goal reaches it), its inputs are ready and it
    /// isn't: make progress (fetch, decide, run the producer), and say
    /// what happened ([`Step`]). Called again on each pass until it's
    /// ready.
    fn advance(&self) -> Step {
        Step::Waits
    }
    /// Why it won't become ready without a change of its inputs (a
    /// failure: a run's output after it failed), told to `report`; nothing
    /// if it will, or is. The kernel names these when it can't go on
    /// (its exit code 105, stopped behind a failure).
    fn failed(&self, _report: &mut dyn FnMut(core::fmt::Arguments)) {}
}

/// What a node's [`advance`](Node::advance) did.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    /// Something changed (a run started or ended, a decision, a result):
    /// the scheduler looks at the graph again.
    Moved,
    /// It moved, and nothing another node sees changed: it isn't ready,
    /// before or after, and needs no node it didn't list before except
    /// new ones (a run asking the action cache again, its lookup going
    /// on). The step goes on past it (the new nodes are walked in the
    /// next one): what a step does doesn't grow with the graph per move.
    MovedQuietly,
    /// It moved, and lists no node it didn't before (a run answered from
    /// the action cache: ready now, no longer waiting for its lookup):
    /// what the walk listed still holds, so the step goes on past it,
    /// asking anew what's ready (a node after it may be now). Hits come
    /// in batches: one walk takes them all.
    Settled,
    /// Nothing to do now: it waits for a thread (a run's execution) or
    /// another node.
    Waits,
    /// Nothing to do now: it waits for something outside the kernel (the
    /// network, a DNS answer, the host), so the kernel stays up while
    /// nothing else moves instead of reporting a deadlock.
    WaitsOutside,
}

/// A node with an exit code: its status is known once it's done (a
/// tool's run once it has its result, a merge of several). The kernel's
/// exit code, evaluated (`purebin_posix::evaluate`).
pub trait ExitCode: Node {
    /// The code, once known.
    fn status(&self) -> Option<u32>;
}

/// The most sources one [`Merge`] or [`FirstFailure`] takes.
pub const MAX: usize = 32;

/// Up to [`MAX`] sources, as stored by [`Merge`] and [`FirstFailure`].
fn sources(codes: &[&'static dyn ExitCode], what: &str) -> [Option<&'static dyn ExitCode>; MAX] {
    assert!(!codes.is_empty() && codes.len() <= MAX, "{what}: 1 to {MAX} sources");
    let mut all = [None; MAX];
    for (slot, c) in all.iter_mut().zip(codes) {
        *slot = Some(*c);
    }
    all
}

/// Several sources' codes, merged once all are known: every one of them
/// is computed, the code is `merge` of theirs, in order.
pub struct Merge {
    codes: [Option<&'static dyn ExitCode>; MAX],
    merge: fn(&[u32]) -> u32,
}

impl Merge {
    pub fn new(codes: &[&'static dyn ExitCode], merge: fn(&[u32]) -> u32) -> Merge {
        Merge { codes: sources(codes, "graph::merge"), merge }
    }
}

impl Node for Merge {
    fn ready(&self) -> bool {
        self.codes.iter().flatten().all(|c| c.status().is_some())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in self.codes.iter().flatten() {
            each(*c);
        }
    }
}

impl ExitCode for Merge {
    fn status(&self) -> Option<u32> {
        let mut all = [0; MAX];
        let mut n = 0;
        for c in self.codes.iter().flatten() {
            all[n] = c.status()?;
            n += 1;
        }
        Some((self.merge)(&all[..n]))
    }
}

/// 0 once every source is 0; known as soon as one isn't, which is then
/// the code (the first such in order, of those known): what waits behind
/// a failure (a consumer of a failed run's output) never becomes known,
/// and needn't be.
pub struct FirstFailure {
    codes: [Option<&'static dyn ExitCode>; MAX],
}

impl FirstFailure {
    pub fn new(codes: &[&'static dyn ExitCode]) -> FirstFailure {
        FirstFailure { codes: sources(codes, "graph::first_failure") }
    }
}

impl Node for FirstFailure {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in self.codes.iter().flatten() {
            each(*c);
        }
    }
}

impl ExitCode for FirstFailure {
    fn status(&self) -> Option<u32> {
        let mut all_zero = true;
        for c in self.codes.iter().flatten() {
            match c.status() {
                Some(0) => {}
                Some(code) => return Some(code),
                None => all_zero = false,
            }
        }
        all_zero.then_some(0)
    }
}

/// Where [`walk`] puts the nodes it finds (a slice of them), with their
/// addresses as an index: a walk asks whether it has listed every node
/// it meets, and a map's runs are thousands.
#[derive(Default)]
pub struct List(Vec<&'static dyn Node>, BTreeSet<usize>);

impl List {
    /// Empty.
    pub const fn new() -> List {
        List(Vec::new(), BTreeSet::new())
    }
    fn clear(&mut self) {
        self.0.clear();
        self.1.clear();
    }
    /// Adds `node` at the end; its index.
    fn push(&mut self, node: &'static dyn Node) -> usize {
        self.0.push(node);
        self.1.insert(address(node));
        self.0.len() - 1
    }
    fn contains(&self, node: &'static dyn Node) -> bool {
        self.1.contains(&address(node))
    }
}

impl core::ops::Deref for List {
    type Target = [&'static dyn Node];
    fn deref(&self) -> &[&'static dyn Node] {
        &self.0
    }
}

fn address(node: &'static dyn Node) -> usize {
    node as *const dyn Node as *const () as usize
}

/// Puts into `list` every node `goals` reach, each once, inputs before
/// what needs them, from the goals in their order. A cycle ends where it
/// is met (the node already listed).
pub fn walk(goals: &[&'static dyn Node], list: &mut List) {
    list.clear();
    for g in goals {
        visit(*g, list);
    }
}

fn visit(node: &'static dyn Node, list: &mut List) {
    if list.contains(node) {
        return;
    }
    // Listed before its inputs (a cycle ends here), moved after them.
    let at = list.push(node);
    node.inputs(&mut |i| visit(i, list));
    list.0[at..].rotate_left(1);
}

/// True if every input of `node` is ready.
pub fn inputs_ready(node: &dyn Node) -> bool {
    let mut all = true;
    node.inputs(&mut |i| all &= i.ready());
    all
}

/// The pass of [`step`] (with an [`Evaluator`], from the walk before it) under way, if any: nothing changes a node's
/// readiness within it but an advance, which starts a new one. A node
/// whose [`ready`](Node::ready) asks its inputs (a run) may keep its
/// answer for the pass: a graph where nodes share inputs (a chain of
/// runs, each one's input made of the last one's and its output) is then
/// asked about each node once per pass, not once per path to it.
pub fn pass() -> Option<u64> {
    use core::sync::atomic::Ordering::Relaxed;
    (PASS_DEPTH.load(Relaxed) > 0).then(|| PASS.load(Relaxed))
}

/// The current pass (see [`pass`]); bumped at each pass's start and
/// after each advance.
static PASS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// How many [`step`]s are under way (one inside another's advance too).
static PASS_DEPTH: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// A pass of [`step`], under way while it lives.
struct Pass;

impl Pass {
    fn begin() -> Pass {
        use core::sync::atomic::Ordering::Relaxed;
        PASS.fetch_add(1, Relaxed);
        PASS_DEPTH.fetch_add(1, Relaxed);
        Pass
    }
    /// A node advanced: what was ready may not be, and the other way.
    fn advanced() {
        PASS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        use core::sync::atomic::Ordering::Relaxed;
        PASS_DEPTH.fetch_sub(1, Relaxed);
        PASS.fetch_add(1, Relaxed);
    }
}

/// One step over `needed` (from [`walk`], inputs first): the first node
/// that isn't ready while its inputs are and makes progress is advanced,
/// and the step ends there, so what it did (a run stored, a tree
/// published) is there for the next decision; one that moved quietly
/// ([`Step::MovedQuietly`]) or settled ([`Step::Settled`]) doesn't end
/// it. [`Step::Moved`] if one moved; else [`Step::WaitsOutside`] if one waits for the outside, else
/// [`Step::Waits`].
pub fn step(needed: &[&'static dyn Node]) -> Step {
    let _pass = Pass::begin();
    step_in_pass(needed)
}

/// [`step`] in the pass under way (the walk's that listed `needed`: what
/// it learned of readiness holds until the first advance).
fn step_in_pass(needed: &[&'static dyn Node]) -> Step {
    let mut outside = false;
    let mut moved = false;
    for node in needed {
        if node.ready() || !inputs_ready(*node) {
            continue;
        }
        Pass::advanced();
        let step = node.advance();
        Pass::advanced();
        match step {
            Step::Moved => return Step::Moved,
            Step::MovedQuietly | Step::Settled => moved = true,
            Step::Waits => {}
            Step::WaitsOutside => outside = true,
        }
    }
    if moved {
        Step::Moved
    } else if outside {
        Step::WaitsOutside
    } else {
        Step::Waits
    }
}

/// Tells `each` why each of `needed` failed ([`Node::failed`]): what keeps
/// the goals from being reached.
pub fn failures(needed: &[&'static dyn Node], each: &mut dyn FnMut(core::fmt::Arguments)) {
    for node in needed {
        node.failed(each);
    }
}

/// The goals and the scheduler's state between steps: the nodes kept
/// ready, the list of the nodes they need (reused: a step allocates
/// nothing once it has grown), and whether the last step that moved
/// nothing waits for the outside. posix keeps the kernel's, a subsystem
/// (`purebin_posix::graph`).
pub struct Evaluator {
    goals: core::cell::RefCell<Vec<&'static dyn Node>>,
    /// Out of it during a pass: a node advancing may make a goal or walk
    /// again (with a list of its own).
    needed: core::cell::Cell<List>,
    waits_outside: core::cell::Cell<bool>,
}

impl Evaluator {
    /// No goals.
    pub const fn new() -> Evaluator {
        Evaluator { goals: core::cell::RefCell::new(Vec::new()), needed: core::cell::Cell::new(List::new()), waits_outside: core::cell::Cell::new(false) }
    }

    /// Makes `node` a goal: it's kept ready.
    pub fn goal(&self, node: &'static dyn Node) {
        self.goals.borrow_mut().push(node);
    }

    /// The nodes the goals need, into the reused list (like [`walk`]; a
    /// goal made meanwhile is walked too); `f` with them; the list kept for
    /// the next pass. One pass ([`pass`]) from the walk on: a node whose
    /// inputs depend on readiness (a map's on its runs' outcomes) asks
    /// each node once, and the step finds those answers kept.
    fn with_needed<R>(&self, f: impl FnOnce(&[&'static dyn Node]) -> R) -> R {
        let _pass = Pass::begin();
        let mut list = self.needed.take();
        list.clear();
        let mut i = 0;
        while let Some(g) = self.goals.borrow().get(i).copied() {
            visit(g, &mut list);
            i += 1;
        }
        let r = f(&list);
        self.needed.set(list);
        r
    }

    /// One step of the scheduler over what the goals need ([`step`]);
    /// remembers whether a step that moved nothing waits for the outside
    /// ([`waits_outside`](Evaluator::waits_outside)).
    pub fn step(&self) -> Step {
        let step = self.with_needed(step_in_pass);
        if step != Step::Moved {
            self.waits_outside.set(step == Step::WaitsOutside);
        }
        step
    }

    /// True if, in the last step that moved nothing, a needed node waited
    /// for the outside ([`Step::WaitsOutside`]): the kernel stays up.
    pub fn waits_outside(&self) -> bool {
        self.waits_outside.get()
    }

    /// Tells `each` why each node the goals need failed ([`failures`]).
    pub fn failures(&self, each: &mut dyn FnMut(core::fmt::Arguments)) {
        self.with_needed(|needed| failures(needed, each))
    }
}

#[cfg(test)]
mod tests;
