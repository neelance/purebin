//! The graph's rules, on the host (`cargo test -p purebin-graph`).

use core::fmt;
use std::cell::{Cell, RefCell};
use std::string::String;
use std::vec::Vec;

use super::*;

/// A node for tests: ready when told, or once advanced (as `answer`
/// says); records each advance in `log`.
struct T {
    name: &'static str,
    inputs: RefCell<Vec<&'static dyn Node>>,
    ready: Cell<bool>,
    /// What its `advance` answers (a `Moved` makes it ready).
    answer: Cell<Step>,
    /// A `MovedOn` makes it ready too (as a run answered from the cache),
    /// else it stays not ready (as a run that started executing).
    settles: Cell<bool>,
    /// It failed where a failure starts, while it isn't ready.
    fails: Cell<bool>,
    log: &'static RefCell<Vec<&'static str>>,
}

fn log() -> &'static RefCell<Vec<&'static str>> {
    Box::leak(Box::default())
}

fn node(
    name: &'static str,
    log: &'static RefCell<Vec<&'static str>>,
    inputs: &[&'static T],
) -> &'static T {
    let inputs = inputs.iter().map(|&t| t as &'static dyn Node).collect();
    Box::leak(Box::new(T {
        name,
        inputs: RefCell::new(inputs),
        ready: Cell::new(false),
        answer: Cell::new(Step::Moved),
        settles: Cell::new(false),
        fails: Cell::new(false),
        log,
    }))
}

impl Node for T {
    fn ready(&self) -> bool {
        self.ready.get()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in self.inputs.borrow().iter() {
            each(*i);
        }
    }
    fn advance(&self) -> Step {
        self.log.borrow_mut().push(self.name);
        let answer = self.answer.get();
        if answer == Step::Moved || (answer == Step::MovedOn && self.settles.get()) {
            self.ready.set(true);
        }
        answer
    }
    /// Fails when told (`fails`), or behind a failed input.
    fn failed(&self) -> bool {
        !self.ready() && (self.fails.get() || inputs_failed(self))
    }
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if self.fails.get() && !self.ready.get() {
            report(format_args!("{} failed", self.name));
        }
    }
}

/// The names of the nodes `goals` reach, as walked.
fn walked(goals: &[&'static dyn Node]) -> Vec<&'static str> {
    let mut list = List::new();
    walk(goals, &mut list);
    list.iter().map(|n| name_of(*n)).collect()
}

/// A test node's name (every node in these tests is a `T`).
fn name_of(n: &'static dyn Node) -> &'static str {
    // SAFETY: only `T`s are made here.
    unsafe { &*(n as *const dyn Node as *const T) }.name
}

/// An evaluator whose goals are `goals`.
fn evaluator(goals: &[&'static dyn Node]) -> Evaluator {
    let e = Evaluator::new();
    for &g in goals {
        e.goal(g);
    }
    e
}

/// Steps an evaluator of `goals` until nothing moves; how many steps
/// moved.
fn evaluate(goals: &[&'static dyn Node]) -> usize {
    let e = evaluator(goals);
    let mut moved = 0;
    while e.step() == Step::Moved {
        moved += 1;
    }
    moved
}

#[test]
fn walk_lists_inputs_before_what_needs_them() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[b]);
    assert_eq!(walked(&[c]), ["a", "b", "c"]);
}

/// A node with no state: two leaked share an address.
struct Unit;

impl Node for Unit {
    fn ready(&self) -> bool {
        true
    }
}

#[test]
#[should_panic(expected = "zero-sized")]
fn walk_rejects_a_zero_sized_node() {
    let (a, b): (&'static dyn Node, &'static dyn Node) =
        (Box::leak(Box::new(Unit)), Box::leak(Box::new(Unit)));
    walk(&[a, b], &mut List::new());
}

#[test]
fn walk_takes_a_long_chain_in_its_stride() {
    // Each node the input of the next: deeper than a recursive walk's
    // stack takes, and quadratic if each node moved past those under it.
    // Each also takes the first: met again at every depth, it mustn't be
    // looked for along the path.
    let l = log();
    let first = node("0", l, &[]);
    let mut last = first;
    for _ in 1..200_000 {
        last = node("n", l, &[last, first]);
    }
    let start = std::time::Instant::now();
    let mut list = List::new();
    walk(&[last], &mut list);
    assert!(start.elapsed().as_secs() < 1, "took {:?}", start.elapsed());
    assert_eq!(list.len(), 200_000);
    assert_eq!(address(list[0]), address(first));
    assert_eq!(address(list[199_999]), address(last));
}

#[test]
fn walk_lists_a_shared_input_once() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[a]);
    let d = node("d", l, &[b, c]);
    assert_eq!(walked(&[d]), ["a", "b", "c", "d"]);
}

#[test]
fn walk_leaves_out_what_no_goal_reaches() {
    let l = log();
    let a = node("a", l, &[]);
    let unused = node("unused", l, &[a]);
    let b = node("b", l, &[a]);
    let _ = unused;
    assert_eq!(walked(&[b]), ["a", "b"]);
}

#[test]
fn walk_follows_the_goals_order() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[]);
    assert_eq!(walked(&[b, a]), ["b", "a"]);
}

