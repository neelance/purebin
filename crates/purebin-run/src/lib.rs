//! The build engine: tools, their runs, and the graph's evaluator
//! ([`graph`], [`wait`]).
//!
//! A [`Tool`] is a chain of stages: a program, the harness's setup for
//! its processes, and what each execution mounts, each stage adding one
//! thing. A [`Run`] is a stage with given arguments. An execution is a
//! process doing a run; a run answered from the action cache needs none.
//! A tool's executions are pooled: each worker reuses one image of the
//! program, and gives its run the result when the process exits.
//!
//! A server is a run whose execution doesn't end
//! (`k.serve(purebin_run::wait(run))`). Its clients see it through
//! [`Run::execution_ready`] and [`Run::identity`], as `purebin_net`'s
//! `Net::serving` does.
//!
//! **Two outputs.** A run's exit status
//! ([`Run::status`]) is known once it has finished,
//! whatever the status. Its output tree ([`Run::output`]) is ready only
//! after a success. A run that mounts a failed run's output is behind a
//! failure (`purebin_graph::Node::failed`, computed, never stored): it
//! doesn't execute until a change makes that run succeed, and its exit
//! code is 105. To go on with the last good tree instead, mount
//! [`last_ready`](purebin_posix::fs::last_ready) of it: it fails only
//! before its input was ever ready. Combined exit codes
//! ([`first_failure`]) and a map's tree ([`tree`]) report a failure at
//! once, and a kernel exiting with 105 names the failures first.
//!
//! **The engine** decides whether a run needs an execution. The plain
//! engine, the default, always executes. The action cache
//! (`purebin_cache`, chosen in setup with `cache.use_for_runs()`) answers
//! from a stored execution whose reads still hold, or waits for an
//! execution with the same key already in flight. A named input (a store
//! path: [`Tree::named`]) is compared by identity while the run decides,
//! so it's fetched only if the run must execute.
//!
//! **What isn't a file.** A run can depend on a [`Value`] too
//! ([`Tool::depends_on`]): the state of the [`world()`], what a server
//! answers. It's part of the run's key, so it counts whatever the program
//! read.
//!
//! **Holding a result.** A run keeps its result while it's held
//! ([`Hold`]): by the harness, which holds every run it asks for for good,
//! by a map whose layer it is, or by a held run that reads it, so a chain is
//! held as a whole. With its last hold gone (a map's evaluation no longer
//! needs it), it lets go of its result and of its inputs; asked for again,
//! it decides again.
//!
//! A run's result (its exit status and output tree) is what the action
//! cache keeps, so the harness makes it deterministic: the same inputs
//! give the same result. Programs see the real time and randomness
//! (`purebin_machine`'s principles), so a tool whose output would carry
//! them is given what keeps it stable (a fixed date, a seed, an output
//! without timestamps). Terminal output isn't part of the result.

#![no_std]

extern crate alloc;

pub(crate) mod engine;
pub mod execution;
pub mod graph;
mod tool;
mod value;
pub mod wait;
mod world;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::task::Poll;
use core::{fmt, iter, mem, ptr, str};

pub use engine::{Answer, Engine, RunKey, Shape, StageKey, use_engine};
use execution::{Execution, State as ExecutionState, TERMINAL_KEPT};
use purebin_graph::{Node, Step};
use purebin_machine::process::dynamic_loader;
use purebin_machine::{Failure, KernelLocked, clock, hash};
use purebin_posix::fs;
use purebin_posix::fs::{
    Held, Hold, Lost, Mounted, ReadSet, Reads, Subtree, Tree, Use, Var,
};
use tool::Worker;
pub use tool::{Tool, mapping};
pub use value::Value;
pub use wait::{first_failure, shown, tree, until, wait};
pub use world::{World, world};

/// The default wait (ms) before an aborted execution is retried. It doubles
/// with each abort in a row, up to [`RETRY_MAX_MS`]; a tool can set it
/// ([`Tool::retry_backoff`]).
pub const RETRY_FIRST_MS: u64 = 5_000;
/// The default longest wait (ms) before a retry.
pub const RETRY_MAX_MS: u64 = 60_000;
/// The default number of retries after an abort: with the default waits,
/// the last comes about two minutes after the first abort.
pub const RETRIES: u32 = 5;

/// The wait (ms) after the `n`th abort in a row, counting from 1.
fn retry_wait(n: u32, first: u64, max: u64) -> u64 {
    (first << n.saturating_sub(1).min(8)).min(max)
}

/// Milliseconds since boot.
pub(crate) fn now_ms() -> u64 {
    clock::uptime_ns() / 1_000_000
}

/// An input of a run, mounted by one of its tool's stages: any
/// variable, such as a tree, another run's output or a host directory.
#[derive(Clone, Copy)]
pub struct In(&'static dyn Var);

impl In {
    /// The variable it is: for a map, which overlays the variables its
    /// mapping returns.
    #[doc(hidden)]
    pub fn var(self) -> &'static dyn Var {
        self.0
    }

    /// True if its tree is named ([`Tree::named`]: a store path, or a
    /// directory in one). What a run reads of a named tree is known by
    /// identity before the contents are here, so the run decides without
    /// them and needs them only to execute.
    fn named(self) -> bool {
        self.0.tree().name().is_some()
    }

    /// True if the read set `set` still holds for it.
    fn holds(self, set: &ReadSet) -> bool {
        set.holds_in(self.0)
    }

    /// Identifies the variable: [`Tool::mount`] gives the same stage
    /// when asked again with the same input.
    #[doc(hidden)]
    pub fn id(self) -> usize {
        self.0 as *const dyn Var as *const () as usize
    }
}

