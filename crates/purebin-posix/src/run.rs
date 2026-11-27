//! [`Run`]: one run of a program, everything rules and the dashboard show
//! of it, and [`Runs`]: a program's last run, kept current as it runs.
//!
//! A run is either one that happened (recorded here: its state, its
//! terminal output, what started it) or one the action cache restored
//! instead of running the program ([`Runs::restored`]). Both are the same
//! value, so whatever shows the last run shows a cache hit like a run.
//!
//! A run ends in one of two ways: it exits with a status, its result
//! (whatever the status: a failing test is a result too), or the kernel
//! aborts it ([`Program::abort`]) because it couldn't give the run an
//! input. An aborted run isn't a result: rules start it again after a
//! backoff ([`Runs::due`]: 5 s, doubling up to a minute).

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{Ended, Program, Subsystem};

use crate::fs::Reads;

/// Where a run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The program hasn't started yet.
    Waiting,
    Running,
    Exited(u32),
    /// Ended by the kernel, which couldn't give it an input: why.
    Aborted(&'static str),
}

/// How much of a run's terminal output is kept (its end).
pub const TERMINAL_KEPT: usize = 64 << 10;

/// One run of a program (see the [module docs](self)).
#[derive(Clone)]
pub struct Run {
    pub state: State,
    /// What it wrote to the console (stdout and stderr): the last
    /// [`TERMINAL_KEPT`] bytes.
    pub terminal: Vec<u8>,
    /// Bytes dropped from the front of `terminal`.
    pub dropped: usize,
    /// The path whose change started it, and when (ms since boot); `None`
    /// for the first.
    pub cause: Option<(Vec<u8>, u64)>,
    /// Restored from the action cache: the program didn't run.
    pub cached: bool,
}

impl Run {
    fn new(state: State, cause: Option<(Vec<u8>, u64)>) -> Run {
        Run { state, terminal: Vec::new(), dropped: 0, cause, cached: false }
    }
}

/// A program's last run (see the [module docs](self)).
pub struct Runs {
    program: &'static Program,
    last: RefCell<Run>,
    /// What starts the next run: the path that changed ([`due`](Self::due)).
    next_cause: RefCell<Option<(Vec<u8>, u64)>>,
    /// Aborted runs in a row, and when the last ended (ms since boot).
    aborts: Cell<(u32, u64)>,
}

/// The first retry after an aborted run (ms); it doubles up to [`RETRY_MAX_MS`].
pub const RETRY_FIRST_MS: u64 = 5_000;
/// The longest wait before a retry (ms).
pub const RETRY_MAX_MS: u64 = 60_000;

fn now_ms() -> u64 {
    purebin::clock::uptime_ns() / 1_000_000
}

impl Runs {
    /// Records the runs of `program` (from its first: make it in the
    /// harness's setup). Lives for the rest of the run.
    pub fn new(program: &'static Program) -> &'static Runs {
        let runs: &'static Runs = Box::leak(Box::new(Runs { program, last: RefCell::new(Run::new(State::Waiting, None)), next_cause: RefCell::default(), aborts: Cell::new((0, 0)) }));
        purebin::kernel::register_subsystem(runs);
        runs
    }

    /// The last run (the current one while the program runs).
    pub fn last(&self) -> Run {
        self.last.borrow().clone()
    }

    /// True if the program should run again: a path it read (`reads`)
    /// changed (the next run's cause), or its last run was aborted and the
    /// retry is due (5 s after the first abort in a row, doubling up to a
    /// minute). Says why on the kernel log.
    pub fn due(&self, reads: &[&'static Reads]) -> bool {
        if let Some(path) = reads.iter().find_map(|r| r.changed()) {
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

    /// A stored run takes the place of running the program (a cache hit):
    /// it exited with `status`, having written `terminal`.
    pub fn restored(&self, status: u32, terminal: Vec<u8>) {
        let mut run = Run::new(State::Exited(status), self.next_cause.take());
        run.terminal = terminal;
        run.cached = true;
        *self.last.borrow_mut() = run;
        self.aborts.set((0, 0));
    }

    fn is(&self, p: &Program) -> bool {
        core::ptr::eq(p, self.program)
    }
}

impl Subsystem for Runs {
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
}