#[test]
#[should_panic(expected = "graph: a cycle of 2 nodes")]
fn walk_rejects_a_cycle() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[a]);
    a.inputs.borrow_mut().push(b);
    walked(&[b]);
}

#[test]
fn step_advances_the_first_node_whose_inputs_are_ready() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[]);
    let e = evaluator(&[b, c]);
    assert_eq!(e.step(), Step::Moved);
    // a (b's input) first; b waits for it, c for its turn.
    assert_eq!(*l.borrow(), ["a"]);
}

#[test]
fn step_skips_ready_nodes_and_those_whose_inputs_arent() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::Waits);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[]);
    c.ready.set(true);
    let d = node("d", l, &[]);
    let e = evaluator(&[b, c, d]);
    assert_eq!(e.step(), Step::Moved);
    // a was asked (it waits), b not (its input isn't ready), c not (ready), d moved.
    assert_eq!(*l.borrow(), ["a", "d"]);
}

#[test]
fn step_goes_on_past_a_node_that_moved_quietly() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::MovedOn);
    let b = node("b", l, &[]);
    let c = node("c", l, &[]);
    let e = evaluator(&[a, b, c]);
    assert_eq!(e.step(), Step::Moved);
    // a moved quietly (still not ready), b moved: the step ends there.
    assert_eq!(*l.borrow(), ["a", "b"]);
    l.borrow_mut().clear();
    assert_eq!(e.step(), Step::Moved);
    assert_eq!(*l.borrow(), ["a", "c"]);
    l.borrow_mut().clear();
    // Only quiet moves: still a step that moved.
    assert_eq!(e.step(), Step::Moved);
    assert_eq!(*l.borrow(), ["a"]);
}

#[test]
fn step_waits_outside_only_if_nothing_moved() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::WaitsOutside);
    let b = node("b", l, &[]);
    b.answer.set(Step::Waits);
    let e = evaluator(&[a, b]);
    assert_eq!(e.step(), Step::WaitsOutside);
    b.answer.set(Step::Moved);
    assert_eq!(e.step(), Step::Moved);
    a.answer.set(Step::Waits);
    assert_eq!(e.step(), Step::Waits);
}

#[test]
fn evaluation_advances_each_node_once_inputs_first() {
    let l = log();
    let a = node("a", l, &[]);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[a]);
    let d = node("d", l, &[b, c]);
    assert_eq!(evaluate(&[d]), 4);
    assert_eq!(*l.borrow(), ["a", "b", "c", "d"]);
    assert!(d.ready());
}

/// An exit code for tests: known when set.
struct Code(Cell<Option<u32>>);

impl Node for Code {
    fn ready(&self) -> bool {
        self.0.get().is_some()
    }
}

impl ExitCode for Code {
    fn status(&self) -> Option<u32> {
        self.0.get()
    }
}

