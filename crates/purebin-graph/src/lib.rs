//! The graph a purebin kernel evaluates, and its scheduler's step: nodes
//! ([`Node`], [`Step`]), nodes with an exit code ([`ExitCode`], combined by
//! [`FirstFailure`]), the nodes the goals need ([`walk`]), one step of
//! evaluation ([`step`]), and the goals with the scheduler's state between
//! steps ([`Evaluator`]).
//!
//! There are no processes and no memory management here. `purebin-run`
//! keeps the kernel's [`Evaluator`] (`purebin_run::graph`), and each
//! pending wait for a node (`purebin_run::wait`) makes it a goal and steps
//! it; the machine only polls the futures. A process isn't a node. The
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

use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::fmt;
use core::ops::Deref;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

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
    /// failed (the default). A node behind a failure is settled: it never
    /// advances (its inputs aren't ready), what takes failures as results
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
    /// It moved, and nothing another node sees changed: it isn't ready,
    /// before or after, and its only new inputs are new nodes (a run asking
    /// the action cache again while its lookup goes on, or starting its
    /// execution). The step goes on past it and the new nodes are walked in
    /// the next one, so the work per move doesn't grow with the graph.
    MovedQuietly,
    /// It moved and lists no node it didn't before (a run answered from the
    /// action cache, ready now). What the walk listed still holds, so the
    /// step goes on past it, asking anew what's ready. Hits come in
    /// batches, and one walk takes them all.
    Settled,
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

/// The most sources one [`FirstFailure`] takes.
pub const MAX: usize = 32;

