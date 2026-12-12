//! [`Var`]: something that changes over time, as a variable holding a
//! [`Tree`]. A [`Source`](super::Source), a run's output, a map's result
//! and a checkout are variables. A variable replaces its tree, never edits
//! it.
//!
//! A program mounting one ([`Files::mount`](super::Files::mount)) is
//! given, for each run, the tree the variable holds when the run starts.
//! A publish during the run replaces the variable's tree, while the run
//! keeps reading the one it was given. So a value can't change under a
//! running program, whatever the variable is: the graph decides when a
//! run starts, not what it sees afterwards. This matters because the
//! scheduler goes on while the program blocks, and a producer may publish
//! then (`programs/trees` checks this). A live mount, for a viewer
//! ([`Files::mount_live`](super::Files::mount_live)), shows the current
//! tree at each look instead.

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

/// A variable holding a tree. As a node of the kernel's graph, it's ready
/// when its tree is the value to use.
pub trait Var: Node {
    /// The tree it holds now. It's named ([`Tree::named`]) if a name says
    /// its contents; then the name is there before the contents are.
    fn tree(&self) -> Tree;

    /// Called when a file of its tree can't be had: its bytes are missing
    /// where they're fetched from, e.g. the action cache lost them. What
    /// made the tree makes it again if it can; a run's output, for one,
    /// executes the run again. True if it will; false by default.
    fn lost(&self) -> bool {
        false
    }

    /// True if what it holds is cached as one ([`cache_as_one`]). A mount
    /// of it then records its identity, whatever was read.
    fn as_one(&self) -> bool {
        false
    }

    /// Called when an execution is given the tree it holds now. What made
    /// the tree keeps its contents where a later execution can have them;
    /// for a run's output, the engine stores it if it hasn't. Does nothing
    /// by default.
    fn used(&self) {}

    /// Adds to `holds` a [`Hold`] on what makes its tree, so that it keeps
    /// its result while something reads this variable: a run's output
    /// holds the run, and a variable made of others holds theirs. Nothing
    /// by default: a source, a constant or a host directory keeps its tree
    /// anyway.
    fn hold(&self, _holds: &mut Vec<Hold>) {}
}

/// Something that keeps its result while it's held ([`Hold`]): a run.
pub trait Held {
    /// One more hold.
    fn take(&self);
    /// One hold less; with none left, it lets go of its result.
    fn release(&self);
}

/// A hold on what makes a tree, counted as an `Rc` is: cloned, it's one
/// more; dropped, one less. A run whose last hold goes lets go of its
/// result and releases its inputs' holds; asked for again, it decides
/// again. A run's consumers hold it ([`Var::hold`]), a map holds the runs
/// it merges, and the harness holds the runs it makes.
pub struct Hold(&'static dyn Held);

impl Hold {
    pub fn new(held: &'static dyn Held) -> Hold {
        held.take();
        Hold(held)
    }
}

impl Clone for Hold {
    fn clone(&self) -> Hold {
        Hold::new(self.0)
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// A tree shown as a file system, made once per tree held. Replaced by
/// the next, it's retired and freed when the kernel is next idle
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

    /// Valid while it's shown or retired. Callers use it within a syscall
    /// or a node's step, never across an idle point.
    fn fs(&self) -> &'static dyn FileSystem {
        // SAFETY: the box isn't freed before the kernel is idle (`retire`),
        // and no caller keeps the reference past that.
        unsafe { &*(&*self.fs as *const super::TreeFs) }
    }
}

/// Frees `old` once nothing can be using it.
fn retire(old: Option<Shown>) {
    if let Some(old) = old {
        idle::drop_when_idle(Box::new(old));
    }
}

/// A mounted [`Var`] as a file system. A bound one ([`bound`](Shows::bound))
/// shows one run the tree the variable held when the run started
/// ([`bind`](Shows::bind)). A live one ([`latest`](Shows::latest)) shows
/// its current tree at each look: read tracking compares a run's reads
/// with it, and a live mount shows it.
pub(super) struct Shows {
    var: &'static dyn Var,
    live: bool,
    shown: RefCell<Option<Shown>>,
}

impl Shows {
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

    /// True if it looks again at every access, not only when bound.
    pub(super) fn is_live(&self) -> bool {
        self.live
    }

    /// Shows the variable's tree as it is now: when a run starts, or at
    /// each look when live.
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

    /// The tree a run was given, if one was bound. None when live.
    pub(super) fn bound_tree(&self) -> Option<Tree> {
        if self.live {
            return None;
        }
        self.shown.borrow().as_ref().map(|s| s.tree.clone())
    }

    /// The tree it shows, bound now if nothing is yet (as [`get`](Self::get)).
    pub(super) fn tree(&self) -> Tree {
        if self.live || self.shown.borrow().is_none() {
            self.bind();
        }
        self.shown.borrow().as_ref().expect("shown").tree.clone()
    }

    /// The tree shown. It's bound now if no run started yet, for harness
    /// code looking before the first run.
    fn get(&self) -> &'static dyn FileSystem {
        if self.live || self.shown.borrow().is_none() {
            self.bind();
        }
        self.shown.borrow().as_ref().expect("shown").fs()
    }
}