fn code() -> &'static Code {
    Box::leak(Box::new(Code(Cell::new(None))))
}

#[test]
fn first_failure_is_the_first_in_order() {
    let (a, b) = (code(), code());
    let f = FirstFailure::new(&[a, b]);
    assert_eq!(f.status(), None);
    a.0.set(Some(0));
    assert_eq!(f.status(), None); // b unknown yet
    b.0.set(Some(3));
    assert_eq!(f.status(), Some(3));
    // A failure is known while a source after it is unknown...
    let (c, d) = (code(), code());
    c.0.set(Some(2));
    assert_eq!(FirstFailure::new(&[c, d]).status(), Some(2));
    // ...not while one before it is: that one may fail too, and its code
    // is the one, whichever failed first.
    let before = FirstFailure::new(&[d, c]);
    assert_eq!(before.status(), None);
    d.0.set(Some(1));
    assert_eq!(before.status(), Some(1));
    let (g, h) = (code(), code());
    h.0.set(Some(2));
    g.0.set(Some(0));
    assert_eq!(FirstFailure::new(&[g, h]).status(), Some(2));
    // All 0: 0.
    let e = code();
    e.0.set(Some(0));
    assert_eq!(FirstFailure::new(&[a, e]).status(), Some(0));
}

#[test]
fn failures_names_what_failed() {
    let l = log();
    let a = node("a", l, &[]);
    a.fails.set(true);
    let b = node("b", l, &[]);
    let mut list = List::new();
    walk(&[a, b], &mut list);
    let mut said: Vec<String> = Vec::new();
    failures(&list, &mut |why| said.push(why.to_string()));
    assert_eq!(said, ["a failed"]);
}

/// An exit code that waits for a node, without a code of its own (a run
/// whose input is that node, never executed).
struct After(&'static T);

impl Node for After {
    fn ready(&self) -> bool {
        false
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl ExitCode for After {
    fn status(&self) -> Option<u32> {
        None
    }
}

#[test]
fn a_failure_passes_down_and_is_named_once() {
    let l = log();
    let a = node("a", l, &[]);
    a.fails.set(true);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[b]);
    evaluate(&[c]);
    assert!(l.borrow().is_empty()); // settled: none advances
    assert!(a.failed() && b.failed() && c.failed());
    let mut list = List::new();
    walk(&[c], &mut list);
    let mut said: Vec<String> = Vec::new();
    failures(&list, &mut |why| said.push(why.to_string()));
    assert_eq!(said, ["a failed"]);
    // Computed, not stored: once the input is ready, nothing is behind it.
    a.ready.set(true);
    assert!(!b.failed() && !c.failed());
    evaluate(&[c]);
    assert!(c.ready());
}

/// A node failed while its inputs are ready (a run whose startup was
/// aborted) isn't advanced: one that moved each time would keep every
/// step moving, and a wait, answered after a step that moved nothing,
/// would never answer.
#[test]
fn a_failed_node_is_not_advanced() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::MovedOn);
    a.fails.set(true);
    let e = evaluator(&[a]);
    assert_eq!(e.step(), Step::Waits);
    assert!(l.borrow().is_empty());
    // Once it no longer fails, it advances.
    a.fails.set(false);
    assert_eq!(e.step(), Step::Moved);
    assert_eq!(*l.borrow(), ["a"]);
}

#[test]
fn an_exit_code_behind_a_failure_is_known() {
    let l = log();
    let a = node("a", l, &[]);
    a.fails.set(true);
    let behind: &'static After = Box::leak(Box::new(After(a)));
    let ok = code();
    ok.0.set(Some(0));
    assert_eq!(status_of(behind), Some(BEHIND_FAILURE));
    assert_eq!(
        FirstFailure::new(&[ok, behind]).status(),
        Some(BEHIND_FAILURE)
    );
    // Not behind anything once a is ready.
    a.ready.set(true);
    assert_eq!(status_of(behind), None);
}

