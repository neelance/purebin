//! The build engine, above [`purebin_posix`]'s handlers and trees: tools
//! and their runs (below), and the graph's evaluator ([`graph`]: a
//! graph's code as the kernel's exit code, [`evaluate`]).
//!
//! A tool and its runs as nodes: [`Tool`] (a program, the harness's setup
//! for its processes, the points where each execution mounts its inputs,
//! its pooled workers) and [`Run`]s (a tool with given arguments and
//! inputs: the engine asked, the tool executed or waited for, its exit
//! status and output tree, for its inputs as they are). An execution is a
//! process doing a run; a run may need none (a cache hit).
//!
//! **Two outputs**: a run's exit status ([`ExitCode`](purebin_graph::ExitCode)),
//! known once it has finished whatever the status, and its output tree
//! ([`Run::output`]), ready only after a success. A consumer of a failed
//! run's output (another run mounting it) waits until a change
//! makes that run succeed; one that would rather go on with the last good
//! tree takes [`last_ready`](purebin_posix::fs::last_ready) of it. Exit codes that
//! combine others report a failure at once
//! ([`first_failure`](crate::graph::first_failure), a map's), and a
//! kernel that can't reach its exit code behind a failure names it and
//! exits with 105.
//!
//! **The engine** decides whether a run needs an execution: the plain one
//! (the default) always executes; the action cache
//! (`purebin_cache`, picked once in setup with `cache.use_for_runs()`)
//! answers from a stored execution whose reads hold, or waits for one with
//! the same key in flight. An input holding a named tree (a store path:
//! [`Tree::named`]) counts by its identities while the run decides, so
//! it's fetched only if the run must execute: a run the engine answers
//! never reads it. Runs are deterministic by the harness's design:
//! a run's exit status and output tree depend only on its inputs (the
//! terminal output isn't part of the result).

#![no_std]

extern crate alloc;

pub(crate) mod engine;
pub mod execution;
pub mod graph;
mod tool;
mod world;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

pub use engine::{Answer, Engine, RunKey, Set, use_engine};
use execution::{Execution, State as ExecutionState, TERMINAL_KEPT};
pub use graph::evaluate;
use purebin_graph::{Node, Step};
use purebin_posix::fs::{Mounted, Reads, Tree, Var};
pub use tool::Tool;
use tool::Worker;
pub use world::{World, world};

/// The first retry after an aborted execution (ms), unless the tool says
/// otherwise ([`Tool::retry_backoff`]); it doubles up to [`RETRY_MAX_MS`].
pub const RETRY_FIRST_MS: u64 = 5_000;
/// The longest wait before a retry (ms), by default.
pub const RETRY_MAX_MS: u64 = 60_000;

/// How long after the `n`th abort in a row (from 1) the next attempt is
/// due (ms): `first`, doubling up to `max`.
fn retry_wait(n: u32, (first, max): (u64, u64)) -> u64 {
    (first << n.saturating_sub(1).min(8)).min(max)
}

/// Milliseconds since boot.
pub(crate) fn now_ms() -> u64 {
    purebin_machine::clock::uptime_ns() / 1_000_000
}

/// An input of a run (at one of its tool's mount points): a variable
/// (another run's output among them, ready only after a success; a host
/// directory's snapshots).
#[derive(Clone, Copy)]
pub struct In(&'static dyn Var);

impl In {
    fn var(self) -> &'static dyn Var {
        self.0
    }

    /// True if its tree is named ([`Tree::named`]: a store path, a
    /// directory in one): what was read of it is known by identity before
    /// its contents are here, so a run decides without them and needs
    /// them only to execute.
    fn named(self) -> bool {
        self.0.tree().name().is_some()
    }

    /// True if what was read of it (`set`, exported) is still so.
    fn holds(self, set: &[u8]) -> bool {
        Reads::hold_in(self.0, set)
    }

    /// What it is (its identity, for reusing a run asked for again).
    #[doc(hidden)]
    pub fn id(self) -> usize {
        self.0 as *const dyn Var as *const () as usize
    }
}

/// A tree: a variable that always holds it.
impl From<Tree> for In {
    fn from(tree: Tree) -> In {
        In(tree.var())
    }
}

/// What a program mounts, if it's an input (a variable): a run's inputs
/// are; a file system mounted (`/dev`) isn't one.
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

