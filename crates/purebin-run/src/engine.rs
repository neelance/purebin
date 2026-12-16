//! The engine of runs (see the [module docs](super)): what decides
//! whether a run needs an execution, and keeps what one produced.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin_graph::Node;
use purebin_machine::{Ended, KernelLocked};
use purebin_posix::fs::{ReadSet, Tree, Use};

use crate::Run;

/// What a run is looked up and stored under: its stage's part and its
/// arguments (the engine adds what else says what the run does, such as
/// the kernel's identity, or the tool's label instead:
/// [`Tool::identity`](super::Tool::identity)), with the values it depends
/// on ([`Tool::depends_on`](super::Tool::depends_on)). What it mounts is
/// checked separately.
pub struct RunKey<'a> {
    pub stage: &'static StageKey,
    pub argv: &'a [String],
    /// In the order its stages gave them.
    pub values: Vec<String>,
    /// The run itself, which makes a stored output's contents again if
    /// they can't be had ([`Run::make_again`]).
    pub run: &'static Run,
}

/// A run key's part that its stage gives every run of it, made once.
pub struct StageKey {
    /// Its tool's shape (a hash of the tool's position among the kernel's
    /// tools and of its stages' mount points, syscall lines, environment,
    /// stdout and snapshot arguments): with the kernel's identity, what
    /// the reads can't see. A labelled tool's key leaves it out: the
    /// labels stand for that, in any kernel.
    pub tool: u64,
    pub env: &'static [&'static str],
    /// Its mount points, each with whether it's read-only, in the order
    /// of its read sets (one per point): a record's sets are read by
    /// position, so a record taken with other points must not match,
    /// labelled or not.
    pub points: &'static [(&'static str, bool)],
    /// The tool's label, standing for what the kernel gives its processes
    /// (else the kernel image does).
    pub identity: Option<&'static str>,
    /// How many of its mounts, the first ones, a label covers
    /// ([`Tool::mounts_identity`](crate::Tool::mounts_identity)): their
    /// reads aren't in its records (its read sets are the other points'),
    /// and its key holds no architecture. 0 without an `identity`.
    pub covered: usize,
}

/// The shape of one input's read set
/// ([`ReadSet::shape`](purebin_posix::fs::ReadSet::shape)), with the
/// text's SHA-256. A run keeps what an input showed in a shape's ways by
/// the input's tree and the shape's hash: runs over the same inputs check
/// the same shapes.
#[derive(Clone)]
pub struct Shape {
    pub hash: [u8; 32],
    pub text: Rc<[u8]>,
}

/// An engine's answer to a run about to decide ([`Engine::decide`]).
pub enum Answer {
    /// A stored execution whose reads hold now: its exit status, output
    /// tree, terminal output and read sets (one per mount point of its
    /// tool, in the order [`Tool::mount`](super::Tool::mount) gave them,
    /// then the root's if none was mounted at `/`).
    Hit(u32, Tree, Vec<u8>, Vec<ReadSet>),
    /// An execution with the same key is in flight: decide again once
    /// this node is ready (that execution stored).
    Wait(&'static dyn Node),
    /// The engine asks where it keeps results (the host): decide again
    /// once this node is ready.
    Asking(&'static dyn Node),
    /// The execution started (`start`).
    Execute,
    /// Nothing stored holds and nothing is in flight, and no `start` was
    /// given: the run must execute (once its inputs' contents are here).
    Miss,
}

/// What decides whether a run needs an execution, and keeps what one
/// produced (see the [module docs](super)).
pub trait Engine {
    /// A stored execution of `key` whose read sets hold now, or
    /// [`Answer::Asking`] while the engine still reads where it keeps them.
    /// Otherwise it waits for an execution of `key` in flight; else `start`
    /// starts one and returns the node that will store it (holding the
    /// claim); else, without `start`, [`Answer::Miss`].
    ///
    /// `observe` takes the shapes of a stored execution's read sets
    /// ([`ReadSet::shape`]: one per input,
    /// then the tool's root's and own files') and returns what the inputs
    /// show in those ways now. The execution holds if that equals its read
    /// sets. `None`: the shapes are for other inputs.
    fn decide(
        &'static self,
        key: &RunKey<'_>,
        observe: &dyn Fn(&[Shape]) -> Option<Vec<ReadSet>>,
        start: Option<&mut dyn FnMut() -> &'static dyn Node>,
    ) -> Answer;
    /// Stores an execution of `key` that `ended` (an abort isn't a
    /// result), with its output, reads and terminal output; ends its claim.
    fn store(
        &'static self,
        key: &RunKey<'_>,
        ended: Ended,
        output: &Tree,
        reads: &[ReadSet],
        terminal: &[u8],
    );
    /// The tree at `path` (normalized; `b""` for all of it) of `output`,
    /// a run's output (its result's), is used by a run ([`Var::used`];
    /// called in an execution's first read: note it, and store it later).
    /// Its identity is kept under `output`'s and `path`, for a later boot
    /// to have without the contents ([`Tree::part`]). If its
    /// contents are used, they are kept too (stored if they weren't), under
    /// that part's own hash, where a later boot's executions can have them.
    /// Nothing by default.
    ///
    /// [`Var::used`]: purebin_posix::fs::Var::used
    fn keep(&'static self, _output: &Tree, _path: &[u8], _what: Use) {}
}

/// The plain engine: every run is executed, nothing is kept.
struct Plain;

impl Engine for Plain {
    fn decide(
        &'static self,
        _key: &RunKey<'_>,
        _observe: &dyn Fn(&[Shape]) -> Option<Vec<ReadSet>>,
        start: Option<&mut dyn FnMut() -> &'static dyn Node>,
    ) -> Answer {
        match start {
            Some(start) => {
                start();
                Answer::Execute
            }
            None => Answer::Miss,
        }
    }
    fn store(
        &'static self,
        _key: &RunKey<'_>,
        _ended: Ended,
        _output: &Tree,
        _reads: &[ReadSet],
        _terminal: &[u8],
    ) {
    }
}

static ENGINE: KernelLocked<Cell<&'static dyn Engine>> = KernelLocked::new(Cell::new(&Plain));

/// Runs are decided by `engine` from now on (at setup: for every run).
pub fn use_engine(engine: &'static dyn Engine) {
    ENGINE.set(engine);
}

pub(crate) fn engine() -> &'static dyn Engine {
    ENGINE.get()
}