#[test]
fn evaluator_remembers_waiting_outside() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::WaitsOutside);
    let e: Evaluator = Evaluator::new();
    e.goal(a);
    assert_eq!(e.step(), Step::WaitsOutside);
    assert!(e.waits_outside());
    // A step that moves keeps what the last one that didn't said.
    let b = node("b", l, &[]);
    e.goal(b);
    assert_eq!(e.step(), Step::Moved);
    assert!(e.waits_outside());
    // One that moves nothing and doesn't wait outside clears it.
    a.answer.set(Step::Waits);
    assert_eq!(e.step(), Step::Waits);
    assert!(!e.waits_outside());
    a.fails.set(true);
    let mut said: Vec<String> = Vec::new();
    e.failures(&mut |why| said.push(why.to_string()));
    assert_eq!(said, ["a failed"]);
}

/// A node that, advancing, makes another a goal (a library node asked
/// for by what advances, as the downloads are).
struct Adds {
    evaluator: &'static Evaluator,
    other: &'static T,
    done: Cell<bool>,
}

impl Node for Adds {
    fn ready(&self) -> bool {
        self.done.get()
    }
    fn advance(&self) -> Step {
        self.evaluator.goal(self.other);
        self.done.set(true);
        Step::Moved
    }
}

#[test]
fn evaluator_takes_goals_made_while_advancing() {
    let l = log();
    let e: &'static Evaluator = Box::leak(Box::new(Evaluator::new()));
    let other = node("other", l, &[]);
    e.goal(Box::leak(Box::new(Adds {
        evaluator: e,
        other,
        done: Cell::new(false),
    })));
    assert_eq!(e.step(), Step::Moved); // Adds
    assert_eq!(e.step(), Step::Moved); // the goal it made
    assert_eq!(*l.borrow(), ["other"]);
    assert_eq!(e.step(), Step::Waits);
}

#[test]
fn step_goes_on_past_a_node_that_settled() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::MovedOn);
    a.settles.set(true);
    let b = node("b", l, &[a]);
    let c = node("c", l, &[]);
    let e = evaluator(&[b, c]);
    // a settled (ready now): b, after it, is asked in the same step and
    // moves; the step ends there, before c.
    assert_eq!(e.step(), Step::Moved);
    assert_eq!(*l.borrow(), ["a", "b"]);
}

#[test]
fn a_step_cut_short_goes_on_where_it_stopped() {
    let l = log();
    let nodes = ["a", "b", "c"].map(|n| {
        let t = node(n, l, &[]);
        t.answer.set(Step::Waits);
        t
    });
    let e: Evaluator = Evaluator::new();
    for t in nodes {
        e.goal(t);
    }
    // Out of time after each node: a slice asks one.
    let always = |_| true;
    assert_eq!(e.step_for(0, &always), None);
    assert_eq!(e.step_for(0, &always), None);
    assert_eq!(e.step_for(0, &always), Some(Step::Waits));
    assert_eq!(*l.borrow(), ["a", "b", "c"]);
}

#[test]
fn a_change_between_slices_asks_every_node_again() {
    let l = log();
    let nodes = ["a", "b", "c"].map(|n| {
        let t = node(n, l, &[]);
        t.answer.set(Step::Waits);
        t
    });
    let e: Evaluator = Evaluator::new();
    for t in nodes {
        e.goal(t);
    }
    let always = |_| true;
    assert_eq!(e.step_for(0, &always), None); // a
    // A process ended: a, asked before, may move now.
    nodes[0].answer.set(Step::Moved);
    assert_eq!(e.step_for(1, &always), None); // b
    assert_eq!(e.step_for(1, &always), None); // c
    assert_eq!(e.step_for(1, &always), Some(Step::Moved)); // a, again
    assert_eq!(*l.borrow(), ["a", "b", "c", "a"]);
    // The next step starts a round at the first node.
    assert_eq!(e.step_for(1, &|_| false), Some(Step::Waits));
    assert_eq!(*l.borrow(), ["a", "b", "c", "a", "b", "c"]);
}

