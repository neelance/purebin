//! The graph a purebin kernel evaluates, and its scheduler's step: nodes
//! ([`Node`], [`Step`]), nodes with an exit code ([`ExitCode`], combined by
//! [`FirstFailure`]), the nodes the goals need ([`walk`]), and the goals
//! with the scheduler's state between its steps ([`Evaluator`]).
//!
//! There are no processes and no memory management here. `purebin-run`
//! keeps the kernel's [`Evaluator`] (`purebin_run::graph`), a subsystem
//! that steps it whenever the kernel is idle, and each pending wait for a
//! node (`purebin_run::wait`) makes it a goal; the machine only polls the
//! futures and asks its subsystems to act. A process isn't a node. The
//! graph and processes meet only in the futures the machine polls: a
//! process's status, a graph's (`purebin_run::wait`), or a harness's
//! steps (an `async` block, which may await both). Tested on the host
//! with `cargo test -p purebin-graph`.
//!
//! The model is a lazy language's. *Leaves* change only from outside: a
//! harness's edits, the host, a fetch. *Results* are functions of their
//! inputs: a tool's run, a map.
//!
//! - **Evaluation pulls.** A goal (what a pending wait waits for, a
//!   library node that must stay ready) needs what it mounts or waits for.
//!   What no goal reaches is never evaluated: an unused map doesn't run, an
//!   unmounted store path isn't fetched (`programs/lazy`).
//! - **Changes only invalidate.** What changes is a variable holding
//!   immutable trees. A run is out of date when a variable it read holds
//!   another tree *and* re-reading what it saw finds a difference. This is
//!   checked on demand, as Salsa does with revisions, not by marks pushed
//!   along reverse edges, so evaluation stays pull based.
//! - **Early cutoff** comes from reads comparing contents: a result
//!   recomputed to the same bytes changes nothing a consumer read.
//! - **Effects stay at the edges.** A server, a program that prints and the
//!   fetchers are goals or behind leaves, never values a run depends on. A
//!   value's function is a tool's run, pure enough exactly when it's
//!   cacheable.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::fmt;
use core::ops::Deref;