/// A tree, as a variable that always holds it.
impl From<Tree> for In {
    fn from(tree: Tree) -> In {
        In(tree.var())
    }
}

/// Panics for a mounted file system (`/dev`): only variables are inputs.
impl From<Mounted> for In {
    fn from(m: Mounted) -> In {
        match m.var() {
            Some(v) => In(v),
            None => panic!(
                "a run's input is a variable (a tree, a run's output, a host directory's snapshots), not a file system"
            ),
        }
    }
}

impl From<&'static dyn Var> for In {
    fn from(v: &'static dyn Var) -> In {
        In(v)
    }
}

impl<T: Var + 'static> From<&'static T> for In {
    fn from(v: &'static T) -> In {
        In(v)
    }
}

/// What a run's tool's inputs and values are at one moment.
#[derive(Clone, PartialEq, Default)]
struct Given {
    /// Each input's tree's version ([`Tree::version`]). A named tree's
    /// comes from its name, so fetching its contents doesn't change it.
    trees: Vec<[u8; 32]>,
    /// Each value ([`Value::value`]).
    values: Vec<Option<String>>,
}

impl Given {
    fn values_known(&self) -> bool {
        self.values.iter().all(Option::is_some)
    }
}

enum State {
    /// The engine is to be asked (again).
    Asking,
    /// Ask again once this node is ready: an execution with the same key,
    /// the engine's lookup, or the inputs' contents.
    Waiting(&'static dyn Node),
    /// Nothing stored holds, so it must execute. It waits for its inputs'
    /// contents (named inputs are fetched only now), its binary, and room
    /// for another execution.
    Fetching,
    Running(&'static Worker),
    /// A startup's execution, stopped at its read of descriptor 3: what
    /// its stage's executions continue.
    Stopped(tool::Taken),
    /// Its execution was aborted and is retried after a backoff
    /// ([`graph::retry_at`]): no result, waiting for the outside (the time).
    Backoff,
    /// Exit status (an aborted execution's is
    /// [`Failure::ABORTED`](purebin_machine::Failure::ABORTED): one not to
    /// be retried, or the last retry's) and output.
    Ended(u32, Tree),
}

/// A tool with given arguments and inputs, as a node. It's ready once it
/// has its exit status and output for its inputs as they are; its output
/// ([`output`](Run::output)) is ready only after a success.
///
/// When its inputs change and what its result read still holds, the result
/// stands. Otherwise it asks the engine again, and the tool executes only
/// on a miss (named inputs are fetched only then). An execution in flight
/// is cancelled when something it has read changes. An execution the
/// kernel aborted is retried after a backoff ([`Tool::retry_backoff`]):
/// an abort isn't a result of its inputs, so meanwhile it isn't ready and
/// a wait for it goes on. After the last retry, or for an abort not to be
/// retried (a call the kernel doesn't serve), the abort is its result
/// ([`Failure::ABORTED`](purebin_machine::Failure::ABORTED)), until what it
/// read changes. One aborted because an input lost a file that its
/// producer makes again ([`Var::lost`]) decides again at once.
///
/// A stage made by [`Tool::start`] has a run of its own, its *startup*:
/// it executes the stage with `start`'s arguments up to its first read of
/// descriptor 3, where its process stops, a frozen domain its stage's
/// executions are clones of. Its value is that domain, or its exit if it
/// exits first, which can't be stored: it never asks the engine. Its
/// stage's runs hold it while they're held, and wait for it to execute.
/// A startup that can't be stopped is aborted, and its runs are behind
/// that failure.
pub struct Run {
    tool: &'static Tool,
    stage: &'static StageKey,
    argv: Vec<String>,
    /// True for a startup.
    stops: bool,
    /// The startup whose domain its executions continue: its stage's, for
    /// a run below [`Tool::start`]; for a startup, the one above it, if it
    /// is below another `start`.
    continues: Option<&'static Run>,
    /// A startup's process is being stopped (where) while its threads
    /// leave other cores: its shape's idle asks again.
    stopping: Cell<Option<tool::StopsAt>>,
    state: RefCell<State>,
    /// The inputs and values its state is for.
    seen: RefCell<Option<Given>>,
    /// Its readiness and whether it failed, kept for the revision.
    kept_ready: purebin_graph::Kept<bool>,
    kept_failed: purebin_graph::Kept<bool>,
    /// How many holds it has ([`Hold`]): its consumers', a map's whose
    /// layer it is, the harness's. With none, it drops its result and asks
    /// the engine again when asked for again.
    holds: Cell<u32>,
    /// While held: the holds on its inputs, so they keep their results.
    inputs_held: RefCell<Vec<Hold>>,
    /// True once the harness asked for it (outside a mapping): it holds
    /// it for good.
    pinned: Cell<bool>,
    /// Itself as `&'static`, which `&self` methods hand to workers and
    /// nodes.
    me: OnceCell<&'static Run>,
    output: OnceCell<&'static RunOutput>,
    binary: OnceCell<&'static Binary>,
    /// [`binary_here`](Self::binary_here) found it's here, for the inputs it
    /// is waiting to execute with: a run may wait long for room, and is asked
    /// at every step.
    binary_found: Cell<bool>,
    contents: OnceCell<&'static Contents>,
    executions: Cell<u32>,
    cancels: Cell<u32>,
    /// The path whose change cancelled the last execution, and when (ms
    /// since boot): the next execution's cause.
    next_cause: RefCell<Option<(Vec<u8>, u64)>>,
    /// Executions aborted to be retried in a row, for these inputs.
    aborts: Cell<u32>,
    hits: Cell<u32>,
    /// Deciding again because something it read changed (not its first
    /// decision): a hit is logged then, like an execution, so an edit
    /// answered from the cache shows. (A result that still holds, nothing
    /// it read changed, isn't: a map's thousands of runs would each say
    /// so.)
    again: Cell<bool>,
    goods: Cell<u32>,
    /// The last output with exit status 0: what its [`RunOutput`] holds.
    good: RefCell<Tree>,
    /// Its output lost a file ([`lost`](Run::lost)), and it has no new
    /// result yet.
    lost: Cell<bool>,
    last: RefCell<Execution>,
    /// What its result read of each input. Changes
    /// elsewhere in an input leave the result standing.
    read: RefCell<Vec<Option<ReadSet>>>,
    /// The inputs and values when the current (or last) execution started:
    /// its [`identity`](Run::identity) while it runs.
    started_with: RefCell<Given>,
    /// When its current (or last) execution started (ms since boot).
    started_ms: Cell<u64>,
}

impl Run {
    /// Its exit status and output, once it's ready. The run keeps the raw
    /// code (its state, the action cache); this is where it becomes a
    /// [`Failure`].
    #[doc(hidden)]
    pub fn outcome(&self) -> Option<(Result<(), Failure>, Tree)> {
        if !self.ready() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => {
                Some((purebin_machine::exit::status(*status), out.clone()))
            }
            _ => None,
        }
    }

    /// Its [`outcome`](Self::outcome) with its whole output here
    /// ([`Tree::whole`]), for a node that reads it; until then, the node's
    /// step. One that can't be had is made again. (A harness:
    /// [`tree`](crate::tree).)
    #[doc(hidden)]
    pub fn whole_outcome(&self) -> Result<(Result<(), Failure>, Tree), Step> {
        let (status, output) = self.outcome().ok_or(Step::Waits)?;
        match output.whole() {
            Poll::Pending => Err(Step::WaitsOutside),
            Poll::Ready(Ok(())) => Ok((status, output)),
            Poll::Ready(Err(Lost)) => {
                self.lost();
                Err(Step::Moved)
            }
        }
    }

    /// Its output as a variable, ready once the run is ready and succeeded.
    /// `run.into()` gives the same, as an input or a mount.
    pub fn output(&'static self) -> &'static RunOutput {
        self.output
            .get_or_init(|| Box::leak(Box::new(RunOutput(self))))
    }

    /// `worker`'s execution ended with `result` (exit status, output): the
    /// run's result, unless the run has asked again since (its inputs
    /// changed).
    fn ran(&self, worker: &'static Worker, result: (u32, Tree)) {
        let mine = matches!(*self.state.borrow(), State::Running(w) if ptr::eq(w, worker));
        if mine {
            self.ended(result.0, result.1);
        }
    }

    /// `worker`'s execution ended without a result, because an input lost
    /// a file that its producer makes again: decide again.
    fn again(&self, worker: &'static Worker) {
        if matches!(*self.state.borrow(), State::Running(w) if ptr::eq(w, worker)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.state_changed();
        }
    }

    /// Sets its result. An execution aborted to be retried has none while
    /// its tool has retries left: the run waits for its backoff
    /// ([`State::Backoff`]).
    fn ended(&self, status: u32, out: Tree) {
        let aborted = matches!(self.last.borrow().state, ExecutionState::Aborted(a) if a.retry);
        let n = if aborted { self.aborts.get() + 1 } else { 0 };
        self.aborts.set(n);
        let (first, max, retries) = self.tool.retry;
        if aborted && n <= retries {
            *self.state.borrow_mut() = State::Backoff;
            self.state_changed();
            let me = *self.me.get().expect("a run knows itself");
            graph::retry_at(now_ms() + retry_wait(n, first, max), me);
            return;
        }
        if status == 0 {
            *self.good.borrow_mut() = out.clone();
            self.goods.set(self.goods.get() + 1);
        }
        *self.state.borrow_mut() = State::Ended(status, out);
        if self.lost.replace(false) {
            fs::made_again();
        }
        self.state_changed();
        if self.holds.get() == 0 {
            // Released while it executed: stored, but nothing keeps it.
            self.drop_result();
        }
    }

    /// Its state changed: counted as a change from outside the graph, so
    /// what it and its readers kept doesn't hold
    /// ([`purebin_graph::revision`]). In an advance that's a move anyway;
    /// outside one (an execution ends, a result is dropped or lost) a
    /// reading before the next step would otherwise keep the answer from
    /// before.
    pub(crate) fn state_changed(&self) {
        purebin_machine::subsystem::changed();
    }

    /// What its result read: one set per input, `None` for a
    /// mount a label covers (a cache hit has no set for it).
    fn read(&self, sets: Vec<Option<ReadSet>>) {
        *self.read.borrow_mut() = sets;
    }

    /// True for an input a label covers ([`Tool::mounts_identity`]): what
    /// its result read of it doesn't decide whether the result holds.
    fn covers(&self, input: usize) -> bool {
        input < self.stage.covered
    }

    /// For a startup: its value is a domain to continue, a stopped
    /// process (one that ended is aborted: [`domain_failed`]).
    ///
    /// [`domain_failed`]: Self::domain_failed
    fn has_domain(&self) -> bool {
        matches!(*self.state.borrow(), State::Stopped(_))
    }

    /// For a startup: it was aborted and won't be retried until what it
    /// read changes (it couldn't be stopped, say), so its runs are behind
    /// that failure. One to be retried is waited for.
    fn domain_failed(&self) -> bool {
        self.ready()
            && matches!(self.last.borrow().state, ExecutionState::Aborted(a) if !a.retry)
            && matches!(*self.state.borrow(), State::Ended(..))
    }

    /// True if what its result read of every input still holds: the result
    /// stands for the inputs as they are.
    fn still_holds(&self) -> bool {
        self.tool.inputs
            .iter()
            .zip(self.read.borrow().iter())
            .enumerate()
            .all(|(n, (input, seen))| match seen {
                _ if self.covers(n) => true,
                Some(set) => input.holds(set),
                None => false,
            })
    }

    /// Its execution wrote `bytes` to the terminal; the last
    /// [`TERMINAL_KEPT`] bytes are kept.
    fn wrote(&self, bytes: &[u8]) {
        let mut last = self.last.borrow_mut();
        last.terminal.extend_from_slice(bytes);
        if last.terminal.len() > TERMINAL_KEPT {
            let cut = last.terminal.len() - TERMINAL_KEPT * 3 / 4;
            last.terminal.drain(..cut);
            last.dropped += cut;
        }
    }

    /// How often it was executed (the engine had nothing that held).
    pub fn executions(&self) -> u32 {
        self.executions.get()
    }

    /// How often a stored execution was its result.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// How often an execution was cancelled: something it had read
    /// changed while it ran (each was followed by another).
    pub fn cancels(&self) -> u32 {
        self.cancels.get()
    }

    /// True while its execution was aborted and its retry is to come: it
    /// has no result meanwhile.
    pub fn retrying(&self) -> bool {
        matches!(*self.state.borrow(), State::Backoff)
    }

    /// Its backoff is over ([`graph::retry_at`]): it asks again, if it
    /// still waits for it (an input changed meanwhile: it asked then).
    pub(crate) fn retry(&self) {
        if matches!(*self.state.borrow(), State::Backoff) {
            purebin_machine::klog!("{}: retrying `{}` (aborted)", self.name(), self.label());
            *self.state.borrow_mut() = State::Asking;
            self.state_changed();
        }
    }

    /// How often it got a good output (exit status 0), executed or from
    /// the engine: how often its readers saw a new output, changed or not.
    pub fn publishes(&self) -> u32 {
        self.goods.get()
    }

    /// Its last execution: one that happened, or one the engine had kept
    /// (`cached`).
    pub fn last_execution(&self) -> Execution {
        self.last.borrow().clone()
    }

    /// True while an execution runs and nothing it has read, and no value
    /// it depends on, has changed: a server serving its current inputs,
    /// not one about to be cancelled.
    pub fn execution_ready(&self) -> bool {
        matches!(*self.state.borrow(), State::Running(w) if w.changed().is_none())
            && self.started_with.borrow().values == self.values()
    }

    /// A hash of what its result depends on: its key (tool, arguments,
    /// environment, label), its inputs' tree hashes (every mount, the
    /// binary's among them) and the values it depends on. While it executes,
    /// the inputs are those the execution started with, so a change the
    /// execution didn't read leaves the identity as it is. Same identity,
    /// same result: a server serves the same answers (`purebin_net`'s
    /// `Serving`). `None` while an input isn't ready or a value isn't known.
    pub fn identity(&self) -> Option<String> {
        let running = matches!(*self.state.borrow(), State::Running(_));
        if !running && !purebin_graph::inputs_ready(self) {
            return None;
        }
        let given = if running {
            self.started_with.borrow().clone()
        } else {
            self.given()
        };
        if !given.values_known() {
            return None;
        }
        let mut text = alloc::format!(
            "{}\0{}\0{}\0{:?}\0",
            self.stage.tool,
            self.argv.join("\0"),
            self.stage.env.join("\0"),
            self.stage.identity
        );
        for h in &given.trees {
            text.push('\0');
            text += &hash::hex(h);
        }
        for v in given.values.iter().flatten() {
            text.push('\0');
            text += v;
        }
        Some(hash::hex(&hash::sha256(text.as_bytes())))
    }

    /// What its result read, one line per observation, with its mount
    /// point; while it executes, what the execution has read so far.
    pub fn last_reads(&self) -> Vec<String> {
        if let State::Running(w) = *self.state.borrow() {
            return w.read_lines();
        }
        self.result_read_sets(|at, set| set.lines(at))
            .into_iter()
            .flatten()
            .collect()
    }

    /// How many lines [`last_reads`](Self::last_reads) has, without making
    /// them (a run reads up to hundreds of thousands of paths).
    pub fn last_reads_count(&self) -> usize {
        if let State::Running(w) = *self.state.borrow() {
            return w.read_count();
        }
        self.result_read_sets(|_, set| set.count())
            .into_iter()
            .sum()
    }

    /// `each` of its result's read sets, with its mount point.
    fn result_read_sets<T>(&self, each: impl Fn(&str, &ReadSet) -> T) -> Vec<T> {
        let read = self.read.borrow();
        self.tool
            .shape
            .points
            .iter()
            .map(|(at, _)| *at)
            .zip(read.iter())
            .filter_map(|(at, set)| set.as_ref().map(|set| each(at, set)))
            .collect()
    }

    /// What reports and the dashboard call it: its tool's name
    /// ([`Tool::named`], [`Tool::names_runs`]), by default the binary's
    /// file name.
    pub fn name(&self) -> String {
        self.tool.run_name(&self.argv)
    }

    /// The dashboard lists it after the others ([`Tool::shown_last`]).
    pub fn shown_last(&self) -> bool {
        self.tool.last
    }

    /// A file of its output can't be had (the engine's copy is gone): it
    /// drops its result and decides again; consumers wait meanwhile.
    /// Always true: it will make its output again.
    #[doc(hidden)]
    pub fn lost(&self) -> bool {
        if matches!(*self.state.borrow(), State::Ended(..)) {
            purebin_machine::klog!(
                "{}: `{}`'s output lost a file: deciding again",
                self.name(),
                self.label()
            );
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.lost.set(true);
            self.state_changed();
        }
        true
    }

    /// The harness asked for it: it holds it for good.
    pub(crate) fn pin(&'static self) {
        if !self.pinned.replace(true) {
            mem::forget(Hold::new(self));
        }
    }

    /// Lets go of its result, if it has one: asked for again, it asks the
    /// engine again.
    fn drop_result(&self) {
        if matches!(*self.state.borrow(), State::Ended(..) | State::Stopped(_)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.state_changed();
            *self.good.borrow_mut() = Tree::empty();
        }
    }

    /// Its arguments, as a command line (for messages); a startup's says
    /// it is one.
    pub fn label(&self) -> String {
        let line = self.argv.join(" ");
        if self.stops {
            alloc::format!("{line} (startup)")
        } else {
            line
        }
    }

    /// True if [`given`](Self::given) is what it saw: asked of every run at
    /// each step, so it allocates nothing for a run without values.
    fn saw_inputs_as_they_are(&self) -> bool {
        self.seen.borrow().as_ref().is_some_and(|seen| {
            seen.trees.len() == self.tool.inputs.len()
                && seen
                    .trees
                    .iter()
                    .zip(&self.tool.inputs)
                    .all(|(h, i)| *h == i.var().tree().digest())
                && seen.values == self.values()
        })
    }

    /// Its inputs and values now.
    fn given(&self) -> Given {
        Given {
            trees: self.tool.inputs.iter().map(|i| i.var().tree().digest()).collect(),
            values: self.values(),
        }
    }

    fn values(&self) -> Vec<Option<String>> {
        self.tool.values.iter().map(|v| v.value()).collect()
    }

    /// What the engine knows it by, with the values in `given`, all known.
    fn key(&self, given: &Given) -> RunKey<'_> {
        RunKey {
            stage: self.stage,
            argv: &self.argv,
            values: given.values.iter().flatten().cloned().collect(),
        }
    }

    /// The key its current (or last) execution was started for.
    fn started_key(&self) -> RunKey<'_> {
        self.key(&self.started_with.borrow())
    }