#[test]
fn a_walk_between_slices_leaves_the_round_its_list() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::Waits);
    let b = node("b", l, &[]);
    let g = node("g", l, &[a, b]);
    let e: Evaluator = Evaluator::new();
    e.goal(g);
    assert_eq!(e.step_for(0, &|_| true), None); // a, of [a, b, g]
    // The same nodes in another order: a dashboard's walk lists [b, a, g].
    *g.inputs.borrow_mut() = vec![b as &'static dyn Node, a];
    let mut listed = Vec::new();
    e.needed(&mut |n| listed.push(name_of(n)));
    assert_eq!(listed, ["b", "a", "g"]);
    // The round goes on over its own list: b, which moves, is asked.
    assert_eq!(e.step_for(0, &|_| false), Some(Step::Moved));
    assert_eq!(*l.borrow(), ["a", "b"]);
}

#[test]
fn a_goal_made_between_slices_is_walked_into_the_round() {
    let l = log();
    let [a, b, c] = ["a", "b", "c"].map(|n| {
        let t = node(n, l, &[]);
        t.answer.set(Step::Waits);
        t
    });
    let e: Evaluator = Evaluator::new();
    e.goal(a);
    e.goal(b);
    let always = |_| true;
    assert_eq!(e.step_for(0, &always), None); // a
    // Without a new goal the round goes on over its walk; with one, the
    // goals are walked again and every node is asked.
    e.goal(c);
    assert_eq!(e.step_for(0, &always), None); // b
    assert_eq!(e.step_for(0, &always), None); // c
    assert_eq!(e.step_for(0, &always), Some(Step::Waits)); // a, again
    assert_eq!(*l.borrow(), ["a", "b", "c", "a"]);
}

#[test]
fn a_slice_is_told_which_nodes_moved() {
    let l = log();
    let [a, b, c] = ["a", "b", "c"].map(|n| node(n, l, &[]));
    a.answer.set(Step::MovedOn);
    b.answer.set(Step::Waits);
    c.answer.set(Step::MovedOn);
    c.settles.set(true);
    let e: Evaluator = Evaluator::new();
    for t in [a, b, c] {
        e.goal(t);
    }
    // Asked after each node but the last: a moved, b didn't.
    let told = RefCell::new(Vec::new());
    let record = |moved| {
        told.borrow_mut().push(moved);
        false
    };
    assert_eq!(e.step_for(0, &record), Some(Step::Moved));
    assert_eq!(*told.borrow(), [true, false]);
}

#[test]
fn a_dropped_goal_is_not_asked() {
    let l = log();
    let [a, b, c] = ["a", "b", "c"].map(|n| {
        let t = node(n, l, &[]);
        t.answer.set(Step::Waits);
        t
    });
    let e: Evaluator = Evaluator::new();
    e.goal(a);
    e.goal(b);
    let always = |_| true;
    assert_eq!(e.step_for(0, &always), None); // a
    // As many goals as before, but others: the round's list is walked
    // again, without b.
    e.drop_goal(b);
    e.goal(c);
    assert_eq!(e.step_for(0, &always), None); // c
    assert_eq!(e.step_for(0, &always), Some(Step::Waits)); // a
    assert_eq!(*l.borrow(), ["a", "c", "a"]);
}

/// A node that notes the pass it's asked in, each time.
struct Seen {
    answer: Cell<Step>,
    seen: RefCell<Vec<Option<u64>>>,
}

impl Node for Seen {
    fn ready(&self) -> bool {
        self.seen.borrow_mut().push(pass());
        false
    }
    fn advance(&self) -> Step {
        self.answer.get()
    }
}

fn seen(answer: Step) -> &'static Seen {
    Box::leak(Box::new(Seen {
        answer: Cell::new(answer),
        seen: RefCell::new(Vec::new()),
    }))
}

/// The pass each of `nodes` was last asked in.
fn last_seen(nodes: &[&Seen]) -> Vec<Option<u64>> {
    nodes
        .iter()
        .map(|n| *n.seen.borrow().last().unwrap())
        .collect()
}

