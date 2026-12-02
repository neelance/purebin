//! [`Snapshot`]: a file system that changes from outside (a host
//! directory) as a variable holding trees, each a snapshot of it.
//!
//! ```ignore
//! let app = purebin_posix::fs::Snapshot::of(host_fs);   // purebin_host::Host::new does this
//! files.mount("/app", app);                   // or a tool's run's input
//! ```
//!
//! A snapshot is a [`Tree`] taken on demand: what is at a path, a
//! directory's names and a file's contents are read from the file system
//! on the first look and kept, so the same look always gives the same
//! answer, whatever the file system does meanwhile. What was taken is
//! recorded ([`Reads`]), and the variable checks it against the file
//! system now and then: at most every [`CHECK_MS`] while the kernel
//! polls, and whenever a program exits (before its result counts). Once
//! something taken differs, the variable holds a new, empty snapshot,
//! and every run that read it is checked against that one, as for any
//! variable's new tree: only those that read what changed run again.
//!
//! Shortcuts: a snapshot may mix two states of the file system (a path
//! taken, then the file system changed, then another path taken): the
//! next check finds the first path changed and replaces it, so a result
//! from the mix doesn't stand. A path changed and changed back between
//! two checks goes unnoticed. File contents are copied into RAM when
//! taken.

use alloc::boxed::Box;
use core::cell::{Cell, RefCell};

use super::tree::Origin;
use super::{FileSystem, Reads, Tree, Var};
use purebin_graph::Node;

/// How often (ms) a snapshot is checked while the kernel polls, at most.
pub const CHECK_MS: u64 = 100;

/// A variable holding snapshots of a file system that changes from
/// outside (see `fs/snapshot.rs`'s module docs).
pub struct Snapshot {
    fs: &'static dyn FileSystem,
    /// What the snapshot took from `fs`, to check against it.
    reads: &'static Reads,
    tree: RefCell<Tree>,
    /// Snapshots taken (the current one's number).
    taken: Cell<u64>,
    /// When it was last checked (ms since boot).
    checked: Cell<u64>,
}

impl Snapshot {
    /// The variable holding snapshots of `fs` (read-only, changing from
    /// outside). Lives for the rest of the run.
    pub fn of(fs: &'static dyn FileSystem) -> &'static Snapshot {
        let reads = Reads::new(fs, fs, None, b"");
        let s: &'static Snapshot = Box::leak(Box::new(Snapshot { fs, reads, tree: RefCell::new(Tree::empty()), taken: Cell::new(0), checked: Cell::new(0) }));
        s.take();
        purebin_machine::subsystem::register_subsystem(s);
        s
    }

    /// A new snapshot: nothing taken yet.
    fn take(&self) {
        self.reads.clear();
        self.taken.set(self.taken.get() + 1);
        *self.tree.borrow_mut() = Tree::snapshot(Origin { fs: self.fs, reads: self.reads, id: self.taken.get() });
    }

    /// Checks what the snapshot took against the file system: if
    /// something differs, a new snapshot replaces it. True then.
    pub fn check(&self) -> bool {
        self.checked.set(crate::run::now_ms());
        let Some(path) = self.reads.changed() else { return false };
        purebin_machine::klog!("snapshot: {} changed: a new snapshot", core::str::from_utf8(&path).unwrap_or("?"));
        self.take();
        true
    }

    /// How many snapshots it took (1: nothing it took changed).
    pub fn snapshots(&self) -> u64 {
        self.taken.get()
    }
}

/// Always holds a snapshot.
impl Node for Snapshot {
    fn ready(&self) -> bool {
        true
    }
}

impl Var for Snapshot {
    fn tree(&self) -> Tree {
        self.tree.borrow().clone()
    }
}

/// Checks while the kernel polls (at most every `CHECK_MS`) and when a
/// program exits; keeps the kernel up: a change can come from outside.
impl purebin_machine::subsystem::Subsystem for Snapshot {
    /// True if it took a new snapshot (the graph has a step to take).
    fn poll(&self) -> bool {
        crate::run::now_ms() >= self.checked.get() + CHECK_MS && self.check()
    }

    fn process_exited(&self, _program: &'static purebin_machine::Process) {
        self.check();
    }

    fn keeps_alive(&self) -> bool {
        true
    }
}
