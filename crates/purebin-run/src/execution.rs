//! [`Execution`]: one execution of a tool's run, everything the
//! dashboard shows of it. A [`Run`](super::Run) keeps its last
//! execution up to date as it runs.
//!
//! An execution is either one that happened (its state, its terminal
//! output, what started it) or one the action cache restored instead of
//! running the program. Both are the same value, so whatever shows the
//! last execution shows a cache hit like one that ran.
//!
//! An execution ends in one of two ways: it exits with a status, its result
//! (whatever the status: a failing test is a result too), or the kernel
//! aborts it ([`Process::abort`](purebin_machine::Process::abort)) because it
//! couldn't give the run an input. An aborted run isn't a result: the run
//! executes again after a backoff (5 s, doubling up to a minute), or,
//! aborted because an input's file can't be had and the input's producer
//! makes it again, decides again once that input is ready.

use alloc::vec::Vec;

/// Where an execution is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The program hasn't started yet.
    Waiting,
    Running,
    /// A startup's ([`Tool::start`](super::Tool::start)), stopped at its
    /// first read of descriptor 3 or at its exit: its runs continue it.
    Stopped,
    Exited(u32),
    /// Ended by the kernel (an input it couldn't give, a call it can't
    /// serve): why, and whether it's executed again after a backoff.
    Aborted(purebin_machine::Abort),
}

/// How much of an execution's terminal output is kept (its end).
pub const TERMINAL_KEPT: usize = 64 << 10;

/// One execution of a run (see the [module docs](self)).
#[derive(Clone)]
pub struct Execution {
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
    /// When the program started and ended (ms since boot): `None` before,
    /// and neither for one restored from the cache.
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
}

impl Execution {
    pub(crate) fn new(state: State, cause: Option<(Vec<u8>, u64)>) -> Execution {
        Execution {
            state,
            terminal: Vec::new(),
            dropped: 0,
            cause,
            cached: false,
            started_ms: None,
            ended_ms: None,
        }
    }
}
