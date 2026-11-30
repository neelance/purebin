//! A tool and its runs as nodes: [`Tool`] (a template, the harness's setup
//! for its processes, the points where each execution mounts its inputs,
//! its pooled workers) and [`Run`]s (a tool with given arguments and
//! inputs: the engine asked, the tool executed or waited for, its exit
//! status and output tree, for its inputs as they are). An execution is a
//! process doing a run; a run may need none (a cache hit).
//!
//! **The engine** decides whether a run needs an execution: the plain one
//! (the default) always executes; the action cache
//! (`purebin_host::cache`, picked once in setup with `cache.use_for_runs()`)
//! answers from a stored execution whose reads hold, or waits for one with
//! the same key in flight. A content-addressed input (a store path:
//! [`Kind::Named`]) counts by its identity while
//! the run decides, so it's fetched only if the run must execute: a run
//! the engine answers never reads it. Runs are deterministic by the harness's design:
//! a run's exit status and output tree depend only on its inputs (the
//! terminal output isn't part of the result).

mod engine;
pub mod execution;
mod tool;

pub use engine::{Answer, Engine, RunKey, use_engine};
pub use tool::Tool;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{Node, Step};
use execution::{Execution, State as ExecutionState, TERMINAL_KEPT};
use crate::fs::{FileSystem, Kind, Mounted, Reads, Tree, Var};
use engine::engine;
use tool::Worker;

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
    purebin::clock::uptime_ns() / 1_000_000
}

