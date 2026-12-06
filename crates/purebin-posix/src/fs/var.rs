//! [`Var`]: something that changes over time as a variable holding a
//! [`Tree`]: a [`Source`](super::Source), a run's output, a
//! map's result, a checkout. It replaces its tree, never edits it.
//!
//! A program mounting one ([`Files::mount`](super::Files::mount)) is
//! given, for each run, the tree the variable holds when the run starts:
//! a publish during the run replaces the variable's tree, while the run
//! keeps reading the one it was given. A value can't change under a
//! running program, whatever the variable is: the graph decides when a
//! run starts, not what it sees afterwards (the scheduler goes on while
//! the program blocks, and a producer may publish then: `programs/trees`
//! checks this). Mounting one live (a
//! viewer: [`Files::mount_live`](super::Files::mount_live)) shows its
//! current tree at each look instead.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_graph::Node;
use purebin_machine::Bytes;
use purebin_machine::syscall::Errno;

use super::{Access, FileSystem, Tree};
use crate::fd::{OpenFile, Stat};
use crate::idle;

/// A variable holding a tree: it replaces its tree, never edits it, and a
/// program mounting it is given one tree per run. As a node of the
/// kernel's graph, it's ready when its tree is the value to use.
pub trait Var: Node {
    /// The tree it holds now (named, [`Tree::named`], if a name says its
    /// contents: then the name is there before the contents are).
    fn tree(&self) -> Tree;

    /// A file of the tree it holds can't be had (its bytes are missing
    /// from where they're fetched: the action cache lost them): what made
    /// it makes it again, if it can (a run's output: the run executes
    /// again). True if it will; false by default.
    fn lost(&self) -> bool {
        false
    }

    /// True if what it holds is cached as one ([`cache_as_one`]): a
    /// mount of it records its identity, whatever was read.
    fn as_one(&self) -> bool {
        false
    }

    /// An execution is given the tree it holds now: what made it keeps
    /// its contents where a later execution can have them (a run's
    /// output: the engine stores it, if it hasn't). Nothing by default.
    fn used(&self) {}
}

/// A tree shown as a file system, made once per tree held. Replaced by
/// the next, it's retired: freed when the kernel is next idle
/// ([`drop_when_idle`](crate::idle::drop_when_idle)).
struct Shown {
    tree: Tree,
    fs: Box<super::TreeFs>,
}

impl Shown {
    fn of(tree: Tree) -> Shown {
        Shown {
            fs: Box::new(tree.view()),
            tree,
        }
    }

    /// Its file system, for as long as it's shown or retired (callers use
    /// it within a syscall or a node's step, never across an idle point).
    fn fs(&self) -> &'static dyn FileSystem {
        // SAFETY: the box isn't freed before the kernel is idle (`retire`),
        // and no caller keeps the reference past that.
        unsafe { &*(&*self.fs as *const super::TreeFs) }
    }
}

/// `old` is no longer shown: freed once nothing can be using it.
fn retire(old: Option<Shown>) {
    if let Some(old) = old {
        idle::drop_when_idle(Box::new(old));
    }
}

/// A mounted [`Var`] as a file system: what one run of a program sees,
/// the tree it held when the run started ([`bound`](Shows::bound),
/// [`bind`](Shows::bind)), or its current tree at each look
/// ([`latest`](Shows::latest): what read tracking compares a run's reads
/// with, and what a live mount shows).
pub(super) struct Shows {
    var: &'static dyn Var,
    /// Looks again at every access, not only when bound.
    live: bool,
    shown: RefCell<Option<Shown>>,
}

impl Shows {
    /// Its variable lost a file's bytes ([`Var::lost`]).
    pub(super) fn lost(&self) -> bool {
        self.var.lost()
    }