#[test]
fn a_pass_is_under_way_in_a_step_and_in_pass_only() {
    assert_eq!(pass(), None);
    let a = seen(Step::Waits);
    let e = evaluator(&[a]);
    e.step();
    assert!(last_seen(&[a])[0].is_some());
    assert!(in_pass(0, pass).is_some());
    assert_eq!(pass(), None);
}

#[test]
fn an_advance_that_waits_leaves_the_pass_as_it_was() {
    // a waits: b, asked after a's advance, sees a's pass. c moves: d,
    // after it in the next step, sees another.
    let (a, b) = (seen(Step::Waits), seen(Step::Waits));
    let e = evaluator(&[a, b]);
    assert_eq!(e.step(), Step::Waits);
    let [pa, pb] = last_seen(&[a, b])[..] else {
        unreachable!()
    };
    assert_eq!(pa, pb);
    let (c, d) = (seen(Step::MovedOn), seen(Step::Waits));
    let e = evaluator(&[c, d]);
    assert_eq!(e.step(), Step::Moved);
    let [pc, pd] = last_seen(&[c, d])[..] else {
        unreachable!()
    };
    assert_ne!(pc, pd);
}

#[test]
fn in_pass_goes_on_with_the_last_step_unless_something_changed() {
    let a = seen(Step::Waits);
    let e = evaluator(&[a]);
    assert_eq!(e.step_for(5, &|_| false), Some(Step::Waits));
    let step = last_seen(&[a])[0];
    // Nothing moved, no change from outside: the step's pass, its
    // answers kept.
    assert_eq!(in_pass(5, pass), step);
    assert_eq!(in_pass(5, pass), step);
    // A change from outside: a new one.
    assert_ne!(in_pass(6, pass), step);
    // A step that moved: a new one too.
    let b = seen(Step::MovedOn);
    let e = evaluator(&[b]);
    assert_eq!(e.step_for(5, &|_| false), Some(Step::Moved));
    let moved = last_seen(&[b])[0];
    assert_ne!(in_pass(5, pass), moved);
}

#[test]
fn a_named_first_failure_is_a_group_of_its_codes() {
    let (a, b) = (code(), code());
    let named = FirstFailure::named("checks", &[a, b]);
    let (name, parts) = named.group().unwrap();
    assert_eq!(name, "checks");
    let addresses = |ns: &[&'static dyn Node]| ns.iter().map(|&n| address(n)).collect::<Vec<_>>();
    assert_eq!(addresses(&parts), addresses(&[a, b]));
    assert!(FirstFailure::new(&[a, b]).group().is_none());
}

#[test]
#[should_panic(expected = "no sources")]
fn first_failure_takes_at_least_one_code() {
    FirstFailure::new(&[]);
}

#[test]
#[should_panic(expected = "drop_goal: not a goal")]
fn dropping_what_isnt_a_goal_panics() {
    let e = evaluator(&[]);
    e.drop_goal(code());
}

#[test]
fn a_goal_made_twice_stays_one_until_dropped_twice() {
    let l = log();
    let a = node("a", l, &[]);
    a.answer.set(Step::Waits);
    let e = evaluator(&[a, a]);
    e.drop_goal(a);
    e.step();
    assert_eq!(*l.borrow(), ["a"]);
    e.drop_goal(a);
    e.step();
    assert_eq!(*l.borrow(), ["a"]);
}

#[test]
fn an_answer_is_kept_for_the_pass_only() {
    let kept: InPass<u32> = InPass::new();
    let asked = Cell::new(0);
    let ask = || {
        asked.set(asked.get() + 1);
        asked.get()
    };
    // Outside a pass: asked each time.
    assert_eq!((kept.get(ask), kept.get(ask)), (1, 2));
    in_pass(0, || {
        assert_eq!((kept.get(ask), kept.get(ask)), (3, 3));
        kept.forget();
        assert_eq!(kept.get(ask), 4);
    });
    // Another pass: asked again.
    in_pass(1, || assert_eq!(kept.get(ask), 5));
}