/// Reads go to the tree shown; writes fail with `EROFS`.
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

/// A variable that always holds the same tree: a tree the harness mounts,
/// such as a root or a tool's root.
pub(super) struct Constant(pub(super) Tree);

/// Always ready.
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
    /// for the rest of the boot.
    pub fn var(self) -> &'static dyn Var {
        Box::leak(Box::new(Constant(self)))
    }
}

/// A derived variable's answers, kept for the graph pass under way
/// ([`purebin_graph::pass`]) as a run keeps its readiness: within a pass
/// only an advance changes a tree, and an advance begins a new pass. A
/// map's runs share their inputs, and each asks them in every pass: they
/// then work their way down to the variables they derive from once per
/// pass, not once per run (1,600 runs: 1.6 ms a pass).
#[derive(Default)]
struct InPass {
    ready: Cell<Option<(u64, bool)>>,
    tree: RefCell<Option<(u64, Tree)>>,
}

impl InPass {
    fn ready(&self, f: impl FnOnce() -> bool) -> bool {
        let pass = purebin_graph::pass();
        if let (Some(p), Some((q, ready))) = (pass, self.ready.get())
            && p == q
        {
            return ready;
        }
        let ready = f();
        if let Some(p) = pass {
            self.ready.set(Some((p, ready)));
        }
        ready
    }

    fn tree(&self, f: impl FnOnce() -> Tree) -> Tree {
        let pass = purebin_graph::pass();
        if let (Some(p), Some((q, tree))) = (pass, &*self.tree.borrow())
            && p == *q
        {
            return tree.clone();
        }
        let tree = f();
        if let Some(p) = pass {
            *self.tree.borrow_mut() = Some((p, tree.clone()));
        }
        tree
    }
}

/// A variable that keeps the last value its input had while ready
/// ([`last_ready`]).
pub struct LastReady {
    input: &'static dyn Var,
    /// The input's tree when last seen ready.
    last: RefCell<Option<Tree>>,
    in_pass: InPass,
}

/// `input`'s value while it's ready, else the last value it had while
/// ready. For a consumer that would rather go on with the last good tree
/// than wait, e.g. a server on the last `node_modules` that installed
/// while npm fails or runs again. Ready once `input` has been ready, and
/// from then on. `input` stays an input, so what produces it is still
/// advanced. It fails only while `input` fails before it was ever ready
/// (`Node::failed`'s default). Lives for the rest of the boot.
pub fn last_ready(input: &'static dyn Var) -> &'static LastReady {
    Box::leak(Box::new(LastReady {
        input,
        last: RefCell::new(None),
        in_pass: InPass::default(),
    }))
}

impl LastReady {
    fn refresh(&self) {
        if self.input.ready() {
            *self.last.borrow_mut() = Some(self.input.tree());
        }
    }
}

impl Node for LastReady {
    fn ready(&self) -> bool {
        self.in_pass.ready(|| {
            self.refresh();
            self.last.borrow().is_some()
        })
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
    }
}

impl Var for LastReady {
    fn tree(&self) -> Tree {
        self.in_pass.tree(|| {
            self.refresh();
            self.last.borrow().clone().unwrap_or_else(Tree::empty)
        })
    }
    fn lost(&self) -> bool {
        self.input.lost()
    }
    fn used(&self) {
        self.input.used()
    }
    fn hold(&self, holds: &mut Vec<Hold>) {
        self.input.hold(holds);
    }
}

/// The tree at a path of what a variable holds, as a variable of its own
/// ([`at`]), e.g. the `node_modules` of npm's output.
pub struct Subtree {
    var: &'static dyn Var,
    path: &'static str,
    /// The last tree `var` held and the tree at `path` of it. Kept so
    /// that the same value is returned while `var` holds the same tree,
    /// and what was learned of it (its version, its identity) stays.
    last: RefCell<Option<(Tree, Tree)>>,
    in_pass: InPass,
}

/// What keeps a used part's identity where a later boot can have it
/// without the contents: set by the run engine (`purebin_run::use_engine`).
struct KeepAt(Cell<Option<fn(&Tree, &[u8])>>);

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for KeepAt {}

static KEEP_AT: KeepAt = KeepAt(Cell::new(None));

/// From now on, a used part of a variable ([`at`]) is kept by `keep`,
/// given the variable's tree and the normalized path. Called by the run
/// engine.
#[doc(hidden)]
pub fn keep_parts_with(keep: fn(&Tree, &[u8])) {
    KEEP_AT.0.set(Some(keep));
}

/// The tree at `path` (absolute) of what `var` holds ([`Tree::at`]), as a
/// variable. It's nothing if nothing is there. Ready when `var` is. Lives
/// for the rest of the boot.
pub fn at(var: &'static dyn Var, path: &'static str) -> &'static Subtree {
    assert!(path.starts_with('/'), "fs::at: an absolute path: {path}");
    Box::leak(Box::new(Subtree {
        var,
        path,
        last: RefCell::new(None),
        in_pass: InPass::default(),
    }))
}