    pub(super) fn bound(var: &'static dyn Var) -> &'static Shows {
        Box::leak(Box::new(Shows {
            var,
            live: false,
            shown: RefCell::new(None),
        }))
    }

    pub(super) fn latest(var: &'static dyn Var) -> &'static Shows {
        Box::leak(Box::new(Shows {
            var,
            live: true,
            shown: RefCell::new(None),
        }))
    }

    /// True if it looks again at every access (not only when bound).
    pub(super) fn is_live(&self) -> bool {
        self.live
    }

    /// A run starts (or, live, a look): it sees the variable's tree as it
    /// is now.
    pub(super) fn bind(&self) {
        let tree = self.var.tree();
        let _ = tree.here(); // contents to come: asked for (a run waited for them)
        let same = self
            .shown
            .borrow()
            .as_ref()
            .is_some_and(|s| s.tree.is(&tree));
        if !same {
            retire(self.shown.borrow_mut().replace(Shown::of(tree)));
        }
    }

    /// The tree a run was given, if one was bound (not for a live one:
    /// it looks again at every access).
    pub(super) fn bound_tree(&self) -> Option<Tree> {
        if self.live {
            return None;
        }
        self.shown.borrow().as_ref().map(|s| s.tree.clone())
    }

    /// The tree it shows (as [`get`](Self::get)).
    pub(super) fn tree(&self) -> Tree {
        if self.live || self.shown.borrow().is_none() {
            self.bind();
        }
        self.shown.borrow().as_ref().expect("shown").tree.clone()
    }

    /// The tree shown (bound now if no run started yet: harness code
    /// looking before the first run).
    fn get(&self) -> &'static dyn FileSystem {
        if self.live || self.shown.borrow().is_none() {
            self.bind();
        }
        self.shown.borrow().as_ref().expect("shown").fs()
    }
}

/// The tree shown: reads go there, writes fail with `EROFS`.
impl FileSystem for Shows {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.get().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        self.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<Bytes> {
        self.get().contents(node)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn fetch(&self, node: usize) -> Result<(), Option<u64>> {
        self.get().fetch(node)
    }
    fn content_hash(&self, node: usize) -> Option<[u8; 32]> {
        self.get().content_hash(node)
    }
    fn stored_at(&self, node: usize) -> Option<Vec<u8>> {
        self.get().stored_at(node)
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        self.get().readlink(node)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.get().children(node)
    }
}

/// A variable that always holds the same tree (the harness's: a root, a
/// tool's root, any tree mounted): mounted, a tree is one.
pub(super) struct Constant(pub(super) Tree);

/// Always there.
impl Node for Constant {
    fn ready(&self) -> bool {
        true
    }
}

impl Var for Constant {
    fn tree(&self) -> Tree {
        self.0.clone()
    }
}

impl Tree {
    /// This tree as a variable that always holds it: how it's mounted
    /// ([`Files::mount`](super::Files::mount)) or given to a run. Lives
    /// for the rest of the run.
    pub fn var(self) -> &'static dyn Var {
        Box::leak(Box::new(Constant(self)))
    }
}

/// A variable that keeps the last value its input had while ready
/// ([`last_ready`]): ready once the input has been, and from then on.
pub struct LastReady {
    input: &'static dyn Var,
    /// The input's tree when it was last seen ready.
    last: RefCell<Option<Tree>>,
}

/// `input`'s value while it's ready, else the last value it had while
/// ready: a consumer that would rather go on with the last good tree than
/// wait (a server on the last `node_modules` that installed, while npm
/// fails or runs again). Ready once `input` has been ready. Its input
/// stays an input: what produces it is still advanced. Lives for the rest
/// of the run.
pub fn last_ready(input: &'static dyn Var) -> &'static LastReady {
    Box::leak(Box::new(LastReady {
        input,
        last: RefCell::new(None),
    }))
}

impl LastReady {
    /// Takes the input's tree if it's ready.
    fn refresh(&self) {
        if self.input.ready() {
            *self.last.borrow_mut() = Some(self.input.tree());
        }
    }
}

impl Node for LastReady {
    fn ready(&self) -> bool {
        self.refresh();
        self.last.borrow().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
    }
}

impl Var for LastReady {
    fn tree(&self) -> Tree {
        self.refresh();
        self.last.borrow().clone().unwrap_or_else(Tree::empty)
    }
    fn lost(&self) -> bool {
        self.input.lost()
    }
    fn used(&self) {
        self.input.used()
    }
}

/// The tree at `path` of what `var` holds, as a variable of its own
/// ([`at`]): e.g. a run's output's `node_modules` (npm's).
pub struct Subtree {
    var: &'static dyn Var,
    path: &'static str,
    /// The last tree `var` held and the tree at `path` of it: the same
    /// value while `var` holds the same tree (what was learned of it, its
    /// version, its identity, is kept).
    last: RefCell<Option<(Tree, Tree)>>,
}

/// Who keeps a used part's identity where a later boot can have it
/// without the contents: the run engine (`purebin_run::use_engine`).
struct KeepAt(Cell<Option<fn(&Tree, &[u8])>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for KeepAt {}

static KEEP_AT: KeepAt = KeepAt(Cell::new(None));

/// From now on, a used part of a variable ([`at`]) is kept by `keep`
/// (its tree, the path normalized): set by the run engine.
#[doc(hidden)]
pub fn keep_parts_with(keep: fn(&Tree, &[u8])) {
    KEEP_AT.0.set(Some(keep));
}

/// The tree at `path` (absolute) of what `var` holds ([`Tree::at`]:
/// whatever is there, nothing if nothing is), as a variable: ready when
/// `var` is. Lives for the rest of the run.
pub fn at(var: &'static dyn Var, path: &'static str) -> &'static Subtree {
    assert!(path.starts_with('/'), "fs::at: an absolute path: {path}");
    Box::leak(Box::new(Subtree {
        var,
        path,
        last: RefCell::new(None),
    }))
}

impl Node for Subtree {
    fn ready(&self) -> bool {
        self.var.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.var);
    }
}

impl Var for Subtree {
    fn tree(&self) -> Tree {
        let base = self.var.tree();
        if let Some((b, out)) = &*self.last.borrow() {
            if b.is(&base) {
                return out.clone();
            }
        }
        let out = base.at(self.path);
        *self.last.borrow_mut() = Some((base, out.clone()));
        out
    }
    fn lost(&self) -> bool {
        self.var.lost()
    }
    fn used(&self) {
        self.var.used();
        // The tree here's identity, known from the tree's without its
        // contents ([`Tree::identified`]).
        if let Ok(path) = super::Path::parse(self.path.as_bytes()) {
            if let Some(keep) = KEEP_AT.0.get() {
                keep(&self.var.tree(), path.as_bytes());
            }
        }
    }
    fn as_one(&self) -> bool {
        self.var.as_one()
    }
}

/// A variable whose trees are cached as one ([`cache_as_one`]).
pub struct AsOne(&'static dyn Var);

/// What `var` holds, cached as one: a run that reads anything of it has
/// read all of it, its identity ([`Tree::identity`]: known without its
/// contents, so a run decides without them). Checking a result again is
/// one comparison instead of one per path (a Node tool's
/// `node_modules`: thousands), and the record is that much smaller; but
/// a change anywhere in it misses (and cancels an execution reading
/// it), read or not. For a tree that changes rarely and as a whole.
/// Lives for the rest of the run.
pub fn cache_as_one(var: &'static dyn Var) -> &'static AsOne {
    Box::leak(Box::new(AsOne(var)))
}

impl Node for AsOne {
    fn ready(&self) -> bool {
        self.0.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl Var for AsOne {
    fn tree(&self) -> Tree {
        self.0.tree()
    }
    fn lost(&self) -> bool {
        self.0.lost()
    }
    fn used(&self) {
        self.0.used()
    }
    fn as_one(&self) -> bool {
        true
    }
}

/// What one variable holds with what another holds over it ([`overlay`]).
pub struct Overlaid {
    lower: &'static dyn Var,
    upper: &'static dyn Var,
    /// The last trees overlaid and the result: the same value while they
    /// are the same.
    last: RefCell<Option<(Tree, Tree, Tree)>>,
}

/// What `upper` holds over what `lower` holds ([`Tree::overlay`]), as a
/// variable: ready when both are. E.g. a run's input with its output
/// over it, the input of the next run in a chain of commands on one
/// tree. Lives for the rest of the run.
pub fn overlay(lower: &'static dyn Var, upper: &'static dyn Var) -> &'static Overlaid {
    Box::leak(Box::new(Overlaid {
        lower,
        upper,
        last: RefCell::new(None),
    }))
}

impl Node for Overlaid {
    fn ready(&self) -> bool {
        self.lower.ready() && self.upper.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.lower);
        each(self.upper);
    }
}

impl Var for Overlaid {
    fn tree(&self) -> Tree {
        let (lower, upper) = (self.lower.tree(), self.upper.tree());
        if let Some((l, u, out)) = &*self.last.borrow() {
            if l.same_node(&lower, "") && u.same_node(&upper, "") {
                return out.clone();
            }
        }
        let out = lower.overlay(&upper);
        *self.last.borrow_mut() = Some((lower, upper, out.clone()));
        out
    }
    fn lost(&self) -> bool {
        let lower = self.lower.lost();
        self.upper.lost() | lower
    }
    fn used(&self) {
        self.lower.used();
        self.upper.used();
    }
}
