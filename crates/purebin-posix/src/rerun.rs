//! Re-running a program when what it read has changed.
//!
//! ```ignore
//! files.mount("/app", app);                       // a Source or a host directory: an input
//! sys::rerun::when_changed(server, files);        // what it read of its inputs
//! ```
//!
//! Whenever the CPU is idle (every thread blocked, or the program exited),
//! the program's [`Reads`] are checked again; if any path would now look
//! different, the reads are cleared and the program restarts
//! ([`Program::restart`]), recording its reads afresh. This works the same
//! for a program that exits (a build step: run again when its inputs
//! change) and one that keeps running (a server: restarted). The kernel
//! keeps running after every program has exited, waiting for changes.
//!
//! A run the kernel aborted ([`Program::abort`]: it couldn't give the run
//! an input) is started again after a backoff (5 s, doubling up to a
//! minute: [`RETRY_FIRST_MS`], [`RETRY_MAX_MS`]).
//!
//! A cached action (`purebin_host::cache`) is the same [`Action`], with
//! a [`Memo`]: before running, a stored run whose reads hold takes its
//! place, and while a run with the same key is in flight (another
//! action's), it waits for that run's result.
//!
//! Shortcut: changes are noticed only while the CPU is idle, when the
//! scheduler takes a step (cheaply: an input still holding the same tree
//! isn't re-read, `Reads::changed`).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{Ended, Node, Program, Step, Subsystem};
use crate::fs::{Files, Reads};
use crate::run::{Run, State, TERMINAL_KEPT};

/// The first retry after an aborted run (ms); it doubles up to [`RETRY_MAX_MS`].
pub const RETRY_FIRST_MS: u64 = 5_000;
/// The longest wait before a retry (ms).
pub const RETRY_MAX_MS: u64 = 60_000;

fn now_ms() -> u64 {
    purebin::clock::uptime_ns() / 1_000_000
}

/// Where runs of an action are remembered (the action cache,
/// `purebin_host::cache`): a run whose reads still hold takes the place
/// of running the program.
pub trait Memo {
    /// What its runs are stored as (for the log and the summary).
    fn name(&self) -> &str;
    /// What to do instead of, or before, running `program` with read sets
    /// `reads` (one per input).
    fn decide(&self, program: &'static Program, reads: &[&'static Reads]) -> Decision;
    /// Stores the run that `ended` (an abort isn't a result), and ends
    /// its claim.
    fn store(&self, program: &'static Program, ended: Ended, reads: &[&'static Reads], terminal: &[u8]);
}

/// A [`Memo`]'s answer to an action about to decide.
pub enum Decision {
    /// A stored run whose read sets all hold now takes the run's place
    /// (the reads are loaded, its output published as the run would
    /// have): its exit status and terminal output.
    Hit(u32, Vec<u8>),
    /// A run with the same key is in flight: decide again once this node
    /// is current (that run stored).
    Wait(&'static dyn Node),
    /// Run it: the run is claimed until it's stored.
    Run,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Answer from the memo, or run the program.
    Decide,
    /// The program runs.
    Running,
    /// Up to date (or its run was aborted): watching what it read (and the
    /// retry of an aborted run).
    Done,
}

/// A program kept current (a [`Node`]): run when needed, again when
/// what it read changed (also while it still runs: a server restarts),
/// answered from a [`Memo`] when it has one (a cached action,
/// `purebin_host::cache`).
pub struct Action {
    program: &'static Program,
    reads: Vec<&'static Reads>,
    memo: Option<&'static dyn Memo>,
    phase: Cell<Phase>,
    ran: Cell<u32>,
    hits: Cell<u32>,
    /// Its last run: one that happened, or one a memo restored (kept
    /// current through the program's hooks).
    last: RefCell<Run>,
    /// What starts the next run: the path that changed ([`due`](Self::due)).
    next_cause: RefCell<Option<(Vec<u8>, u64)>>,
    /// Aborted runs in a row, and when the last ended (ms since boot).
    aborts: Cell<(u32, u64)>,
    /// A run in flight it waits for ([`Decision::Wait`]).
    waiting: Cell<Option<&'static dyn Node>>,
}

/// Runs `program` and runs it again whenever what it read of its inputs
/// changed: the tracked mounts of `files`, its `Files` ([`Files::inputs`];
/// mount them first). A goal: it's kept current from boot.
pub fn when_changed(program: &'static Program, files: &Files) -> &'static Action {
    let action = Action::new(program, files, None);
    purebin::kernel::goal(action);
    action
}

impl Action {
    /// `program` as an action over the tracked mounts of `files`,
    /// remembered by `memo` if any. Not a goal: something must need it
    /// ([`when_changed`] makes one a goal; a cached action is needed
    /// through its output). The action starts the program, not the
    /// kernel. Lives for the rest of the run.
    pub fn new(program: &'static Program, files: &Files, memo: Option<&'static dyn Memo>) -> &'static Action {
        let action: &'static Action = Box::leak(Box::new(Action { program, reads: files.inputs(), memo, phase: Cell::new(Phase::Decide), ran: Cell::new(0), hits: Cell::new(0), last: RefCell::new(Run::new(State::Waiting, None)), next_cause: RefCell::default(), aborts: Cell::new((0, 0)), waiting: Cell::new(None) }));
        purebin::kernel::register_subsystem(action); // its program's hooks, its summary line
        action
    }

    /// How often the program ran (memo misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often a stored run took a run's place.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    fn name(&self) -> &str {
        self.memo.map_or("rerun", |m| m.name())
    }

