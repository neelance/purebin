//! The graph a purebin kernel evaluates, and its scheduler's step: what
//! nodes are ([`Node`], [`Step`]), values with an exit code
//! ([`ExitCode`], merged with [`Merge`] and [`FirstFailure`]), the nodes
//! the goals need ([`walk`]), and one step of evaluation ([`step`]). No
//! processes, no memory management: the machine (`purebin-machine`) keeps the goals
//! and the list [`walk`] fills, and calls [`step`] when no thread can run.
//! A process isn't a node: the graph and processes meet only at the
//! kernel's exit code, which a process gives or a graph evaluated
//! (`purebin::evaluate`), or several one after another
//! (`purebin::exit_code::phases`). Tested on the host:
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
/// exit code, evaluated (`purebin::evaluate`).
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
        Merge { codes: sources(codes, "exit_code::merge"), merge }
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
        FirstFailure { codes: sources(codes, "exit_code::first_failure") }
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

/// Where [`walk`] puts the nodes it finds: the kernel's own table (no
/// heap: every kernel walks its graph), a `Vec` in tests.
pub trait NodeList {
    fn clear(&mut self);
    /// Adds `node` at the end; its index.
    fn push(&mut self, node: &'static dyn Node) -> usize;
    fn as_mut_slice(&mut self) -> &mut [&'static dyn Node];
}

/// Puts into `list` every node `goals` reach, each once, inputs before
/// what needs them, from the goals in their order. A cycle ends where it
/// is met (the node already listed).
pub fn walk(goals: &[&'static dyn Node], list: &mut impl NodeList) {
    list.clear();
    for g in goals {
        visit(*g, list);
    }
}

fn visit(node: &'static dyn Node, list: &mut impl NodeList) {
    if list.as_mut_slice().iter().any(|m| core::ptr::addr_eq(*m as *const dyn Node, node as *const dyn Node)) {
        return;
    }
    // Listed before its inputs (a cycle ends here), moved after them.
    let at = list.push(node);
    node.inputs(&mut |i| visit(i, list));
    list.as_mut_slice()[at..].rotate_left(1);
}

/// True if every input of `node` is ready.
pub fn inputs_ready(node: &dyn Node) -> bool {
    let mut all = true;
    node.inputs(&mut |i| all &= i.ready());
    all
}

/// One step over `needed` (from [`walk`], inputs first): the first node
/// that isn't ready while its inputs are and makes progress is advanced,
/// and the step ends there, so what it did (a run stored, a tree
/// published) is there for the next decision. [`Step::Moved`] if one
/// moved; else [`Step::WaitsOutside`] if one waits for the outside, else
/// [`Step::Waits`].
pub fn step(needed: &[&'static dyn Node]) -> Step {
    let mut outside = false;
    for node in needed {
        if node.ready() || !inputs_ready(*node) {
            continue;
        }
        match node.advance() {
            Step::Moved => return Step::Moved,
            Step::Waits => {}
            Step::WaitsOutside => outside = true,
        }
    }
    if outside { Step::WaitsOutside } else { Step::Waits }
}

/// Tells `each` why each of `needed` failed ([`Node::failed`]): what keeps
/// the goals from being reached.
pub fn failures(needed: &[&'static dyn Node], each: &mut dyn FnMut(core::fmt::Arguments)) {
    for node in needed {
        node.failed(each);
    }
}

#[cfg(test)]
mod tests;
