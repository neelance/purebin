//! The engine of runs (see the [module docs](super)): what decides
//! whether a run needs an execution, and keeps what one produced.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use purebin_graph::Node;
use purebin_machine::Ended;
use purebin_machine::syscall::Errno;
use purebin_posix::fs::{Reads, Tree};

/// What a run is looked up and stored under: its tool, arguments and
/// environment (the engine adds what else says what the run does, such
/// as the kernel's identity, or the tool's label instead:
/// [`Tool::identity`](super::Tool::identity)). Its inputs are checked
/// separately.
pub struct RunKey {
    /// Its tool's position among the kernel's tools: with the kernel's
    /// identity, its setup (syscall table, mount points),
    /// which the reads can't see. A labelled tool's key leaves it out:
    /// the label stands for that, in any kernel.
    pub tool: usize,
    pub argv: Vec<String>,
    pub env: &'static [&'static str],
    /// The tool's label, standing for what the kernel gives its processes
    /// (else the kernel image does).
    pub identity: Option<&'static str>,
}

/// One input's read set ([`Reads::export`](purebin_posix::fs::Reads::export)'s
/// text), or its shape ([`Reads::shape`](purebin_posix::fs::Reads::shape)), with
/// the text's SHA-256: equal hashes, equal sets. A run keeps what an input
/// showed in a shape's ways by the input's tree and the shape's hash
/// (runs over the same inputs check the same shapes), and an engine can
/// key what it stores by the hashes instead of the texts.
#[derive(Clone)]
pub struct Set {
    pub hash: [u8; 32],
    pub text: Rc<[u8]>,
}

impl Set {
    /// The set `text`, hashed.
    pub fn new(text: Rc<[u8]>) -> Set {
        Set {
            hash: purebin_machine::hash::sha256(&text),
            text,
        }
    }
}

/// An engine's answer to a run about to decide ([`Engine::decide`]).
pub enum Answer {
    /// A stored execution whose reads hold now: its exit status, output
    /// tree, terminal output and read sets (one per input, then the
    /// tool's root's if it isn't an input: [`Tool::root`](super::Tool::root),
    /// then its own files': [`Tool::files`](super::Tool::files)).
    Hit(u32, Tree, Vec<u8>, Vec<Vec<u8>>),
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
    /// A stored execution of `key` whose read sets hold now (while it
    /// reads where it keeps them, [`Answer::Asking`]: asked again later);
    /// else, if one with this key is in flight, wait for it; else `start` starts
    /// one (the node that will store it, which holds the claim), or
    /// without a `start`, [`Answer::Miss`] (no claim). `observe` gives,
    /// for the shapes of a stored execution's read sets
    /// ([`Reads::shape`](purebin_posix::fs::Reads::shape): one per input, in
    /// order, then the tool's root's and own files'), what the inputs
    /// show in those ways now: that execution holds when they equal its
    /// read sets (`None`: shapes for other inputs).
    fn decide(
        &'static self,
        key: &RunKey,
        observe: &dyn Fn(&[Set]) -> Option<Vec<Set>>,
        start: Option<&mut dyn FnMut() -> &'static dyn Node>,
    ) -> Answer;
    /// Stores an execution of `key` that `ended` (an abort isn't a
    /// result), with its output, reads and terminal output; ends its claim.
    fn store(
        &'static self,
        key: &RunKey,
        ended: Ended,
        output: &Tree,
        reads: &[&Reads],
        terminal: &[u8],
    ) -> Result<(), Errno>;
    /// A run's output (its result's) is an input of an execution: kept
    /// where a later boot's executions can have its contents (stored if
    /// it wasn't). Nothing by default.
    fn keep(&'static self, _output: &Tree) {}
    /// The tree at `path` (normalized) of `tree` (a run's output, here)
    /// is an input of an execution: the identity there kept where a
    /// later boot can have it without the contents ([`Load::hash_at`](purebin_posix::fs::Load::hash_at)).
    /// Nothing by default.
    fn keep_at(&'static self, _tree: &Tree, _path: &[u8]) {}
}

/// The plain engine: every run is executed, nothing is kept.
struct Plain;

impl Engine for Plain {
    fn decide(
        &'static self,
        _key: &RunKey,
        _observe: &dyn Fn(&[Set]) -> Option<Vec<Set>>,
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
        _key: &RunKey,
        _ended: Ended,
        _output: &Tree,
        _reads: &[&Reads],
        _terminal: &[u8],
    ) -> Result<(), Errno> {
        Ok(())
    }
}

static mut ENGINE: &'static dyn Engine = &Plain;

/// Runs are decided by `engine` from now on (at setup: for every run).
pub fn use_engine(engine: &'static dyn Engine) {
    // SAFETY: one CPU; the kernel never runs concurrently with itself.
    unsafe { ENGINE = engine };
    purebin_posix::fs::keep_parts_with(|tree, path| self::engine().keep_at(tree, path));
}

pub(crate) fn engine() -> &'static dyn Engine {
    // SAFETY: as in use_engine.
    unsafe { ENGINE }
}