    /// True if the program should run again: a path it read changed (the
    /// next run's cause), or its last run was aborted and the retry is due
    /// (5 s after the first abort in a row, doubling up to a minute). Says
    /// why on the kernel log.
    fn due(&self) -> bool {
        if let Some(path) = self.reads.iter().find_map(|r| r.changed()) {
            purebin::klog!("[{}] {} changed", self.program.name(), core::str::from_utf8(&path).unwrap_or("?"));
            *self.next_cause.borrow_mut() = Some((path, now_ms()));
            return true;
        }
        let (n, at) = self.aborts.get();
        let wait = (RETRY_FIRST_MS << n.saturating_sub(1).min(8)).min(RETRY_MAX_MS);
        let retry = matches!(self.last.borrow().state, State::Aborted(_)) && now_ms() >= at + wait;
        if retry {
            purebin::klog!("[{}] retrying the aborted run", self.program.name());
        }
        retry
    }

    /// True while its program runs on inputs that are current and haven't
    /// changed since the run started: a server serving what it should
    /// (`purebin_net::Net::serving`).
    pub fn up_to_date(&self) -> bool {
        let mut inputs = true;
        self.program.inputs(&mut |n| inputs &= n.current());
        inputs && self.program.is_running() && self.reads.iter().all(|r| r.changed().is_none())
    }

    fn is(&self, p: &Program) -> bool {
        core::ptr::eq(p, self.program)
    }
}

impl Node for Action {
    /// It decided (a memo's run, or a run that ended) and nothing that run
    /// read changed since. Noticing a change makes it decide again.
    fn current(&self) -> bool {
        if self.phase.get() == Phase::Done && self.due() {
            self.phase.set(Phase::Decide);
        }
        self.phase.get() == Phase::Done
    }

    /// What its program needs: its mounts' values, what it waits for;
    /// and a run in flight it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        self.program.inputs(each);
        if let Some(n) = self.waiting.get() {
            each(n);
        }
    }

    /// Needed, its inputs current: answer from the memo, or run the
    /// program; once the run ended, store it; while it runs, start it
    /// again if what it read changed.
    fn advance(&self) -> Step {
        let p = self.program;
        match self.phase.get() {
            Phase::Done => Step::Waits,
            Phase::Decide => {
                self.waiting.set(None);
                if let Some(memo) = self.memo {
                    match memo.decide(p, &self.reads) {
                        Decision::Wait(run) => {
                            purebin::klog!("[{}] a run of {} is in flight: waiting for it", p.name(), memo.name());
                            self.waiting.set(Some(run));
                            return Step::Moved;
                        }
                        Decision::Hit(status, terminal) => {
                            purebin::klog!("[{}] cache hit for {}: not running it", p.name(), memo.name());
                            let mut run = Run::new(State::Exited(status), self.next_cause.take());
                            run.terminal = terminal;
                            run.cached = true;
                            *self.last.borrow_mut() = run;
                            self.aborts.set((0, 0));
                            self.hits.set(self.hits.get() + 1);
                            self.phase.set(Phase::Done);
                            return Step::Moved;
                        }
                        Decision::Run => purebin::klog!("[{}] cache miss for {}: running it", p.name(), memo.name()),
                    }
                }
                self.ran.set(self.ran.get() + 1);
                self.phase.set(Phase::Running);
                p.restart();
                Step::Moved
            }
            Phase::Running => match p.ended() {
                Some(ended) => {
                    if let Some(memo) = self.memo {
                        memo.store(p, ended, &self.reads, &self.last.borrow().terminal);
                    }
                    // An abort isn't a result: retried after a backoff.
                    self.phase.set(Phase::Done);
                    Step::Moved
                }
                None if self.due() => {
                    self.ran.set(self.ran.get() + 1);
                    p.restart();
                    Step::Moved
                }
                None => Step::Waits,
            },
        }
    }

}