    /// Asks for the contents of its unnamed inputs ([`Tree::here`]); named
    /// ones count by identity. To decide (not `execute`), an input cached
    /// as one needs only its identity, which it has.
    /// Pending while one is coming; [`Lost`] if one can't be had and its
    /// producer makes it again ([`Var::lost`](purebin_posix::fs::Var::lost)).
    /// An input that can't be had otherwise is used as it is: it looks
    /// empty.
    fn contents_here(&self, execute: bool) -> Poll<Result<(), Lost>> {
        // Deciding needs nothing of a mount a label covers.
        let needed = |(n, i): &(usize, &In)| !i.named() && (execute || !self.covers(*n));
        for (_, i) in self.tool.inputs.iter().enumerate().filter(needed) {
            if !execute && i.var().as_one() {
                continue;
            }
            match i.var().tree().here() {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(Lost)) if i.var().lost() => {
                    purebin_machine::klog!(
                        "{}: an input of `{}` can't be had: made again",
                        self.name(),
                        self.label()
                    );
                    return Poll::Ready(Err(Lost));
                }
                _ => {}
            }
        }
        Poll::Ready(Ok(()))
    }

    /// Asks the engine for its result: a stored one, an execution in
    /// flight to wait for, or a new execution.
    fn ask(&self) {
        if !matches!(*self.state.borrow(), State::Fetching) {
            self.binary_found.set(false);
        }
        // Its key holds the values: an unknown one is waited for (`inputs`).
        let given = self.given();
        if !given.values_known() {
            *self.state.borrow_mut() = State::Asking;
            self.state_changed();
            return;
        }
        // Deciding reads the inputs' contents: wait until they're here.
        match self.contents_here(false) {
            Poll::Pending => {
                let me = *self.me.get().expect("a run knows itself");
                *self.state.borrow_mut() = State::Waiting(
                    *self
                        .contents
                        .get_or_init(|| Box::leak(Box::new(Contents(me)))),
                );
                self.state_changed();
                return;
            }
            Poll::Ready(Err(Lost)) => {
                *self.state.borrow_mut() = State::Asking;
                self.state_changed();
                return;
            }
            Poll::Ready(Ok(())) => {}
        }
        let label = self.label();
        let inputs = &self.tool.inputs;
        let decided_by = &inputs[self.stage.covered..];
        // A stored record holds if every mount shows now what the record
        // read of it: the tool's own trees count too, because a labelled
        // tool's records outlive the kernel that made them. Not the mounts
        // a label covers: the record has no sets for them.
        let observe = |shapes: &[Shape]| -> Option<Vec<ReadSet>> {
            if shapes.len() != decided_by.len() {
                return None;
            }
            decided_by
                .iter()
                .map(|i| i.var())
                .zip(shapes)
                .map(|(var, shape)| observed(var, shape))
                .collect()
        };
        let mut started = None;
        let mut start = || {
            purebin_machine::klog!("{}: running `{label}`", self.name());
            self.started_ms.set(now_ms());
            let me = *self.me.get().expect("a run knows itself");
            *self.started_with.borrow_mut() = given.clone();
            let w = self.tool.spawn(me);
            started = Some(w);
            w as &'static dyn Node
        };
        // Without `start`, the engine only says whether a stored result
        // holds. An execution needs the inputs' contents (asked for once it
        // must execute: `Fetching`), the binary's bytes (a tree from the
        // action cache fetches them on demand) and room.
        let here = inputs.iter().filter(|i| i.named()).all(|i| i.var().ready())
            && self.tool.values.iter().all(|v| v.ready())
            && inputs
                .iter()
                .filter(|i| !i.named())
                .all(|i| i.var().tree().settled())
            // Last: it asks for an input that isn't here, which a hit
            // doesn't need.
            && self.binary_here()
            && self.tool.has_room()
            && self.continues.is_none_or(|s| s.ready() && s.has_domain());
        // A startup's domain can't be stored: it executes.
        if self.stops {
            let state = if here {
                start();
                self.executions.set(self.executions.get() + 1);
                State::Running(started.expect("tool: the startup started"))
            } else {
                State::Fetching
            };
            *self.state.borrow_mut() = state;
            self.state_changed();
            return;
        }
        let answer = engine::engine().decide(
            &self.key(&given),
            &observe,
            here.then_some(&mut start as &mut dyn FnMut() -> &'static dyn Node),
        );
        let state = match answer {
            Answer::Hit(status, tree, terminal, reads) => {
                if self.again.replace(false) {
                    purebin_machine::klog!("{}: `{label}` answered from the cache", self.name());
                }
                let covered = iter::repeat_n(None, self.stage.covered);
                self.read(covered.chain(reads.into_iter().map(Some)).collect());
                self.hits.set(self.hits.get() + 1);
                let mut last = Execution::new(ExecutionState::Exited(status), None);
                last.terminal = terminal;
                last.cached = true;
                *self.last.borrow_mut() = last;
                self.ended(status, tree);
                return;
            }
            Answer::Wait(flight) => {
                purebin_machine::klog!("{}: `{label}` is in flight: waiting for it", self.name());
                State::Waiting(flight)
            }
            Answer::Asking(lookup) => State::Waiting(lookup),
            Answer::Execute => {
                self.again.set(false);
                self.executions.set(self.executions.get() + 1);
                State::Running(started.expect("tool: the execution started"))
            }
            Answer::Miss => {
                purebin_machine::klog!(
                    "{}: `{label}` must execute: fetching its inputs",
                    self.name()
                );
                State::Fetching
            }
        };
        *self.state.borrow_mut() = state;
        self.state_changed();
    }
}