/// An input of a run (at one of its tool's mount points): a variable
/// (another run among them: its output, and its result is followed), or a
/// live file system.
#[derive(Clone, Copy)]
pub enum In {
    Var(&'static dyn Var),
    /// A live file system (a host directory): what an execution read of
    /// it is checked again to notice a change (it holds no tree).
    Fs(&'static dyn FileSystem),
}

impl In {
    fn var(self) -> &'static dyn Var {
        match self {
            In::Var(v) => v,
            In::Fs(_) => unreachable!("a live file system isn't a variable"),
        }
    }

    /// Its identity, if it's content-addressed ([`Kind::Named`]: a store
    /// path, a directory in one): known before it's fetched, and what its
    /// reads are relative to. A run decides with it alone and needs the
    /// tree only to execute.
    fn named(self) -> Option<&'static str> {
        match self {
            In::Var(v) if v.as_run().is_none() => match v.kind() {
                Kind::Named(id) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    /// True if what was read of it (`set`, exported) is still so: a
    /// content-addressed input's by its identity, others path by path.
    fn holds(self, set: &[u8]) -> bool {
        match self {
            In::Fs(fs) => Reads::hold_on(fs, set),
            _ => match self.named() {
                Some(id) => Reads::hold_named(id, set),
                None => Reads::hold_in(self.var(), set),
            },
        }
    }

    /// What it is (its identity, for reusing a run asked for again).
    #[doc(hidden)]
    pub fn id(self) -> usize {
        match self {
            In::Var(v) => v as *const dyn Var as *const () as usize,
            In::Fs(fs) => fs as *const dyn FileSystem as *const () as usize,
        }
    }
}

/// What a program mounts: a variable, or a file system (live).
impl From<Mounted> for In {
    fn from(m: Mounted) -> In {
        match m {
            Mounted::Var(v) => In::Var(v),
            Mounted::Fs(fs) => In::Fs(fs),
        }
    }
}

impl From<&'static dyn Var> for In {
    fn from(v: &'static dyn Var) -> In {
        In::Var(v)
    }
}

/// A variable (a `Source`, a timeline, a map's reader).
impl<T: Var + 'static> From<&'static T> for In {
    fn from(v: &'static T) -> In {
        In::Var(v)
    }
}



enum State {
    /// Not asked yet: its first `advance` asks the engine (a hit, a wait,
    /// or an execution).
    Asking,
    /// An execution with its key is in flight (a worker, for these inputs
    /// or earlier ones, or another run's): ask again once it's current.
    Waiting(&'static dyn Node),
    /// Nothing stored holds: it must execute, once its content-addressed
    /// inputs' trees are here (only now are they its inputs: fetched).
    Fetching,
    /// A worker executes it.
    Running(&'static Worker),
    /// Its exit status (an abort's: [`EXIT_ABORTED`](purebin::kernel::EXIT_ABORTED)) and output.
    Ended(u32, Tree),
    /// Not executed: a run it takes its input from failed (why).
    Skipped(String),
}

/// What became of a run (once it's current).
#[doc(hidden)]
pub enum Outcome {
    Ran(u32, Tree),
    Skipped(String),
}

/// A tool with given arguments and inputs, as a node: current once it has
/// its exit status and output for its inputs as they are. When they
/// change, it asks the engine again (a hit if what it read still holds),
/// and the tool executes only on a miss (then its content-addressed
/// inputs are fetched first: until then they count by identity); an
/// execution in flight is
/// cancelled if something it has read changed, and one the kernel
/// aborted is tried again after a backoff. If an input is a run that
/// failed, it isn't executed.
pub struct Run {
    tool: &'static Tool,
    argv: Vec<String>,
    inputs: Vec<In>,
    /// What the engine looks it up and stores it under.
    key: RunKey,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// How many maps' evaluations use it: with none, it lets go of its
    /// output (asked for again, it asks the engine again).
    users: Cell<u32>,
    /// Itself, for the execution that gives it its result (`Worker::finish`).
    me: core::cell::OnceCell<&'static Run>,
    /// Its last good output as a variable of its own ([`last_good`](Self::last_good)).
    last_good: core::cell::OnceCell<&'static LastGood>,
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
    /// input that changed elsewhere leaves the result as it is; a live
    /// input's ([`In::Fs`]) are checked again to notice a change.
    read: RefCell<Vec<Option<Vec<u8>>>>,
}

impl Run {
    /// What became of it, once it's current.
    #[doc(hidden)]
    pub fn outcome(&self) -> Option<Outcome> {
        if !self.current() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => Some(Outcome::Ran(*status, out.clone())),
            State::Skipped(why) => Some(Outcome::Skipped(why.clone())),
            _ => None,
        }
    }

    /// Its execution in `worker` ended with `result` (exit status, output):
    /// its result, unless it has asked again since (its inputs changed).
    fn ran(&self, worker: &'static Worker, result: (u32, Tree)) {
        let mine = matches!(*self.state.borrow(), State::Running(w) if core::ptr::eq(w, worker));
        if mine {
            self.ended(result.0, result.1);
        }
    }

    /// Its result: exit status `status`, output `out` (its good output if
    /// it succeeded).
    fn ended(&self, status: u32, out: Tree) {
        let aborted = matches!(self.last.borrow().state, ExecutionState::Aborted(_));
        self.aborts.set(if aborted { (self.aborts.get().0 + 1, now_ms()) } else { (0, 0) });
        if status == 0 {
            *self.good.borrow_mut() = out.clone();
            self.goods.set(self.goods.get() + 1);
        }
        *self.state.borrow_mut() = State::Ended(status, out);
    }

    /// What its result read: `sets`, one per input (exported).
    fn read(&self, sets: Vec<Vec<u8>>) {
        *self.read.borrow_mut() = sets.into_iter().map(Some).collect();
    }

    /// True if what its result read of each live input is still so.
    fn live_holds(&self) -> bool {
        self.inputs.iter().zip(self.read.borrow().iter()).all(|(input, seen)| match (input, seen) {
            (In::Fs(fs), Some(set)) => Reads::hold_on(*fs, set),
            (In::Fs(_), None) => false,
            _ => true,
        })
    }

    /// True if what its result read of every input is still so (and no
    /// input run failed): the result stands for the inputs as they are.
    fn still_holds(&self) -> bool {
        self.failed_input().is_none()
            && self.inputs.iter().zip(self.read.borrow().iter()).all(|(input, seen)| match (input, seen) {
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
    pub fn executes_current(&self) -> bool {
        matches!(*self.state.borrow(), State::Running(w) if w.changed().is_none())
    }

    /// What its result read (an execution's, or the stored one the engine
    /// had), one line per observation, with its mount point; while it
    /// executes, what the execution has read so far.
    pub fn last_reads(&self) -> Vec<String> {
        if let State::Running(w) = *self.state.borrow() {
            return w.read_lines();
        }
        let read = self.read.borrow();
        self.tool.points.iter().zip(read.iter()).filter_map(|(at, set)| set.as_ref().map(|set| Reads::lines_of(at, set))).flatten().collect()
    }

    /// Its last good output as an input that doesn't follow its result:
    /// a run taking it (a server on the last `node_modules` that
    /// installed) is neither skipped when this run fails nor executed
    /// again, since the tree it holds stays. Current when this run is.
    /// The same variable each time (a run's identity is its inputs').
    pub fn last_good(&'static self) -> &'static LastGood {
        self.last_good.get_or_init(|| Box::leak(Box::new(LastGood(self))))
    }

    /// Its tool's name.
    pub fn tool_name(&self) -> &'static str {
        self.tool.name
    }

    /// An evaluation uses it.
    #[doc(hidden)]
    pub fn used(&self) {
        self.users.set(self.users.get() + 1);
    }

    /// An evaluation no longer uses it: with no other, its result goes
    /// (an execution in flight still ends and is stored).
    #[doc(hidden)]
    pub fn unused(&self) {
        self.users.set(self.users.get() - 1);
        if self.users.get() == 0 && matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            *self.good.borrow_mut() = Tree::empty();
        }
    }

    /// Its arguments, as a command line (for messages).
    pub fn label(&self) -> String {
        self.argv.join(" ")
    }

    /// Its inputs as they are now: each variable's tree's hash; an input
    /// run's result (its status and output, which a failure changes even
    /// though its last good output stays).
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.iter().map(|i| match (i, i.named()) {
            // Its identity, not its tree: fetching it changes nothing.
            (_, Some(id)) => purebin::hash::sha256(id.as_bytes()),
            (In::Var(v), None) => v.as_run().map_or_else(|| v.tree().hash(), Run::result_hash),
            (In::Fs(_), None) => [0; 32], // its reads are checked instead (`live_holds`)
        }).collect()
    }

    /// What its result is, as a hash: its output tree's for a success,
    /// else of its status and output (or why it wasn't executed).
    fn result_hash(&self) -> [u8; 32] {
        match &*self.state.borrow() {
            State::Ended(0, out) => out.hash(),
            State::Ended(status, out) => purebin::hash::sha256(&[&status.to_le_bytes()[..], &out.hash()].concat()),
            State::Skipped(why) => purebin::hash::sha256(why.as_bytes()),
            _ => [0; 32],
        }
    }

    /// Why it can't be executed: an input run that failed.
    fn failed_input(&self) -> Option<String> {
        self.inputs.iter().find_map(|i| {
            let In::Var(v) = i else { return None };
            let r = v.as_run()?;
            match r.outcome()? {
                Outcome::Ran(0, _) => None,
                Outcome::Ran(status, _) => Some(format!("`{}` failed (exit {status})", r.label())),
                Outcome::Skipped(why) => Some(why),
            }
        })
    }

    /// Asks the engine: its result, an execution in flight to wait for,
    /// or a worker started.
    fn ask(&self) {
        if let Some(why) = self.failed_input() {
            *self.state.borrow_mut() = State::Skipped(why);
            return;
        }
        let label = self.label();
        let inputs = &self.inputs;
        // A record holds if what it read of each input is still so.
        let holds = |sets: &[Vec<u8>]| sets.len() == inputs.len() && inputs.iter().zip(sets).all(|(input, set)| input.holds(set));
        let mut started = None;
        let mut start = || {
            purebin::klog!("tool {}: running `{label}`", self.tool.name);
            let me = *self.me.get().expect("a run knows itself");
            let w = self.tool.spawn(me, inputs);
            started = Some(w);
            w as &'static dyn Node
        };
        // It can execute only with its content-addressed inputs here; until
        // then the engine only says whether something stored holds.
        let here = inputs.iter().filter(|i| i.named().is_some()).all(|i| i.var().current());
        let answer = engine().decide(&self.key, &holds, here.then_some(&mut start as &mut dyn FnMut() -> &'static dyn Node));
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
                purebin::klog!("tool {}: `{label}` is in flight: waiting for it", self.tool.name);
                State::Waiting(flight)
            }
            Answer::Execute => {
                self.executions.set(self.executions.get() + 1);
                State::Running(started.expect("tool: the execution started"))
            }
            Answer::Miss => {
                purebin::klog!("tool {}: `{label}` must execute: fetching its inputs", self.tool.name);
                State::Fetching
            }
        };
        *self.state.borrow_mut() = state;
    }
}

impl Node for Run {
    fn current(&self) -> bool {
        matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) && self.seen.borrow().as_ref() == Some(&self.hashes()) && self.live_holds() && !self.retry_due()
    }

    /// Its inputs (variables, other runs), and the execution it waits for.
    /// A content-addressed input only once it must execute (`Fetching`,
    /// `Running`): to decide, its identity is enough, so nothing fetches it
    /// for a run the engine answers.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        let contents = matches!(*self.state.borrow(), State::Fetching | State::Running(_));
        for i in &self.inputs {
            match *i {
                In::Var(v) if contents || i.named().is_none() => each(v),
                _ => {}
            }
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
            let live = self.inputs.iter().any(|i| matches!(i, In::Fs(_)));
            let Some(path) = (*self.seen.borrow() != now || live).then(|| w.changed()).flatten() else { return Step::Waits };
            purebin::klog!("tool {}: {} changed: cancelling `{}`", self.tool.name, core::str::from_utf8(&path).unwrap_or("?"), self.label());
            *self.next_cause.borrow_mut() = Some((path, now_ms()));
            self.cancels.set(self.cancels.get() + 1);
            w.cancel(&self.key);
            *self.seen.borrow_mut() = now;
            self.ask();
            return Step::Moved;
        }
        if *self.seen.borrow() != now || (matches!(*self.state.borrow(), State::Ended(..)) && !self.live_holds()) {
            let stands = matches!(*self.state.borrow(), State::Ended(..)) && self.still_holds();
            *self.seen.borrow_mut() = now;
            if !stands {
                self.ask();
            }
            return Step::Moved;
        }
        if self.retry_due() {
            purebin::klog!("tool {}: retrying `{}` (aborted)", self.tool.name, self.label());
            self.ask();
            return Step::Moved;
        }
        // A wait is over, or its inputs' trees are here (advanced only once
        // its inputs, now with them, are current): ask again.
        if !matches!(*self.state.borrow(), State::Waiting(flight) if flight.current()) && !matches!(*self.state.borrow(), State::Fetching) {
            return Step::Waits;
        }
        self.ask();
        Step::Moved
    }
}

/// A run's last good output, not its result ([`Run::last_good`]).
pub struct LastGood(&'static Run);

impl Node for LastGood {
    fn current(&self) -> bool {
        self.0.current()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

/// The run's last good output; not a run (`as_run`: its failures aren't
/// followed).
impl Var for LastGood {
    fn tree(&self) -> Tree {
        self.0.tree()
    }
}

impl From<&'static LastGood> for Mounted {
    fn from(v: &'static LastGood) -> Mounted {
        Mounted::Var(v)
    }
}

/// Its last good output (empty until it has one): an input of another
/// run, or mounted by a program. A failed execution leaves the last good
/// one in place. As an input of another run, its result is followed: a
/// failure makes that run skipped (else [`last_good`](Run::last_good)).
impl Var for Run {
    fn tree(&self) -> Tree {
        self.good.borrow().clone()
    }
    fn as_run(&self) -> Option<&Run> {
        Some(self)
    }
}

impl From<&'static Run> for Mounted {
    fn from(run: &'static Run) -> Mounted {
        Mounted::Var(run)
    }
}

/// Known once it has its result for its inputs as they are: its exit
/// status (1 if it wasn't executed: an input run failed; an aborted
/// execution's is [`EXIT_ABORTED`](purebin::kernel::EXIT_ABORTED)).
impl purebin::exit_code::ExitCode for Run {
    fn status(&self) -> Option<u32> {
        match self.outcome()? {
            Outcome::Ran(status, _) => Some(status),
            Outcome::Skipped(_) => Some(1),
        }
    }
}
