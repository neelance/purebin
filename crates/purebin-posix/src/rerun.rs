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
//! an input) is started again after a backoff ([`Runs::due`]).
//!
//! A cached action (`purebin_host::cache`) is the same [`Action`], with
//! a [`Memo`]: before running, a stored run whose reads hold takes its
//! place.
//!
//! Shortcut: changes are noticed only while the CPU is idle, when the
//! scheduler takes a step (cheaply: versions first, `Reads::changed`).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin::kernel::{Ended, Node, Program, Subsystem};
use crate::fs::{Files, Reads};
use crate::run::{Run, Runs};

/// Where runs of an action are remembered (the action cache,
/// `purebin_host::cache`): a run whose reads still hold takes the place
/// of running the program.
pub trait Memo {
    /// What its runs are stored as (for the log and the summary).
    fn name(&self) -> &str;
    /// A stored run of `program` whose read sets (one per `reads`) all
    /// hold now: it takes the run's place (the reads are loaded, its
    /// output published as the run would have). Its exit status and
    /// terminal output.
    fn lookup(&self, program: &'static Program, reads: &[&'static Reads]) -> Option<(u32, Vec<u8>)>;
    /// Stores the run that `ended` (an abort isn't a result).
    fn store(&self, program: &'static Program, ended: Ended, reads: &[&'static Reads], terminal: &[u8]);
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

/// A program kept current (`docs/DEMAND.md`): run when needed, again when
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
    /// Its last run: one that happened, or one a memo restored.
    runs: &'static Runs,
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
        program.start_later().on_demand();
        let action: &'static Action = Box::leak(Box::new(Action { program, reads: files.inputs(), memo, phase: Cell::new(Phase::Decide), ran: Cell::new(0), hits: Cell::new(0), runs: Runs::new(program) }));
        purebin::kernel::register_subsystem(action); // its summary line
        action
    }

    /// Makes it a goal: for harness code that reads its output outside a
    /// mount (a test's driver).
    pub fn demand(&'static self) {
        purebin::kernel::goal(self);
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
}

impl Node for Action {
    /// It decided (a memo's run, or a run that ended) and nothing that run
    /// read changed since. Noticing a change makes it decide again.
    fn current(&self) -> bool {
        if self.phase.get() == Phase::Done && self.runs.due(&self.reads) {
            self.phase.set(Phase::Decide);
        }
        self.phase.get() == Phase::Done
    }

    /// What its program needs: its mounts' values, what it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        self.program.inputs(each);
    }

    /// Needed, its inputs current: answer from the memo, or run the
    /// program; once the run ended, store it; while it runs, start it
    /// again if what it read changed.
    fn advance(&self) -> bool {
        let p = self.program;
        match self.phase.get() {
            Phase::Done => false,
            Phase::Decide => {
                if let Some(memo) = self.memo {
                    if let Some((status, terminal)) = memo.lookup(p, &self.reads) {
                        purebin::klog!("[{}] cache hit for {}: not running it", p.name(), memo.name());
                        self.runs.restored(status, terminal);
                        self.hits.set(self.hits.get() + 1);
                        self.phase.set(Phase::Done);
                        return true;
                    }
                    purebin::klog!("[{}] cache miss for {}: running it", p.name(), memo.name());
                }
                self.ran.set(self.ran.get() + 1);
                self.phase.set(Phase::Running);
                p.restart();
                true
            }
            Phase::Running => match p.ended() {
                Some(ended) => {
                    if let Some(memo) = self.memo {
                        memo.store(p, ended, &self.reads, &self.runs.last().terminal);
                    }
                    // An abort isn't a result: retried after a backoff.
                    self.phase.set(Phase::Done);
                    true
                }
                None if self.runs.due(&self.reads) => {
                    self.ran.set(self.ran.get() + 1);
                    p.restart();
                    true
                }
                None => false,
            },
        }
    }

    /// What the program read may change from outside (a host directory,
    /// the harness): it then runs again. The kernel watches until stopped.
    fn waits_outside(&self) -> bool {
        true
    }
}

impl Subsystem for Action {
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
        self.runs.last()
    }
    fn reads(&self) -> &[&'static Reads] {
        &self.reads
    }
    fn note(&self) -> Option<String> {
        self.memo.map(|_| alloc::format!("cache: {} hits, ran {} times", self.hits.get(), self.ran.get()))
    }
}