impl Node for Run {
    /// Kept for the revision ([`purebin_graph::revision`]): asking
    /// recurses into inputs that other runs share.
    fn ready(&self) -> bool {
        self.kept_ready.get(|| {
            matches!(*self.state.borrow(), State::Ended(..) | State::Stopped(_))
                && self.saw_inputs_as_they_are()
                && purebin_graph::inputs_ready(self)
        })
    }

    /// True while an input failed, named ones too: it neither executes
    /// nor asks the engine, and its exit code is
    /// [`Failure::BEHIND_FAILURE`] ([`wait`]). Cached for the
    /// pass, as its readiness is.
    fn failed(&self) -> bool {
        if self.ready() {
            return false;
        }
        self.kept_failed.get(|| {
            self.tool.inputs.iter().any(|In(v)| v.failed())
                || self.tool.values.iter().any(|v| v.failed())
                || matches!(*self.state.borrow(), State::Fetching)
                    && self.continues.is_some_and(|s| s.domain_failed() || s.failed())
        })
    }

    /// A startup that can't be continued says why: its runs are behind it.
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if let ExecutionState::Aborted(a) = self.last.borrow().state
            && self.stops
            && self.domain_failed()
        {
            report(format_args!("`{}` ({}) was aborted: {}", self.label(), self.name(), a.why));
        }
    }

    /// Named inputs, and those a label covers, are listed only once it
    /// must execute (`Fetching`, `Running`): deciding needs only their
    /// identity, or nothing of them, so nothing makes or fetches them for
    /// a run the engine answers. So is a value that is known.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        let contents = matches!(*self.state.borrow(), State::Fetching | State::Running(_));
        for (n, i) in self.tool.inputs.iter().enumerate() {
            if contents || !(i.named() || self.covers(n)) {
                each(i.var());
            }
        }
        for &v in &self.tool.values {
            if contents || v.value().is_none() {
                each(v);
            }
        }
        if matches!(*self.state.borrow(), State::Fetching) {
            let me = *self.me.get().expect("a run knows itself");
            each(*self.binary.get_or_init(|| Box::leak(Box::new(Binary(me)))));
            each(
                *self
                    .contents
                    .get_or_init(|| Box::leak(Box::new(Contents(me)))),
            );
            each(self.tool); // room for another execution
            if let Some(s) = self.continues {
                each(s); // what its execution is a clone of
            }
        }
        // Not the worker it runs on: `advance` looks at input changes while
        // it runs.
        if let State::Waiting(flight) = *self.state.borrow() {
            each(flight);
        }
    }

    /// When its inputs changed and what its result read still holds, the
    /// result stands; otherwise it asks the engine again. While it
    /// executes, the execution is cancelled only if something it has read,
    /// or a value it depends on, changed. Otherwise it goes on with the inputs it started with, and
    /// its result is checked against the inputs as they are when it ends.
    /// When a wait is over, it asks again. An execution's end isn't seen
    /// here: `Worker::finish` gives the run its result.
    fn advance(&self) -> Step {
        let now = Some(self.given());
        let running = match *self.state.borrow() {
            State::Running(w) => Some(w),
            _ => None,
        };
        if let Some(w) = running {
            let changed = || self.changed_value().or_else(|| w.changed());
            let Some(path) = (*self.seen.borrow() != now).then(changed).flatten() else {
                return Step::Waits;
            };
            purebin_machine::klog!(
                "{}: {} changed: cancelling `{}`",
                self.name(),
                str::from_utf8(&path).unwrap_or("?"),
                self.label()
            );
            *self.next_cause.borrow_mut() = Some((path, now_ms()));
            self.cancels.set(self.cancels.get() + 1);
            w.cancel();
            *self.seen.borrow_mut() = now;
            self.binary_found.set(false);
            self.state_changed();
            self.again.set(true);
            self.ask();
            return Step::Moved;
        }
        if *self.seen.borrow() != now {
            // Only once the inputs' contents are here; else `ask` waits.
            let stands = matches!(*self.state.borrow(), State::Ended(..) | State::Stopped(_))
                && self.seen.borrow().as_ref().map(|s| &s.values) == now.as_ref().map(|n| &n.values)
                && self.contents_here(false) == Poll::Ready(Ok(()))
                && self.still_holds();
            let again = self.seen.borrow().is_some();
            *self.seen.borrow_mut() = now;
            self.binary_found.set(false);
            self.state_changed();
            if stands {
                return Step::MovedOn;
            }
            self.aborts.set(0); // new inputs: their own retries
            self.again.set(again);
            self.ask();
            return self.moved();
        }
        if self.retrying() {
            return Step::WaitsOutside; // its retry comes with the time
        }
        // A wait is over, or (`Fetching`) what it waited for is here.
        if !matches!(*self.state.borrow(), State::Waiting(flight) if flight.ready())
            && !matches!(*self.state.borrow(), State::Fetching | State::Asking)
        {
            return Step::Waits;
        }
        self.ask();
        self.moved()
    }
}