/// A node of the graph: a value such as an output, a tool's run, a map's
/// tree, a checkout or a store path. Runs wait for the nodes they mount
/// before they execute; goals pull what they need through them. `Any`, so
/// what looks at the graph (a dashboard) can tell the kinds it shows
/// apart.
///
/// Nodes are told apart by their address. So a node has a size (a
/// zero-sized one panics: leaked, they all share an address), and isn't
/// another node's first field (where it would share its owner's).
pub trait Node: Any {
    /// True if its value is there and up to date, so a node needing it may
    /// advance (a repository's checkout once it is done).
    fn ready(&self) -> bool;
    /// Passes to `each` what must be ready before it can advance: its
    /// inputs.
    fn inputs(&self, _each: &mut dyn FnMut(&'static dyn Node)) {}
    /// Called when a goal needs it, its inputs are ready and it isn't:
    /// makes progress (fetches, decides, runs the producer) and says what
    /// happened. Called again on each pass until it's ready.
    fn advance(&self) -> Step {
        Step::Waits
    }
    /// True if it won't become ready without a change of its inputs: a
    /// failure, computed as readiness is, never stored. Where one starts
    /// (a run's output after the run failed, a fetch that can't be had),
    /// the node says so; else it's behind one: not ready while an input
    /// failed (the default). A failed node is settled: it never advances
    /// (the step skips it, even with its inputs ready), what takes failures as results
    /// stops listing it (a map's runs), and its exit code is
    /// [`BEHIND_FAILURE`] ([`status_of`]). Never true while it's ready:
    /// it's asked of ready nodes too (a map of each layer it lists), and
    /// a ready node isn't failed. Mostly asked where a node isn't ready, so
    /// it costs little where things go well.
    fn failed(&self) -> bool {
        !self.ready() && inputs_failed(self)
    }
    /// Tells `report` why it failed, where a failure starts (a run's
    /// output after the run failed); nothing behind one, so a failure is
    /// named once. The kernel names these when it exits behind a failure.
    fn why_failed(&self, _report: &mut dyn FnMut(fmt::Arguments<'_>)) {}
    /// A step made of other nodes, shown as one (a map's runs): its name
    /// and its parts. `None` for most.
    fn group(&self) -> Option<(&'static str, Vec<&'static dyn Node>)> {
        None
    }
}

/// The exit code of what's behind a failure ([`Node::failed`]) and has no
/// code of its own: a run that never executed. The machine's
/// `EXIT_BEHIND_FAILURE`.
pub const BEHIND_FAILURE: u32 = 105;

/// What a node's [`advance`](Node::advance) did.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    /// Something changed (a run started or ended, a decision, a result),
    /// so the scheduler looks at the graph again.
    Moved,
    /// It moved, and what the walk listed still holds: the step goes on
    /// past it, asking anew what's ready, and a new pass begins. Either it
    /// became ready and lists no node it didn't before (a run answered from
    /// the action cache: hits come in batches, and one walk takes them
    /// all), or nothing another node sees changed: it isn't ready, before
    /// or after, and its only new inputs are new nodes, walked in the next
    /// step (a run asking the action cache again while its lookup goes on,
    /// or starting its execution), so the work per move doesn't grow with
    /// the graph.
    MovedOn,
    /// Nothing to do now: it waits for a thread (a run's execution) or
    /// another node. It changed nothing another node's readiness sees, so
    /// what the nodes said in the pass still holds ([`pass`]).
    Waits,
    /// Nothing to do now: it waits for something outside the kernel (the
    /// network, a DNS answer, the host). The kernel stays up while nothing
    /// else moves instead of reporting a deadlock. Like [`Step::Waits`], it
    /// changed nothing another node's readiness sees.
    WaitsOutside,
}

/// A node with an exit code, known once it's done: a tool's run once it
/// has its result, or several combined. `purebin_run::wait` makes one
/// the kernel's exit code.
pub trait ExitCode: Node {
    /// The code, once known.
    fn status(&self) -> Option<u32>;
}

/// 0 once every source is 0; else the first source's code, in order,
/// that isn't, known once it is and every source before it is known. So
/// the code doesn't depend on which source finished first, and once known
/// it stays; a failure needn't wait for the sources after it. A source
/// behind a failure (a consumer of a failed run's output) is known as
/// [`BEHIND_FAILURE`] ([`status_of`]).
pub struct FirstFailure {
    codes: Box<[&'static dyn ExitCode]>,
    name: Option<&'static str>,
}

impl FirstFailure {
    pub fn new(codes: &[&'static dyn ExitCode]) -> FirstFailure {
        assert!(!codes.is_empty(), "graph::first_failure: no sources");
        FirstFailure {
            codes: codes.into(),
            name: None,
        }
    }

    /// The same, a step named `name` made of `codes` ([`Node::group`]).
    pub fn named(name: &'static str, codes: &[&'static dyn ExitCode]) -> FirstFailure {
        FirstFailure {
            name: Some(name),
            ..FirstFailure::new(codes)
        }
    }
}

impl Node for FirstFailure {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in self.codes.iter() {
            each(*c);
        }
    }
    fn group(&self) -> Option<(&'static str, Vec<&'static dyn Node>)> {
        let parts = self.codes.iter().map(|&c| c as &'static dyn Node);
        self.name.map(|name| (name, parts.collect()))
    }
}

impl ExitCode for FirstFailure {
    fn status(&self) -> Option<u32> {
        for c in self.codes.iter() {
            match status_of(*c)? {
                0 => {}
                code => return Some(code),
            }
        }
        Some(0)
    }
}

/// Where [`walk`] puts the nodes it finds, a slice of them, indexed by
/// address: a walk asks whether it has met every node it meets again, and
/// a map's runs are thousands. The scheduler walks before each step, so
/// the index (a hash set) and the walk's own stacks are kept between
/// walks: no allocation once grown.
#[derive(Default)]
pub struct List {
    nodes: Vec<&'static dyn Node>,
    /// The nodes met so far: listed, or on the path.
    met: Met,
    /// The walk's path: each node whose inputs it is visiting, where its
    /// inputs start in `inputs`, and how many of them are visited.
    path: Vec<(&'static dyn Node, usize, usize)>,
    /// The inputs of the nodes on the path, each node's after the last's.
    inputs: Vec<&'static dyn Node>,
}

impl List {
    pub const fn new() -> List {
        List {
            nodes: Vec::new(),
            met: Met::new(),
            path: Vec::new(),
            inputs: Vec::new(),
        }
    }
    fn clear(&mut self) {
        self.nodes.clear();
        self.met.clear();
        self.path.clear();
        self.inputs.clear();
    }
}

/// The nodes a walk met, by address (never 0), each with whether it's
/// listed yet (else it's on the walk's path): open addressing, linear
/// probing, at most half full.
#[derive(Default)]
struct Met {
    slots: Vec<(usize, bool)>,
    len: usize,
}

impl Met {
    const fn new() -> Met {
        Met {
            slots: Vec::new(),
            len: 0,
        }
    }
    fn clear(&mut self) {
        self.slots.fill((0, false));
        self.len = 0;
    }
    /// Where `a` is, or the empty slot where it goes. The table isn't
    /// empty.
    fn slot(&self, a: usize) -> usize {
        let mask = self.slots.len() - 1;
        // Fibonacci hashing: addresses differ mostly in their middle bits.
        let mut i = (a.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as usize) >> 16) & mask;
        while self.slots[i].0 != 0 && self.slots[i].0 != a {
            i = (i + 1) & mask;
        }
        i
    }
    /// `Some(listed)` if `a` was met.
    fn get(&self, a: usize) -> Option<bool> {
        if self.slots.is_empty() {
            return None;
        }
        let (at, listed) = self.slots[self.slot(a)];
        (at == a).then_some(listed)
    }
    /// Notes `a` as met, not listed yet.
    fn insert(&mut self, a: usize) {
        if (self.len + 1) * 2 > self.slots.len() {
            let size = (self.slots.len() * 2).max(64);
            let old = core::mem::replace(&mut self.slots, alloc::vec![(0, false); size]);
            for e in old.into_iter().filter(|e| e.0 != 0) {
                let i = self.slot(e.0);
                self.slots[i] = e;
            }
        }
        let i = self.slot(a);
        if self.slots[i].0 == 0 {
            self.slots[i] = (a, false);
            self.len += 1;
        }
    }
    /// Notes `a`, met, as listed.
    fn list(&mut self, a: usize) {
        let i = self.slot(a);
        self.slots[i].1 = true;
    }
}

impl Deref for List {
    type Target = [&'static dyn Node];
    fn deref(&self) -> &[&'static dyn Node] {
        &self.nodes
    }
}

/// A node's identity: its address ([`Node`]'s docs), what the graph and
/// what looks at it (a map, a dashboard) tell nodes apart by. Zero-sized
/// nodes leaked all share one (`Box::leak` of a unit struct), so they
/// would be taken for one node: panics on them.
#[doc(hidden)]
pub fn address(node: &'static dyn Node) -> usize {
    assert!(
        size_of_val(node) > 0,
        "graph: a node is zero-sized; nodes are told apart by address, and zero-sized ones share one (give it a field)"
    );
    node as *const dyn Node as *const () as usize
}

/// Puts into `list` every node `goals` reach, each once, inputs before
/// what needs them, from the goals in their order.
///
/// Panics on a zero-sized node ([`Node`]'s docs), and on a cycle. A node
/// takes its inputs when it's made, so the API can't build a cycle; a
/// harness could only through interior mutability (a
/// mapping reading its own map's reader out of a `OnceCell`). Such a
/// graph would never become ready, and its runs would hold each other's
/// results for good.
pub fn walk(goals: &[&'static dyn Node], list: &mut List) {
    list.clear();
    for g in goals {
        visit(*g, list);
    }
}

/// Lists `node` after its inputs, depth first, unless it was met. Not
/// recursive: a chain of runs can be thousands deep, and the kernel's
/// stack is small. Each node is listed once its inputs are, so nothing
/// moves.
fn visit(node: &'static dyn Node, list: &mut List) {
    let mut next = Some(node);
    loop {
        if let Some(node) = next.take() {
            let a = address(node);
            match list.met.get(a) {
                Some(true) => {}
                // Met, not listed: on the path, so among its own inputs.
                Some(false) => {
                    let at = list.path.iter().position(|&(n, ..)| address(n) == a);
                    panic!(
                        "graph: a cycle of {} nodes: a node is among its own inputs",
                        list.path.len() - at.unwrap()
                    );
                }
                None => {
                    list.met.insert(a);
                    let start = list.inputs.len();
                    let inputs = &mut list.inputs;
                    node.inputs(&mut |i| inputs.push(i));
                    list.path.push((node, start, 0));
                }
            }
        }
        let Some(top) = list.path.last_mut() else {
            return;
        };
        let (node, start, done) = *top;
        if start + done < list.inputs.len() {
            top.2 += 1;
            next = Some(list.inputs[start + done]);
        } else {
            list.path.pop();
            list.inputs.truncate(start);
            list.met.list(address(node));
            list.nodes.push(node);
        }
    }
}

/// True if every input of `node` is ready.
pub fn inputs_ready(node: &dyn Node) -> bool {
    // Once one isn't ready, the rest aren't asked.
    let mut all = true;
    node.inputs(&mut |i| all = all && i.ready());
    all
}

/// True if an input of `node` failed ([`Node::failed`]).
pub fn inputs_failed(node: &(impl Node + ?Sized)) -> bool {
    let mut any = false;
    node.inputs(&mut |i| any = any || i.failed());
    any
}

/// `code`'s status, or [`BEHIND_FAILURE`] once it's behind a failure
/// without a code of its own.
pub fn status_of(code: &dyn ExitCode) -> Option<u32> {
    code.status()
        .or_else(|| code.failed().then_some(BEHIND_FAILURE))
}

/// The pass under way, if any: an [`Evaluator`]'s step's, which starts
/// at the walk before the step, or [`in_pass`]'s. Within a pass a node's answers
/// hold: an advance that changed something starts a new pass (one that
/// waits changed nothing: [`Step::Waits`]), and so does a change from
/// outside the graph. So a node whose [`ready`](Node::ready) asks its
/// inputs (a run) may keep its answer for the pass. In a graph where
/// nodes share inputs (a chain of runs, each one's input made of the last
/// one's and its output), each node is then asked once per pass, not once
/// per path to it.
///
/// A node whose answer depends on more than its inputs' readiness must
/// keep its first answer for the pass, and a change shows in the next:
/// a run whose retry comes due reads the clock, and a `last_ready`
/// variable notes its input's tree when it sees it ready (a tree ready
/// only between two passes is never seen). Every step begins a pass, so
/// the next step sees the change.
pub fn pass() -> Option<u64> {
    passes(|s| (s.depth.get() > 0).then(|| s.pass.get()))
}

/// `f`, which asks nodes and advances none, in a pass: the nodes keep
/// their answers as in a step's. An exit code asked outside a step (is it
/// known yet?) then asks each run once, not once per path to it and per
/// question about it. `changes` counts what may have changed readiness
/// from outside the graph, as for [`Evaluator::step_for`]: if neither it
/// nor any node moved since the last step ended, the pass is that step's,
/// and what its nodes said holds.
pub fn in_pass<R>(changes: u64, f: impl FnOnce() -> R) -> R {
    let _pass = Pass::begin_after(changes);
    f()
}

/// An answer a node keeps for the pass under way ([`pass`]): within a
/// pass a node's answers hold, so a node whose answer is costly (it asks
/// its inputs, which other nodes share) or depends on more than its
/// inputs' readiness (the clock) asks once per pass. Outside a pass it
/// keeps nothing.
pub struct InPass<T>(RefCell<Option<(u64, T)>>);

impl<T> Default for InPass<T> {
    fn default() -> InPass<T> {
        InPass::new()
    }
}

impl<T> InPass<T> {
    pub const fn new() -> InPass<T> {
        InPass(RefCell::new(None))
    }
    /// Forgets the kept answer: the node changed within the pass (as its
    /// own advance).
    pub fn forget(&self) {
        *self.0.borrow_mut() = None;
    }
}

impl<T: Clone> InPass<T> {
    /// The answer kept in this pass, or `f`'s, kept for the rest of it.
    pub fn get(&self, f: impl FnOnce() -> T) -> T {
        let pass = pass();
        if let Some(p) = pass
            && let Some((q, v)) = &*self.0.borrow()
            && *q == p
        {
            return v.clone();
        }
        let v = f();
        if let Some(p) = pass {
            *self.0.borrow_mut() = Some((p, v.clone()));
        }
        v
    }
}

/// The passes' state. The kernel's evaluator runs under its lock, so the
/// kernel has one; host tests run on several threads at once, so each
/// thread has its own there ([`passes`]).
struct Passes {
    /// The current pass: a new one at each pass's start and end and around
    /// each advance (from `given`, so none is used twice).
    pass: Cell<u64>,
    /// The last pass given out.
    given: Cell<u64>,
    /// How many passes are under way (one inside another's advance too).
    depth: Cell<usize>,
    /// Counts advances that changed something (not [`Step::Waits`] or
    /// [`Step::WaitsOutside`]), nested ones too.
    moves: Cell<u64>,
    /// The last pass of an [`Evaluator`]'s step, as it ended: its id, and
    /// the counts of moves and of changes from outside then. Zero: none.
    last: Cell<Last>,
}

impl Passes {
    const fn new() -> Passes {
        Passes {
            pass: Cell::new(0),
            given: Cell::new(0),
            depth: Cell::new(0),
            moves: Cell::new(0),
            last: Cell::new(Last {
                pass: 0,
                moves: 0,
                changes: 0,
            }),
        }
    }
}

/// The last pass of an [`Evaluator`]'s step, as it ended ([`Passes`]).
#[derive(Clone, Copy)]
struct Last {
    pass: u64,
    moves: u64,
    changes: u64,
}

/// `f` with the passes' state.
#[cfg(not(test))]
fn passes<R>(f: impl FnOnce(&Passes) -> R) -> R {
    struct Kernel(Passes);
    // SAFETY: the graph is evaluated under the kernel lock
    // (`purebin_run::graph`): never by two cores at once.
    unsafe impl Sync for Kernel {}
    static PASSES: Kernel = Kernel(Passes::new());
    f(&PASSES.0)
}

/// `f` with this thread's passes' state: tests don't see each other's.
#[cfg(test)]
fn passes<R>(f: impl FnOnce(&Passes) -> R) -> R {
    std::thread_local!(static PASSES: Passes = const { Passes::new() });
    PASSES.with(f)
}

/// A pass, under way while it lives. With the count of changes from
/// outside, if known ([`Evaluator::step_for`]): it's then kept as the last
/// one when it ends ([`in_pass`] may go on with it).
struct Pass(Option<u64>);

impl Pass {
    fn begin_with(changes: Option<u64>) -> Pass {
        Pass::start_new();
        passes(|s| s.depth.set(s.depth.get() + 1));
        Pass(changes)
    }
    /// The last pass again if nothing moved since it ended and `changes`
    /// is what it was; else a new one.
    fn begin_after(changes: u64) -> Pass {
        let again = passes(|s| {
            let last = s.last.get();
            let again = s.depth.get() == 0
                && last.pass != 0
                && last.moves == s.moves.get()
                && last.changes == changes;
            if again {
                s.pass.set(last.pass);
                s.depth.set(1);
            }
            again
        });
        if again {
            Pass(None)
        } else {
            Pass::begin_with(None)
        }
    }
    /// Starts a pass no node has seen.
    fn start_new() {
        passes(|s| {
            s.given.set(s.given.get() + 1);
            s.pass.set(s.given.get());
        });
    }
    /// Advances `node` in a pass of its own. If it changed nothing (it
    /// waits), and no step inside it moved anything, the pass before it
    /// goes on: what the nodes said in it still holds. Else a new one
    /// begins: what was ready may not be, and the other way.
    fn advance(node: &dyn Node) -> Step {
        let (before, moves) = passes(|s| (s.pass.get(), s.moves.get()));
        Pass::start_new();
        let step = node.advance();
        let waited = matches!(step, Step::Waits | Step::WaitsOutside);
        if waited && passes(|s| s.moves.get()) == moves {
            passes(|s| s.pass.set(before));
        } else {
            passes(|s| s.moves.set(s.moves.get() + 1));
            Pass::start_new();
        }
        step
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        passes(|s| {
            s.depth.set(s.depth.get() - 1);
            if s.depth.get() == 0
                && let Some(changes) = self.0
            {
                s.last.set(Last {
                    pass: s.pass.get(),
                    moves: s.moves.get(),
                    changes,
                });
            }
        });
        Pass::start_new();
    }
}

/// Tells `each` why each of `needed` that failed did, where a failure
/// starts ([`Node::why_failed`]).
pub fn failures(needed: &[&'static dyn Node], each: &mut dyn FnMut(fmt::Arguments<'_>)) {
    for node in needed {
        node.why_failed(each);
    }
}

/// The goals (nodes kept ready) and the scheduler's state between steps:
/// the list of the nodes they need, and whether the last step that moved
/// nothing waits for the outside. The list is the step's alone (a round
/// cut short goes on over it while the goals are the same) and reused, so
/// a step allocates nothing once it has grown. `purebin_run::graph` keeps the kernel's as a
/// subsystem.
pub struct Evaluator {
    goals: RefCell<Vec<&'static dyn Node>>,
    /// Counts changes to the goals: a round cut short goes on over its
    /// list only if they're the same.
    changed_goals: Cell<u64>,
    /// Taken out during a pass: a node advancing may make a goal, or walk
    /// again with a list of its own.
    needed: Cell<List>,
    waits_outside: Cell<bool>,
    /// The round [`step_for`](Evaluator::step_for) cut short, if any.
    round: Cell<Option<Round>>,
}

/// A round of [`Evaluator::step_for`] over the needed list, cut short:
/// where it goes on, how many nodes it has left to ask, and what it has
/// seen so far.
#[derive(Clone, Copy)]
struct Round {
    at: usize,
    left: usize,
    /// The goals' count of changes when its list was walked, and the count
    /// of changes from outside when it was cut.
    goals: u64,
    changes: u64,
    moved: bool,
    outside: bool,
}

impl Round {
    /// The round to go on with over a list of `len` nodes, after `cut`:
    /// the round itself if the list is its own (the goals are the same,
    /// so only the step walked it) and nothing changed from outside; from
    /// where it stopped, asking every node again, if either changed; else
    /// a new one from the first node.
    fn after(cut: Option<Round>, len: usize, goals: u64, changes: u64) -> Round {
        match cut {
            Some(r) if r.goals == goals && r.changes == changes => r,
            Some(r) if len > 0 => Round {
                at: r.at % len,
                left: len,
                goals,
                changes,
                moved: r.moved,
                outside: false,
            },
            _ => Round {
                at: 0,
                left: len,
                goals,
                changes,
                moved: false,
                outside: false,
            },
        }
    }
}

impl Default for Evaluator {
    fn default() -> Evaluator {
        Evaluator::new()
    }
}

impl Evaluator {
    pub const fn new() -> Evaluator {
        Evaluator {
            goals: RefCell::new(Vec::new()),
            changed_goals: Cell::new(0),
            needed: Cell::new(List::new()),
            waits_outside: Cell::new(false),
            round: Cell::new(None),
        }
    }

    /// Makes `node` a goal: it's kept ready. A node made a goal twice
    /// stays one until dropped twice.
    pub fn goal(&self, node: &'static dyn Node) {
        self.goals.borrow_mut().push(node);
        self.changed_goals.set(self.changed_goals.get() + 1);
    }

    /// Drops `node` as a goal once ([`goal`](Evaluator::goal)): what only
    /// it needed isn't evaluated any more.
    pub fn drop_goal(&self, node: &'static dyn Node) {
        let mut goals = self.goals.borrow_mut();
        let at = goals.iter().position(|g| address(*g) == address(node));
        goals.remove(at.expect("drop_goal: not a goal"));
        self.changed_goals.set(self.changed_goals.get() + 1);
    }

    /// Walks the goals into `list`, like [`walk`] (a goal made meanwhile
    /// is walked too).
    fn walk_goals(&self, list: &mut List) {
        list.clear();
        let mut i = 0;
        while let Some(g) = self.goals.borrow().get(i).copied() {
            visit(g, list);
            i += 1;
        }
    }

    /// Walks the goals into the step's reused list and calls `f` with it.
    /// The walk and `f` are one [`pass`]: a node whose inputs depend on
    /// readiness (a map's on its runs' outcomes) asks each node once, and
    /// the step finds those answers kept.
    fn with_needed<R>(&self, changes: u64, f: impl FnOnce(&[&'static dyn Node]) -> R) -> R {
        let _pass = Pass::begin_with(Some(changes));
        let mut list = self.needed.take();
        self.walk_goals(&mut list);
        let r = f(&list);
        self.needed.set(list);
        r
    }

    /// Walks the goals into a list of its own, not the step's (a round cut
    /// short goes on over that), and calls `f` with it, in a pass.
    fn with_walked<R>(&self, f: impl FnOnce(&[&'static dyn Node]) -> R) -> R {
        let _pass = Pass::begin_with(None);
        let mut list = List::new();
        self.walk_goals(&mut list);
        f(&list)
    }

    /// Calls `f` with the list the last walk made, without walking again,
    /// in a pass of its own.
    fn with_listed<R>(&self, changes: u64, f: impl FnOnce(&[&'static dyn Node]) -> R) -> R {
        let _pass = Pass::begin_with(Some(changes));
        let list = self.needed.take();
        let r = f(&list);
        self.needed.set(list);
        r
    }

    /// One step over what the goals need ([`walk`], inputs first): each
    /// node that isn't ready while its inputs are is advanced, in order.
    /// The step ends at the first that returns [`Step::Moved`], so what it
    /// did (a run stored, a tree published) is there for the next
    /// decision; [`Step::MovedOn`] doesn't end it.
    /// Returns [`Step::Moved`] if a node moved, else
    /// [`Step::WaitsOutside`] if one waits for the outside, else
    /// [`Step::Waits`]. A step that moved nothing sets
    /// [`waits_outside`](Evaluator::waits_outside).
    pub fn step(&self) -> Step {
        self.step_for(0, &|_| false).unwrap()
    }

    /// [`step`](Evaluator::step) in slices: it stops after a node once
    /// `out_of_time` says so, and returns `None`; the next call goes on
    /// from there. `out_of_time` is told whether that node moved and the
    /// step went on past it ([`Step::MovedOn`]),
    /// so a slice can count from the last move. So the kernel can poll
    /// devices while a step over a big graph takes long. The step is a
    /// round over the needed list, and it ends as
    /// [`step`](Evaluator::step) does: at the first node that moved, or
    /// once it has
    /// asked every node. A round cut short goes on over the list its walk
    /// made (as one step's would), unless the goals changed meanwhile, so
    /// the walk isn't repeated at each call. `changes` counts what may have
    /// changed readiness from outside the graph (a process ended, a device
    /// answered). When it isn't what it was at the cut, the round goes on
    /// from there to ask every node again, so a step says that nothing
    /// moved only if no node could move after it was asked.
    pub fn step_for(&self, changes: u64, out_of_time: &dyn Fn(bool) -> bool) -> Option<Step> {
        let goals = self.changed_goals.get();
        let cut = self.round.take();
        let ask = |needed: &[&'static dyn Node]| {
            let r = Round::after(cut, needed.len(), goals, changes);
            self.ask(needed, r, out_of_time)
        };
        let step = if cut.is_some_and(|r| r.goals == goals) {
            self.with_listed(changes, ask)
        } else {
            self.with_needed(changes, ask)
        };
        if let Some(step) = step
            && step != Step::Moved
        {
            self.waits_outside.set(step == Step::WaitsOutside);
        }
        step
    }

    /// Round `r` of [`step_for`](Self::step_for) over `needed`, until it
    /// ends or is cut.
    fn ask(
        &self,
        needed: &[&'static dyn Node],
        mut r: Round,
        out_of_time: &dyn Fn(bool) -> bool,
    ) -> Option<Step> {
        let len = needed.len();
        while r.left > 0 {
            let node = needed[r.at];
            r.at = (r.at + 1) % len;
            r.left -= 1;
            let mut went_on = false;
            // A failed node is settled: advancing it can't help, and one
            // that moved each time would keep the step from ever moving
            // nothing, which a wait answers after.
            if !node.ready() && inputs_ready(node) && !node.failed() {
                let step = Pass::advance(node);
                match step {
                    Step::Moved => return Some(Step::Moved),
                    Step::MovedOn => {
                        r.moved = true;
                        went_on = true;
                    }
                    Step::Waits => {}
                    Step::WaitsOutside => r.outside = true,
                }
            }
            if r.left > 0 && out_of_time(went_on) {
                self.round.set(Some(r));
                return None;
            }
        }
        Some(if r.moved {
            Step::Moved
        } else if r.outside {
            Step::WaitsOutside
        } else {
            Step::Waits
        })
    }

    /// True if, in the last step that moved nothing, a needed node waited
    /// for the outside ([`Step::WaitsOutside`]): the kernel stays up.
    pub fn waits_outside(&self) -> bool {
        self.waits_outside.get()
    }

    /// Tells `each` every node the goals need, inputs first ([`walk`]).
    pub fn needed(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        self.with_walked(|needed| needed.iter().for_each(|&n| each(n)))
    }

    /// Tells `each` why each node the goals need failed ([`failures`]).
    pub fn failures(&self, each: &mut dyn FnMut(fmt::Arguments<'_>)) {
        self.with_walked(|needed| failures(needed, each))
    }
}

#[cfg(test)]
mod tests;