fn sources(codes: &[&'static dyn ExitCode], what: &str) -> [Option<&'static dyn ExitCode>; MAX] {
    assert!(
        !codes.is_empty() && codes.len() <= MAX,
        "{what}: 1 to {MAX} sources"
    );
    let mut all = [None; MAX];
    for (slot, c) in all.iter_mut().zip(codes) {
        *slot = Some(*c);
    }
    all
}

/// 0 once every source is 0; else the first source's code, in order,
/// that isn't, known once it is and every source before it is known. So
/// the code doesn't depend on which source finished first, and once known
/// it stays; a failure needn't wait for the sources after it. A source
/// behind a failure (a consumer of a failed run's output) is known as
/// [`BEHIND_FAILURE`] ([`status_of`]).
pub struct FirstFailure {
    codes: [Option<&'static dyn ExitCode>; MAX],
    name: Option<&'static str>,
}

impl FirstFailure {
    pub fn new(codes: &[&'static dyn ExitCode]) -> FirstFailure {
        FirstFailure {
            codes: sources(codes, "graph::first_failure"),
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
        for c in self.codes.iter().flatten() {
            each(*c);
        }
    }
    fn group(&self) -> Option<(&'static str, Vec<&'static dyn Node>)> {
        let parts = self.codes.iter().flatten().map(|&c| c as &'static dyn Node);
        self.name.map(|name| (name, parts.collect()))
    }
}

impl ExitCode for FirstFailure {
    fn status(&self) -> Option<u32> {
        for c in self.codes.iter().flatten() {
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
    let mut all = true;
    node.inputs(&mut |i| all &= i.ready());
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

/// The pass of [`step`] under way, if any; with an [`Evaluator`], the pass
/// starts at the walk before the step. Within a pass a node's answers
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
    use core::sync::atomic::Ordering::Relaxed;
    (PASS_DEPTH.load(Relaxed) > 0).then(|| PASS.load(Relaxed))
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

/// The current pass: a new one at each pass's start and end and around
/// each advance (from [`PASSES`], so none is used twice).
static PASS: AtomicU64 = AtomicU64::new(0);
/// The last pass given out.
static PASSES: AtomicU64 = AtomicU64::new(0);
/// How many [`step`]s are under way (one inside another's advance too).
static PASS_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Counts advances that changed something (not [`Step::Waits`] or
/// [`Step::WaitsOutside`]), nested ones too.
static MOVES: AtomicU64 = AtomicU64::new(0);

/// The last pass of an [`Evaluator`]'s step, as it ended: its id, and the
/// counts of moves and of changes from outside then. Zero: none.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A pass of [`step`], under way while it lives. With the count of changes
/// from outside, if known ([`Evaluator::step_for`]): it's then kept as the
/// [`LAST`] one when it ends.
struct Pass(Option<u64>);

impl Pass {
    fn begin() -> Pass {
        Pass::begin_with(None)
    }
    fn begin_with(changes: Option<u64>) -> Pass {
        Pass::start_new();
        PASS_DEPTH.fetch_add(1, Ordering::Relaxed);
        Pass(changes)
    }
    /// The [`LAST`] pass again if nothing moved since it ended and
    /// `changes` is what it was; else a new one.
    fn begin_after(changes: u64) -> Pass {
        let last = LAST.each_ref().map(|a| a.load(Ordering::Relaxed));
        if PASS_DEPTH.load(Ordering::Relaxed) == 0
            && last[0] != 0
            && last[1] == MOVES.load(Ordering::Relaxed)
            && last[2] == changes
        {
            PASS.store(last[0], Ordering::Relaxed);
            PASS_DEPTH.fetch_add(1, Ordering::Relaxed);
            return Pass(None);
        }
        Pass::begin()
    }
    /// Starts a pass no node has seen.
    fn start_new() {
        let p = PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        PASS.store(p, Ordering::Relaxed);
    }
    /// Advances `node` in a pass of its own. If it changed nothing (it
    /// waits), and no step inside it moved anything, the pass before it
    /// goes on: what the nodes said in it still holds. Else a new one
    /// begins: what was ready may not be, and the other way.
    fn advance(node: &dyn Node) -> Step {
        let (before, moves) = (PASS.load(Ordering::Relaxed), MOVES.load(Ordering::Relaxed));
        Pass::start_new();
        let step = node.advance();
        if matches!(step, Step::Waits | Step::WaitsOutside)
            && MOVES.load(Ordering::Relaxed) == moves
        {
            PASS.store(before, Ordering::Relaxed);
        } else {
            MOVES.fetch_add(1, Ordering::Relaxed);
            Pass::start_new();
        }
        step
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        if PASS_DEPTH.fetch_sub(1, Ordering::Relaxed) == 1
            && let Some(changes) = self.0
        {
            LAST[0].store(PASS.load(Ordering::Relaxed), Ordering::Relaxed);
            LAST[1].store(MOVES.load(Ordering::Relaxed), Ordering::Relaxed);
            LAST[2].store(changes, Ordering::Relaxed);
        }
        Pass::start_new();
    }
}

/// One step over `needed` (from [`walk`], inputs first). Each node that
/// isn't ready while its inputs are is advanced, in order. The step ends at
/// the first that returns [`Step::Moved`], so what it did (a run stored, a
/// tree published) is there for the next decision; [`Step::MovedQuietly`]
/// and [`Step::Settled`] don't end it.
///
/// Returns [`Step::Moved`] if a node moved, else [`Step::WaitsOutside`] if
/// one waits for the outside, else [`Step::Waits`].
pub fn step(needed: &[&'static dyn Node]) -> Step {
    let _pass = Pass::begin();
    step_in_pass(needed)
}

/// [`step`] in the pass under way: the walk's that listed `needed`, so what
/// it learned of readiness holds until the first advance.
fn step_in_pass(needed: &[&'static dyn Node]) -> Step {
    let mut outside = false;
    let mut moved = false;
    for node in needed {
        if node.ready() || !inputs_ready(*node) {
            continue;
        }
        let step = Pass::advance(*node);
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
    /// The list's length, the goals' count of changes when it was walked,
    /// and the count of changes from outside when it was cut.
    len: usize,
    goals: u64,
    changes: u64,
    moved: bool,
    outside: bool,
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

    /// One [`step`] over what the goals need. A step that moved nothing
    /// sets [`waits_outside`](Evaluator::waits_outside).
    pub fn step(&self) -> Step {
        self.step_for(0, &|_| false).unwrap()
    }

    /// [`step`](Evaluator::step) in slices: it stops after a node once
    /// `out_of_time` says so, and returns `None`; the next call goes on
    /// from there. `out_of_time` is told whether that node moved and the
    /// step went on past it ([`Step::MovedQuietly`], [`Step::Settled`]),
    /// so a slice can count from the last move. So the kernel can poll devices while a step over a big
    /// graph takes long. The step is a round over the needed list, and it
    /// ends as [`step`] does: at the first node that moved, or once it has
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
        let step = match cut {
            Some(r) if r.goals == goals => self.with_listed(changes, |needed| {
                self.ask(needed, cut, goals, changes, out_of_time)
            }),
            _ => self.with_needed(changes, |needed| {
                self.ask(needed, cut, goals, changes, out_of_time)
            }),
        };
        if let Some(step) = step
            && step != Step::Moved
        {
            self.waits_outside.set(step == Step::WaitsOutside);
        }
        step
    }

    /// The round of [`step_for`](Self::step_for) over `needed`: the one cut
    /// short, if any, else a new one.
    fn ask(
        &self,
        needed: &[&'static dyn Node],
        cut: Option<Round>,
        goals: u64,
        changes: u64,
        out_of_time: &dyn Fn(bool) -> bool,
    ) -> Option<Step> {
        let len = needed.len();
        let mut r = match cut {
            Some(r) if r.len == len && r.goals == goals && r.changes == changes => r,
            Some(r) if len > 0 => Round {
                at: r.at % len,
                left: len,
                len,
                goals,
                changes,
                moved: r.moved,
                outside: false,
            },
            _ => Round {
                at: 0,
                left: len,
                len,
                goals,
                changes,
                moved: false,
                outside: false,
            },
        };
        while r.left > 0 {
            let node = needed[r.at];
            r.at = (r.at + 1) % len;
            r.left -= 1;
            let mut went_on = false;
            if !node.ready() && inputs_ready(node) {
                let step = Pass::advance(node);
                match step {
                    Step::Moved => return Some(Step::Moved),
                    Step::MovedQuietly | Step::Settled => {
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