impl Run {
    /// The step `advance` reports after asking the engine. Waiting, or
    /// executing (started, or waiting for its inputs' contents and room),
    /// changes nothing other nodes see: it wasn't ready and still isn't,
    /// and the room its tool has left is asked anew by the next run. A hit
    /// needs nothing new. Either way the scheduler's step goes on: one
    /// that ended at a started execution would, with every core busy, be
    /// taken only when an execution ends, and start just the next run of a
    /// map, never reaching the goals after it.
    fn moved(&self) -> Step {
        match *self.state.borrow() {
            State::Waiting(_)
            | State::Fetching
            | State::Running(_)
            | State::Stopped(_)
            | State::Backoff
            | State::Ended(..) => Step::MovedOn,
            State::Asking => Step::Moved,
        }
    }

    /// A value its execution started with that is another now.
    fn changed_value(&self) -> Option<Vec<u8>> {
        let started = self.started_with.borrow();
        let now = self.values();
        let (was, _) = started.values.iter().zip(&now).find(|(a, b)| a != b)?;
        Some(was.clone().unwrap_or_default().into_bytes())
    }

    /// Asks for the files its execution starts from, its tool's binary and
    /// the dynamic loader that names, if its inputs don't have them yet: a
    /// tree from the action cache ([`fs::file_at`]). False while they're
    /// coming. One that can't be had, its execution says so.
    fn binary_here(&self) -> bool {
        if self.binary_found.get() {
            return true;
        }
        let shape = self.tool.shape;
        let views = self.tool.inputs.iter().map(|i| i.var().tree().view());
        let mounts: Vec<_> = shape.points.iter().map(|(at, _)| *at).zip(views).collect();
        let here = match fs::file_at(&mounts, shape.path.as_bytes()) {
            Poll::Pending => false,
            Poll::Ready(None) => true,
            Poll::Ready(Some(binary)) => dynamic_loader(&binary)
                .is_none_or(|loader| fs::file_at(&mounts, loader.as_slice()).is_ready()),
        };
        self.binary_found.set(here);
        here
    }
}