/// A variable (a `Source`, a timeline, a map's reader).
impl<T: Var + 'static> From<&'static T> for In {
    fn from(v: &'static T) -> In {
        In(v)
    }
}

enum State {
    /// Not asked yet: its first `advance` asks the engine (a hit, a wait,
    /// or an execution).
    Asking,
    /// An execution with its key is in flight (a worker, for these inputs
    /// or earlier ones, or another run's), or the engine reads what it
    /// keeps: ask again once that's ready.
    Waiting(&'static dyn Node),
    /// Nothing stored holds: it must execute, once its named inputs'
    /// contents are here (only now are they its inputs: fetched).
    Fetching,
    /// A worker executes it.
    Running(&'static Worker),
    /// Its exit status (an abort's: [`EXIT_ABORTED`](purebin_machine::process::EXIT_ABORTED)) and output.
    Ended(u32, Tree),
}

/// A tool with given arguments and inputs, as a node: ready once its
/// inputs are and it has its exit status and output for them; its output
/// ([`output`](Run::output)) only after a success. When they
/// change, it asks the engine again (a hit if what it read still holds),
/// and the tool executes only on a miss (then its named inputs'
/// contents are fetched first: until then they count by identity); an
/// execution in flight is
/// cancelled if something it has read changed, and one the kernel
/// aborted is tried again after a backoff (but one aborted because an
/// input's file can't be had, which its producer makes again,
/// [`Var::lost`](purebin_posix::fs::Var::lost), decides again at once). Behind a run that failed (its
/// output not ready) it waits, until a change makes that one succeed.
pub struct Run {
    tool: &'static Tool,
    inputs: Vec<In>,
    /// What the engine looks it up and stores it under.
    key: RunKey,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// Its readiness in the graph's pass it was asked in.
    pub(crate) ready_in: Cell<Option<(u64, bool)>>,
    /// How many maps' evaluations use it: with none, it lets go of its
    /// output (asked for again, it asks the engine again).
    users: Cell<u32>,
    /// Itself, for the execution that gives it its result (`Worker::finish`).
    me: core::cell::OnceCell<&'static Run>,
    /// Its output as a variable ([`output`](Self::output)).
    output: core::cell::OnceCell<&'static RunOutput>,
    /// Its binary's bytes, as a node ([`Binary`]).
    binary: core::cell::OnceCell<&'static Binary>,
    /// Its inputs' contents, as a node ([`Contents`]).
    contents: core::cell::OnceCell<&'static Contents>,
    /// How often it was executed, and answered from a stored execution.
    executions: Cell<u32>,
    /// How often an execution was cancelled (what it read changed).
    cancels: Cell<u32>,
    /// What starts the next execution: the path whose change cancelled
    /// the last one, and when (ms since boot).
    next_cause: RefCell<Option<(Vec<u8>, u64)>>,
    /// Aborted executions in a row, and when the last ended (ms since
    /// boot): the next attempt is due after a backoff ([`retry_wait`]).
    aborts: Cell<(u32, u64)>,
    hits: Cell<u32>,
    /// How often it had a good output (exit status 0).
    goods: Cell<u32>,
    /// Its last good output (exit status 0): what it holds as a variable.
    good: RefCell<Tree>,
    /// Its last execution (one that happened, or one the engine had kept).
    last: RefCell<Execution>,
    /// What its result read of each input, as exported read sets: an
    /// input that changed elsewhere leaves the result as it is.
    read: RefCell<Vec<Option<Vec<u8>>>>,
    /// Its inputs' hashes when its execution going on (or the last one)
    /// started: what that execution is a function of ([`identity`](Run::identity)).
    started_with: RefCell<Vec<[u8; 32]>>,
}

impl Run {
    /// Its exit status and output, once it's ready.
    #[doc(hidden)]
    pub fn outcome(&self) -> Option<(u32, Tree)> {
        if !self.ready() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => Some((*status, out.clone())),
            _ => None,
        }
    }

    /// Its output as a variable: ready only once the run is, with exit
    /// status 0 (a consumer of a failed run's output waits; one that
    /// would rather have the last good output takes
    /// [`last_ready`](purebin_posix::fs::last_ready) of this). What `run.into()`
    /// gives as an input or a mount.
    pub fn output(&'static self) -> &'static RunOutput {
        self.output
            .get_or_init(|| Box::leak(Box::new(RunOutput(self))))
    }

    /// Its execution in `worker` ended with `result` (exit status, output):
    /// its result, unless it has asked again since (its inputs changed).
    fn ran(&self, worker: &'static Worker, result: (u32, Tree)) {
        let mine = matches!(*self.state.borrow(), State::Running(w) if core::ptr::eq(w, worker));
        if mine {
            self.ended(result.0, result.1);
        }
    }

    /// `worker`'s execution of it ended without a result (an input lost
    /// a file, and makes it again): it decides again.
    fn again(&self, worker: &'static Worker) {
        if matches!(*self.state.borrow(), State::Running(w) if core::ptr::eq(w, worker)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.ready_in.set(None);
        }
    }

    /// Its result: exit status `status`, output `out` (its good output if
    /// it succeeded).
    fn ended(&self, status: u32, out: Tree) {
        let aborted = matches!(self.last.borrow().state, ExecutionState::Aborted(_));
        self.aborts.set(if aborted {
            (self.aborts.get().0 + 1, now_ms())
        } else {
            (0, 0)
        });
        if status == 0 {
            *self.good.borrow_mut() = out.clone();
            self.goods.set(self.goods.get() + 1);
        }
        *self.state.borrow_mut() = State::Ended(status, out);
        self.ready_in.set(None);
    }

    /// What its result read: `sets`, one per input (exported).
    fn read(&self, sets: Vec<Vec<u8>>) {
        *self.read.borrow_mut() = sets.into_iter().map(Some).collect();
    }

    /// True if every input it lists is ready (an input run's output is
    /// only after a success: behind a failure it isn't).
    fn inputs_ready(&self) -> bool {
        let mut all = true;
        Node::inputs(self, &mut |n| all &= n.ready());
        all
    }

    /// True if what its result read of every input is still so (and no
    /// input run failed): the result stands for the inputs as they are.
    fn still_holds(&self) -> bool {
        self.inputs
            .iter()
            .zip(self.read.borrow().iter())
            .all(|(input, seen)| match (input, seen) {
                (_, Some(set)) => input.holds(set),
                (_, None) => false,
            })
    }

    /// Its execution wrote `bytes` to the terminal (the end is kept).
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

    /// True if its result is an aborted execution's (the kernel couldn't
    /// give it an input: not a result of its inputs), which is tried again
    /// after a backoff.
    fn aborted(&self) -> bool {
        self.aborts.get().0 > 0 && matches!(*self.state.borrow(), State::Ended(..))
    }

    /// True if it's aborted and the backoff is over: its tool's first wait
    /// after the first abort in a row (5 s by default), doubling up to its
    /// longest (a minute).
    fn retry_due(&self) -> bool {
        let (n, at) = self.aborts.get();
        self.aborted() && now_ms() >= at + retry_wait(n, self.tool.retry.get())
    }

    /// How often it had a good output (exit status 0), from an execution
    /// or the engine: what readers of it saw change (or not).
    pub fn publishes(&self) -> u32 {
        self.goods.get()
    }

    /// Its last execution: one that happened, or one the engine had kept
    /// (`cached`).
    pub fn last_execution(&self) -> Execution {
        self.last.borrow().clone()
    }

    /// True while an execution of it runs that was started from its
    /// inputs as they are, as far as it has read them (what it read is
    /// still so): a server serving what it should, not one about to be
    /// cancelled.
    pub fn execution_ready(&self) -> bool {
        matches!(*self.state.borrow(), State::Running(w) if w.changed().is_none())
    }

    /// What it is a function of, as a hash: its key (tool, arguments,
    /// environment, label), its inputs (their trees' hashes) and its
    /// tool's own trees (root, files: its binary among them); inputs:
    /// while it executes, those its execution started with
    /// (an input changed in a way the execution didn't read leaves it as
    /// it is, and so its identity), else as they are now. The same
    /// identity, the same result (a server serves the same answers:
    /// `purebin_net`'s `Serving`). `None` while an input isn't ready.
    pub fn identity(&self) -> Option<String> {
        let running = matches!(*self.state.borrow(), State::Running(_));
        if !running && !self.inputs_ready() {
            return None;
        }
        let hashes = if running {
            self.started_with.borrow().clone()
        } else {
            self.hashes()
        };
        let k = &self.key;
        let mut text = alloc::format!(
            "{}\0{}\0{}\0{:?}\0",
            k.tool,
            k.argv.join("\0"),
            k.env.join("\0"),
            k.identity
        );
        // The tool's own trees: its root and files (its binary among them).
        let own = self
            .tool
            .root_base()
            .into_iter()
            .chain(self.tool.own_files().into_iter().map(|(_, v)| v));
        for h in hashes.into_iter().chain(own.map(|v| v.tree().hash())) {
            text.push('\0');
            text += &purebin_machine::hash::hex(&h);
        }
        Some(purebin_machine::hash::hex(&purebin_machine::hash::sha256(
            text.as_bytes(),
        )))
    }

    /// What its result read (an execution's, or the stored one the engine
    /// had), one line per observation, with its mount point; while it
    /// executes, what the execution has read so far.
    pub fn last_reads(&self) -> Vec<String> {
        if let State::Running(w) = *self.state.borrow() {
            return w.read_lines();
        }
        let read = self.read.borrow();
        let root = self.tool.root_base().map(|_| "/");
        let own = self.tool.own_files().into_iter().map(|(at, _)| at);
        self.tool
            .points
            .iter()
            .copied()
            .chain(root)
            .chain(own)
            .zip(read.iter())
            .filter_map(|(at, set)| set.as_ref().map(|set| Reads::lines_of(at, set)))
            .flatten()
            .collect()
    }

    /// Its tool's name (its binary's file name).
    pub fn tool_name(&self) -> &'static str {
        self.tool.name
    }

    /// An evaluation uses it.
    #[doc(hidden)]
    pub fn used(&self) {
        self.users.set(self.users.get() + 1);
    }

    /// A file of its output can't be had (the engine's copy of it is
    /// gone): its result goes, and it decides again. Its output stays
    /// what it was until then (consumers wait: it isn't ready). True: it
    /// will make its output again (or is already deciding).
    #[doc(hidden)]
    pub fn lost(&self) -> bool {
        if matches!(*self.state.borrow(), State::Ended(..)) {
            purebin_machine::klog!(
                "tool {}: `{}`'s output lost a file: deciding again",
                self.tool.name,
                self.label()
            );
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.ready_in.set(None);
        }
        true
    }

    /// An evaluation no longer uses it: with no other, its result goes
    /// (an execution in flight still ends and is stored).
    #[doc(hidden)]
    pub fn unused(&self) {
        self.users.set(self.users.get() - 1);
        if self.users.get() == 0 && matches!(*self.state.borrow(), State::Ended(..)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            self.ready_in.set(None);
            *self.good.borrow_mut() = Tree::empty();
        }
    }

    /// Its arguments, as a command line (for messages).
    pub fn label(&self) -> String {
        self.key.argv.join(" ")
    }

    /// Its inputs as they are now: each variable's tree's hash (a named
    /// tree's, over its name: fetching it changes nothing).
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs
            .iter()
            .map(|i| i.var().tree().version())
            .collect()
    }