/// Its program's last run's status (restored from the cache, or run),
/// known while the action is current: an input it read changing makes it
/// unknown until the action has decided again. An aborted run's is
/// [`EXIT_ABORTED`](purebin::kernel::EXIT_ABORTED).
impl purebin::exit_code::ExitCode for Action {
    fn status(&self) -> Option<u32> {
        if !self.current() {
            return None;
        }
        match self.last.borrow().state {
            State::Exited(status) => Some(status),
            State::Aborted(_) => Some(purebin::kernel::EXIT_ABORTED),
            State::Waiting | State::Running => None,
        }
    }
}

impl Subsystem for Action {
    /// Its last run was aborted: it's retried after a backoff, so the
    /// kernel stays up meanwhile.
    fn keeps_alive(&self) -> bool {
        matches!(self.last.borrow().state, State::Aborted(_))
    }

    fn run_starting(&self, p: &'static Program) {
        if self.is(p) {
            *self.last.borrow_mut() = Run::new(State::Running, self.next_cause.take());
        }
    }

    fn program_exited(&self, p: &'static Program) {
        if !self.is(p) {
            return;
        }
        match p.ended() {
            Some(Ended::Exited(status)) => {
                self.last.borrow_mut().state = State::Exited(status);
                self.aborts.set((0, 0));
            }
            Some(Ended::Aborted(why)) => {
                self.last.borrow_mut().state = State::Aborted(why);
                self.aborts.set((self.aborts.get().0 + 1, now_ms()));
            }
            None => {}
        }
    }

    fn program_wrote(&self, p: &'static Program, bytes: &[u8]) {
        if !self.is(p) {
            return;
        }
        let mut run = self.last.borrow_mut();
        run.terminal.extend_from_slice(bytes);
        if run.terminal.len() > TERMINAL_KEPT {
            let cut = run.terminal.len() - TERMINAL_KEPT * 3 / 4;
            run.terminal.drain(..cut);
            run.dropped += cut;
        }
    }

    fn summary(&self) {
        let paths: usize = self.reads.iter().map(|r| r.len()).sum();
        purebin::klog!("  {} {}: ran {} times, {} cache hits; last run read {paths} paths", self.name(), self.program.name(), self.ran.get(), self.hits.get());
    }
}

/// A rule that (re)runs a program, as the dashboard
/// ([`purebin_dashboard`](purebin_dashboard)) shows it: an [`Action`],
/// with a memo or not.
pub trait Rule {
    /// The program it runs.
    fn program(&self) -> &'static Program;
    /// How often it restarted the program.
    fn restarts(&self) -> u32;
    /// The program's last run: one that happened, or one restored from
    /// the action cache.
    fn last_run(&self) -> Run;
    /// What the program read.
    fn reads(&self) -> &[&'static Reads];
    /// A line about it (e.g. cache hits).
    fn note(&self) -> Option<String> {
        None
    }
}

impl Rule for Action {
    fn program(&self) -> &'static Program {
        self.program
    }
    fn restarts(&self) -> u32 {
        self.ran.get().saturating_sub(1)
    }
    fn last_run(&self) -> Run {
        self.last.borrow().clone()
    }
    fn reads(&self) -> &[&'static Reads] {
        &self.reads
    }
    fn note(&self) -> Option<String> {
        self.memo.map(|_| alloc::format!("cache: {} hits, ran {} times", self.hits.get(), self.ran.get()))
    }
}