/// A run's inputs' contents as a node, ready once they're here
/// ([`Run::contents_here`]).
struct Contents(&'static Run);

impl Node for Contents {
    fn ready(&self) -> bool {
        let execute = matches!(*self.0.state.borrow(), State::Fetching);
        self.0.contents_here(execute).is_ready()
    }
    /// The action cache reads them.
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// What a run's execution starts from as a node, ready once they're here
/// ([`Run::binary_here`]).
struct Binary(&'static Run);

impl Node for Binary {
    fn ready(&self) -> bool {
        self.0.binary_here()
    }
    /// The action cache reads them.
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// A run's output as a variable ([`Run::output`]).
pub struct RunOutput(&'static Run);

impl Node for RunOutput {
    fn ready(&self) -> bool {
        self.0.ready() && matches!(*self.0.state.borrow(), State::Ended(0, _))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
    /// The run failed, or is behind a failure.
    fn failed(&self) -> bool {
        self.0.failed() || self.0.status().is_some_and(|status| status.is_err())
    }
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        // Its own exit only: behind a failure, the failure says why.
        if let Some((Err(failure), _)) = self.0.outcome() {
            report(format_args!(
                "`{}` ({}) failed ({failure})",
                self.0.label(),
                self.0.name()
            ));
        }
    }
}

impl RunOutput {
    /// The directory at `path` (absolute) of the output, as a variable
    /// ([`fs::at`]): e.g. npm's `node_modules`.
    pub fn at(&'static self, path: &'static str) -> &'static Subtree {
        fs::at(self, path)
    }
}

/// Holds the run's last good output, empty until there is one. Consumers
/// see it only while it's ready.
impl Var for RunOutput {
    fn tree(&self) -> Tree {
        self.0.good.borrow().clone()
    }
    fn lost(&self) -> bool {
        self.0.lost()
    }
    /// The engine keeps what was used ([`Engine::keep`]).
    fn used(&self, tree: &Tree, at: &[u8], what: Use) {
        engine::engine().keep(tree, at, what);
    }
    /// The run, which keeps its result while its consumers hold it.
    fn hold(&self, holds: &mut Vec<Hold>) {
        holds.push(Hold::new(self.0));
    }
}

/// Holding a run holds its inputs: a chain is kept as a whole. Its last
/// hold gone, it lets go of its result (an execution in flight still ends
/// and is stored, then let go of) and of its inputs.
impl Held for Run {
    fn take(&self) {
        self.holds.set(self.holds.get() + 1);
        if self.holds.get() == 1 {
            let mut held = Vec::new();
            for i in &self.tool.inputs {
                i.var().hold(&mut held);
            }
            if let Some(s) = self.continues {
                held.push(Hold::new(s)); // its domain, kept while its runs are
            }
            *self.inputs_held.borrow_mut() = held;
        }
    }
    fn release(&self) {
        self.holds.set(self.holds.get() - 1);
        if self.holds.get() == 0 {
            self.drop_result();
            // Dropped once not borrowed: releasing them may release more.
            let held = mem::take(&mut *self.inputs_held.borrow_mut());
            drop(held);
        }
    }
}

impl From<&'static RunOutput> for Mounted {
    fn from(v: &'static RunOutput) -> Mounted {
        Mounted::Var(v)
    }
}

impl From<&'static Run> for Mounted {
    fn from(run: &'static Run) -> Mounted {
        Mounted::Var(run.output())
    }
}

impl From<&'static Run> for In {
    fn from(run: &'static Run) -> In {
        In(run.output())
    }
}

impl Run {
    /// Its exit status (an aborted execution's is
    /// [`Failure::ABORTED`](purebin_machine::Failure::ABORTED), once it's
    /// not retried), known once it has a result for its inputs as they
    /// are: none while it's retried ([`retrying`](Self::retrying)). Behind
    /// a failure (an input failed, so it won't run) it's
    /// [`Failure::BEHIND_FAILURE`], about this run
    /// ([`Failure::behind`]): the kernel's report, if it exits with it,
    /// names what failed. A startup holding where it stopped
    /// (`Tool::start`) has none: it doesn't end, its runs continue it.
    pub fn status(&'static self) -> Option<Result<(), Failure>> {
        match self.outcome() {
            Some((status, _)) => Some(status),
            None if self.failed() => Some(Err(Failure::behind(self))),
            None => None,
        }
    }
}

/// A run behind a failure says what failed: where the failures it's
/// behind start ([`Node::why_failed`]).
impl purebin_machine::exit::Cause for Run {
    fn why(&'static self, each: &mut dyn FnMut(fmt::Arguments<'_>)) {
        wait::failed_behind(self, each);
    }
}

/// What `var`'s tree shows in `shape`'s ways ([`Reads::values_in`]),
/// cached by the tree's digest and the shape's hash: runs over the same inputs (a
/// map's items, a chain's steps) check the same shapes, and a lookup
/// checks again each time it asks the host. Not cached while the tree's
/// contents are still coming.
fn observed(var: &dyn Var, shape: &Shape) -> Option<ReadSet> {
    let tree = var.tree();
    let key = (tree.digest(), shape.hash);
    if let Some(v) = OBSERVED.borrow().get(&key) {
        return v.clone();
    }
    let v = Reads::values_in(var, &shape.text);
    if v.is_some() {
        let mut kept = OBSERVED.borrow_mut();
        if kept.len() >= OBSERVED_KEPT {
            kept.clear();
        }
        kept.insert(key, v.clone());
    }
    v
}

/// How many observations [`observed`] keeps before it starts over.
const OBSERVED_KEPT: usize = 4096;

static OBSERVED: KernelLocked<RefCell<BTreeMap<([u8; 32], [u8; 32]), Option<ReadSet>>>> =
    KernelLocked::new(RefCell::new(BTreeMap::new()));