    /// Its inputs' contents (but named ones': known by identity) are
    /// here, else asked for ([`Tree::here`]): `Err(Some(key))` while one
    /// comes; `Err(None)` if one can't be had and what made it makes it
    /// again ([`Var::lost`](purebin_posix::fs::Var::lost)). One that can't be had
    /// otherwise is as it is (it looks like nothing). Unless `execute`,
    /// of an input cached as one only its identity
    /// ([`Tree::identified`]): what deciding observes of it.
    fn contents_here(&self, execute: bool) -> Result<(), Option<u64>> {
        for i in self.inputs.iter().filter(|i| !i.named()) {
            let tree = i.var().tree();
            let got = if execute || !i.var().as_one() {
                tree.here()
            } else {
                tree.identified()
            };
            match got {
                Err(Some(key)) => return Err(Some(key)),
                Err(None) if i.var().lost() => {
                    purebin_machine::klog!(
                        "tool {}: an input of `{}` can't be had: made again",
                        self.tool.name,
                        self.label()
                    );
                    return Err(None);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Asks the engine: its result, an execution in flight to wait for,
    /// or a worker started.
    fn ask(&self) {
        // To decide, it observes its inputs' contents (by identity only
        // where named): it waits for them to be here.
        match self.contents_here(false) {
            Err(Some(_)) => {
                let me = *self.me.get().expect("a run knows itself");
                *self.state.borrow_mut() = State::Waiting(
                    *self
                        .contents
                        .get_or_init(|| Box::leak(Box::new(Contents(me)))),
                );
                self.ready_in.set(None);
                return;
            }
            Err(None) => {
                *self.state.borrow_mut() = State::Asking;
                self.ready_in.set(None);
                return;
            }
            Ok(()) => {}
        }
        let label = self.label();
        let inputs = &self.inputs;
        // A record holds if what it read of each input is still so, and of
        // the tool's root and own files (the harness's: a labelled tool's
        // records are kept across kernels; an embedded binary among them):
        // what they show now in the ways it read them.
        let own: Vec<&'static dyn Var> = self
            .tool
            .root_base()
            .into_iter()
            .chain(self.tool.own_files().into_iter().map(|(_, v)| v))
            .collect();
        let observe = |shapes: &[Set]| -> Option<Vec<Set>> {
            if shapes.len() != inputs.len() + own.len() {
                return None;
            }
            inputs
                .iter()
                .map(|i| i.var())
                .chain(own.iter().copied())
                .zip(shapes)
                .map(|(var, shape)| observed(var, shape))
                .collect()
        };
        let mut started = None;
        let mut start = || {
            purebin_machine::klog!("tool {}: running `{label}`", self.tool.name);
            let me = *self.me.get().expect("a run knows itself");
            *self.started_with.borrow_mut() = self.hashes();
            for i in inputs {
                i.var().used();
            }
            let w = self.tool.spawn(me, inputs);
            started = Some(w);
            w as &'static dyn Node
        };
        // It can execute only with its inputs' contents here (asked for
        // once it must: `Fetching`), and
        // its binary's bytes (one in a tree read from the action cache is
        // fetched when needed); until then the engine only says whether
        // something stored holds.
        let here = inputs.iter().filter(|i| i.named()).all(|i| i.var().ready())
            && !matches!(self.binary_here(), Err(Some(_)))
            && inputs
                .iter()
                .filter(|i| !i.named())
                .all(|i| i.var().tree().is_here())
            && self.tool.has_room();
        let answer = engine::engine().decide(
            &self.key,
            &observe,
            here.then_some(&mut start as &mut dyn FnMut() -> &'static dyn Node),
        );
        let state = match answer {
            Answer::Hit(status, tree, terminal, reads) => {
                self.read(reads);
                self.hits.set(self.hits.get() + 1);
                let mut last = Execution::new(ExecutionState::Exited(status), None);
                last.terminal = terminal;
                last.cached = true;
                *self.last.borrow_mut() = last;
                self.ended(status, tree);
                return;
            }
            Answer::Wait(flight) => {
                purebin_machine::klog!(
                    "tool {}: `{label}` is in flight: waiting for it",
                    self.tool.name
                );
                State::Waiting(flight)
            }
            Answer::Asking(lookup) => State::Waiting(lookup),
            Answer::Execute => {
                self.executions.set(self.executions.get() + 1);
                State::Running(started.expect("tool: the execution started"))
            }
            Answer::Miss => {
                purebin_machine::klog!(
                    "tool {}: `{label}` must execute: fetching its inputs",
                    self.tool.name
                );
                State::Fetching
            }
        };
        *self.state.borrow_mut() = state;
        self.ready_in.set(None);
    }
}

impl Node for Run {
    /// Kept for the graph's pass under way ([`purebin_graph::pass`]): it
    /// asks its inputs, which may share theirs.
    fn ready(&self) -> bool {
        let pass = purebin_graph::pass();
        if let (Some(p), Some((q, ready))) = (pass, self.ready_in.get()) {
            if p == q {
                return ready;
            }
        }
        let ready = matches!(*self.state.borrow(), State::Ended(..))
            && self.seen.borrow().as_ref() == Some(&self.hashes())
            && !self.retry_due()
            && self.inputs_ready();
        if let Some(p) = pass {
            self.ready_in.set(Some((p, ready)));
        }
        ready
    }

    /// Its inputs (variables, other runs), and the execution it waits for.
    /// A named input only once it must execute (`Fetching`,
    /// `Running`): to decide, its identity is enough, so nothing fetches it
    /// for a run the engine answers.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        let contents = matches!(*self.state.borrow(), State::Fetching | State::Running(_));
        for i in &self.inputs {
            match *i {
                In(v) if contents || !i.named() => each(v),
                _ => {}
            }
        }
        if matches!(*self.state.borrow(), State::Fetching) {
            let me = *self.me.get().expect("a run knows itself");
            each(*self.binary.get_or_init(|| Box::leak(Box::new(Binary(me)))));
            each(
                *self
                    .contents
                    .get_or_init(|| Box::leak(Box::new(Contents(me)))),
            ); // all of them now
            each(self.tool); // room for another execution
        }
        // Not the execution it runs: a change of its inputs is looked at
        // while it runs (`advance`).
        if let State::Waiting(flight) = *self.state.borrow() {
            each(flight);
        }
    }

    /// Its inputs changed: if what its result read is still so, it
    /// stands; else ask the engine again. While it executes, the
    /// execution is cancelled only if something it has read changed
    /// (else it goes on: what it reads later is from the inputs it
    /// started with, and its result is checked against the inputs as they
    /// are once it ends). A wait is over: ask again. (An execution gives
    /// it its result when it ends: `Worker::finish`.)
    fn advance(&self) -> Step {
        let now = Some(self.hashes());
        let running = match *self.state.borrow() {
            State::Running(w) => Some(w),
            _ => None,
        };
        if let Some(w) = running {
            let Some(path) = (*self.seen.borrow() != now).then(|| w.changed()).flatten() else {
                return Step::Waits;
            };
            purebin_machine::klog!(
                "tool {}: {} changed: cancelling `{}`",
                self.tool.name,
                core::str::from_utf8(&path).unwrap_or("?"),
                self.label()
            );
            *self.next_cause.borrow_mut() = Some((path, now_ms()));
            self.cancels.set(self.cancels.get() + 1);
            w.cancel(&self.key);
            *self.seen.borrow_mut() = now;
            self.ready_in.set(None);
            self.ask();
            return Step::Moved;
        }
        if *self.seen.borrow() != now {
            // Checked once what it observes is here (else it asks: waits).
            let stands = matches!(*self.state.borrow(), State::Ended(..))
                && self.contents_here(false).is_ok()
                && self.still_holds();
            *self.seen.borrow_mut() = now;
            self.ready_in.set(None);
            if stands {
                return Step::Settled;
            }
            self.ask();
            return self.moved();
        }
        if self.retry_due() {
            purebin_machine::klog!(
                "tool {}: retrying `{}` (aborted)",
                self.tool.name,
                self.label()
            );
            self.ask();
            return self.moved();
        }
        // A wait is over, or its inputs' trees are here (advanced only once
        // its inputs, now with them, are ready): ask again.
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
    /// What its advance did, having asked the engine: while it still
    /// waits (the lookup goes on, a run in flight), nothing another node
    /// sees changed (it wasn't ready and isn't; its new input is a new
    /// node); with its result (a hit), it needs nothing new: the step
    /// goes on either way.
    fn moved(&self) -> Step {
        match *self.state.borrow() {
            State::Waiting(_) => Step::MovedQuietly,
            State::Ended(..) => Step::Settled,
            _ => Step::Moved,
        }
    }

    /// Asks for its tool's binary's bytes if they're in an input that
    /// doesn't have them yet (a tree read from the action cache:
    /// [`FileSystem::fetch`](purebin_posix::fs::FileSystem::fetch)); the input
    /// mounted deepest above its path has it.
    fn binary_here(&self) -> Result<(), Option<u64>> {
        let path = self.tool.path;
        let under = |at: &str| -> Option<&str> {
            if at == "/" {
                return Some(path.trim_start_matches('/'));
            }
            path.strip_prefix(at)?.strip_prefix('/')
        };
        let Some((rel, input)) = self
            .tool
            .points
            .iter()
            .zip(&self.inputs)
            .filter_map(|(at, i)| Some((at.len(), under(at)?, i)))
            .max_by_key(|(len, ..)| *len)
            .map(|(_, rel, i)| (rel, i))
        else {
            return Ok(());
        };
        let view = input.var().tree().view();
        match purebin_posix::fs::FileSystem::lookup(&view, rel.as_bytes()) {
            Ok(node) => purebin_posix::fs::FileSystem::fetch(&view, node),
            Err(_) => Ok(()),
        }
    }
}

/// A run's inputs' contents, as a node: what it waits for to decide
/// (inputs cached as one: their identities), and to execute (all of
/// them), ready once they're here ([`Run::contents_here`]).
struct Contents(&'static Run);

impl Node for Contents {
    fn ready(&self) -> bool {
        let execute = matches!(*self.0.state.borrow(), State::Fetching);
        !matches!(self.0.contents_here(execute), Err(Some(_)))
    }
    /// The action cache reads them.
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// A run's tool's binary's bytes, as a node: an input of the run while
/// it waits to execute, ready once they're here ([`Run::binary_here`]).
struct Binary(&'static Run);

impl Node for Binary {
    fn ready(&self) -> bool {
        !matches!(self.0.binary_here(), Err(Some(_)))
    }
    /// The action cache reads them.
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// A run's output as a variable ([`Run::output`]).
pub struct RunOutput(&'static Run);

/// Ready once its run is, with exit status 0: after a failure (or while
/// the run decides or executes again) a consumer waits.
impl Node for RunOutput {
    fn ready(&self) -> bool {
        self.0.ready() && matches!(*self.0.state.borrow(), State::Ended(0, _))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
    /// Its run failed (for its inputs as they are).
    fn failed(&self, report: &mut dyn FnMut(core::fmt::Arguments<'_>)) {
        if let Some((status, _)) = self.0.outcome().filter(|(status, _)| *status != 0) {
            report(format_args!(
                "`{}` ({}) failed (exit {status})",
                self.0.label(),
                self.0.tool.name
            ));
        }
    }
}

impl RunOutput {
    /// The directory at `path` (absolute) of the output, as a variable
    /// ([`fs::at`](purebin_posix::fs::at)): e.g. npm's `node_modules`.
    pub fn at(&'static self, path: &'static str) -> &'static purebin_posix::fs::Subtree {
        purebin_posix::fs::at(self, path)
    }
}

/// The run's last good output (empty until it has one; what it shows
/// while not ready isn't for consumers: they wait).
impl Var for RunOutput {
    fn tree(&self) -> Tree {
        self.0.good.borrow().clone()
    }
    /// The run decides again: its result's contents are gone from where
    /// it came from (the engine answers with an execution then).
    fn lost(&self) -> bool {
        self.0.lost()
    }
    /// The engine keeps it ([`Engine::keep`](engine::Engine::keep)).
    fn used(&self) {
        engine::engine().keep(&self.0.good.borrow());
    }
}

impl From<&'static RunOutput> for Mounted {
    fn from(v: &'static RunOutput) -> Mounted {
        Mounted::Var(v)
    }
}

/// A run's output: mounted, it's waited for until the run succeeded.
impl From<&'static Run> for Mounted {
    fn from(run: &'static Run) -> Mounted {
        Mounted::Var(run.output())
    }
}

/// A run's output as another run's input.
impl From<&'static Run> for In {
    fn from(run: &'static Run) -> In {
        In(run.output())
    }
}

/// Known once it has its result for its inputs as they are (which needs
/// its inputs ready: behind a failed run it waits too): its exit status
/// (an aborted execution's is [`EXIT_ABORTED`](purebin_machine::process::EXIT_ABORTED)).
impl purebin_graph::ExitCode for Run {
    fn status(&self) -> Option<u32> {
        self.outcome().map(|(status, _)| status)
    }
}

/// What `var`'s tree shows in `shape`'s ways ([`Reads::values_in`]),
/// kept by the tree's version and the shape's hash: runs over the same
/// inputs (a map's items, a chain's steps) check the same shapes, each
/// lookup again while it waits for the host. Not kept while the tree's
/// contents are to come (but for its identity, all an input cached as
/// one shows).
fn observed(var: &dyn Var, shape: &Set) -> Option<Set> {
    let tree = var.tree();
    let key = (tree.version(), shape.hash);
    if let Some(v) = OBSERVED.0.borrow().get(&key) {
        return v.clone();
    }
    let v = Reads::values_in(var, &shape.text).map(|v| Set::new(Rc::from(v)));
    if tree.is_here() || var.as_one() {
        let mut kept = OBSERVED.0.borrow_mut();
        if kept.len() >= OBSERVED_KEPT {
            kept.clear();
        }
        kept.insert(key, v.clone());
    }
    v
}

/// How many observations [`observed`] keeps (then it starts again).
const OBSERVED_KEPT: usize = 4096;

struct Observed(RefCell<BTreeMap<([u8; 32], [u8; 32]), Option<Set>>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Observed {}

static OBSERVED: Observed = Observed(RefCell::new(BTreeMap::new()));