impl Node for Subtree {
    fn ready(&self) -> bool {
        self.in_pass.ready(|| self.var.ready())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.var);
    }
}

impl Var for Subtree {
    fn tree(&self) -> Tree {
        self.in_pass.tree(|| {
            let base = self.var.tree();
            if let Some((b, out)) = &*self.last.borrow()
                && b.is(&base)
            {
                return out.clone();
            }
            let out = base.at(self.path);
            *self.last.borrow_mut() = Some((base, out.clone()));
            out
        })
    }
    fn lost(&self) -> bool {
        self.var.lost()
    }
    fn used(&self) {
        self.var.used();
        // This part's identity is known from the whole tree's without its
        // contents (`Tree::identified`).
        if let Ok(path) = super::Path::parse(self.path.as_bytes())
            && let Some(keep) = KEEP_AT.0.get()
        {
            keep(&self.var.tree(), path.as_bytes());
        }
    }
    fn as_one(&self) -> bool {
        self.var.as_one()
    }
    fn hold(&self, holds: &mut Vec<Hold>) {
        self.var.hold(holds);
    }
}

pub struct AsOne(&'static dyn Var);

/// What `var` holds, cached as one: a run that reads anything of it has
/// read all of it, its identity ([`Tree::identity`]). The identity is
/// known without the contents, so a run decides without them. Checking a
/// result again is one comparison instead of one per path (thousands for
/// a Node tool's `node_modules`), and the record is that much smaller.
/// But a change anywhere in it misses, read or not, and cancels an
/// execution reading it. For a tree that changes rarely and as a whole.
/// Lives for the rest of the boot.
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
    fn hold(&self, holds: &mut Vec<Hold>) {
        self.0.hold(holds);
    }
}

pub struct Overlaid {
    layers: Box<[&'static dyn Var]>,
    /// The last trees overlaid and the result, returned again while they
    /// are the same.
    last: RefCell<Option<(Vec<Tree>, Tree)>>,
    in_pass: InPass,
}

/// What `layers` hold, each over the ones before it ([`Tree::overlay`]),
/// as a variable: an empty directory if there are none. Ready when all
/// are. E.g. a run's input with its output over it, as the input of the
/// next run in a chain of commands on one tree. Lives for the rest of the
/// boot.
pub fn overlay(layers: &[&'static dyn Var]) -> &'static Overlaid {
    Box::leak(Box::new(Overlaid {
        layers: layers.into(),
        last: RefCell::new(None),
        in_pass: InPass::default(),
    }))
}

impl Node for Overlaid {
    fn ready(&self) -> bool {
        self.in_pass.ready(|| self.layers.iter().all(|l| l.ready()))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for &l in &self.layers {
            each(l);
        }
    }
}

impl Var for Overlaid {
    fn tree(&self) -> Tree {
        self.in_pass.tree(|| {
            let trees: Vec<Tree> = self.layers.iter().map(|l| l.tree()).collect();
            if let Some((last, out)) = &*self.last.borrow()
                && last.iter().zip(&trees).all(|(a, b)| a.same_node(b, ""))
            {
                return out.clone();
            }
            let mut layers = trees.iter();
            let out = match layers.next() {
                None => Tree::empty(),
                Some(first) => layers.fold(first.clone(), |lower, upper| lower.overlay(upper)),
            };
            *self.last.borrow_mut() = Some((trees, out.clone()));
            out
        })
    }
    fn lost(&self) -> bool {
        // Each asked, also after one that is.
        self.layers.iter().fold(false, |lost, l| l.lost() | lost)
    }
    fn used(&self) {
        for l in &self.layers {
            l.used();
        }
    }
    fn hold(&self, holds: &mut Vec<Hold>) {
        for l in &self.layers {
            l.hold(holds);
        }
    }
}
