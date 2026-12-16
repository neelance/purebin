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
use core::slice;

use futures_util::FutureExt;

use purebin_graph::{Node, Step};
use purebin_machine::{Bytes, KernelLocked};
use purebin_machine::syscall::Errno;

use super::{Access, Coming, Fetch, FileSystem, Lost, Miss, Tree};
use crate::fd::{OpenFile, Stat};
use crate::idle;

/// What a run used of a tree it was given ([`Var::used`]).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Use {
    /// Its identity, to decide by ([`cache_as_one`]), read or not.
    Identity,
    /// What it holds: an execution read it.
    Contents,
}

/// A variable holding a tree. As a node of the kernel's graph, it's ready
/// when its tree is the value to use.
pub trait Var: Node {
    /// The tree it holds now. It's named ([`Tree::named`]) if a name says
    /// its contents; then the name is there before the contents are.
    fn tree(&self) -> Tree;

    /// The variables its tree is made of, if it wraps others: what
    /// [`lost`](Self::lost), [`as_one`](Self::as_one),
    /// [`used`](Self::used) and [`hold`](Self::hold) reach by default, so
    /// a wrapper writes only what it changes. None by default: a source,
    /// a constant, a host directory or a run's output.
    fn parts(&self, _each: &mut dyn FnMut(&'static dyn Var)) {}

    /// Called when a file of its tree can't be had: its bytes are missing
    /// where they're fetched from, e.g. the action cache lost them. What
    /// made the tree makes it again if it can; a run's output, for one,
    /// executes the run again. True if it will. By default each part is
    /// told (also after one that will), and it's true if one will.
    fn lost(&self) -> bool {
        let mut any = false;
        self.parts(&mut |v| any |= v.lost());
        any
    }

    /// True if what it holds is cached as one ([`cache_as_one`]). A mount
    /// of it then records its identity, whatever was read. By default,
    /// true if it has parts and each is: none is asked after one that
    /// isn't, since a mount asks at every lookup and a map has thousands
    /// of parts.
    fn as_one(&self) -> bool {
        let (mut some, mut all) = (false, true);
        self.parts(&mut |v| {
            some = true;
            all = all && v.as_one();
        });
        some && all
    }

    /// Called when a run uses the tree at `at` (a normalized path, `b""`
    /// for all of it) of `tree`, a tree it held, which a run was given:
    /// its identity once it's there to decide by, its contents at an
    /// execution's first read of it, inside the syscall, so it's quick
    /// (a run's output only notes it for the engine).
    /// What made that part keeps what was used where a later boot can have
    /// it; for a run's output, the engine stores it if it
    /// hasn't. A wrapper says which part of which of its parts' trees
    /// that is; by default each part is told the same, for a wrapper
    /// whose tree is its part's.
    fn used(&self, tree: &Tree, at: &[u8], what: Use) {
        self.parts(&mut |v| v.used(tree, at, what));
    }

    /// Adds to `holds` a [`Hold`] on what makes its tree, so that it keeps
    /// its result while something reads this variable: a run's output
    /// holds the run, and by default a variable made of others holds
    /// theirs. A source, a constant or a host directory keeps its tree
    /// anyway.
    fn hold(&self, holds: &mut Vec<Hold>) {
        self.parts(&mut |v| v.hold(holds));
    }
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
/// again. A run's consumers hold it ([`Var::hold`]), a map holds its
/// layers, and the harness holds the runs it makes.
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
    made_of: MadeOf,
    fs: Box<super::TreeFs>,
}

impl Shown {
    fn of(tree: Tree) -> Shown {
        Shown {
            made_of: MadeOf::now(&tree),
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
        let same = self
            .shown
            .borrow()
            .as_ref()
            .is_some_and(|s| s.made_of == MadeOf::now(&tree));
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
    fn lookup(&self, path: &[u8]) -> Result<usize, Miss> {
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
    fn fetch(&self, node: usize) -> Option<Coming> {
        self.get().fetch(node)
    }
    fn content_hash(&self, node: usize) -> Option<[u8; 32]> {
        self.get().content_hash(node)
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        self.get().readlink(node)
    }
    fn children(&self, node: usize) -> Option<Vec<(Vec<u8>, usize)>> {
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

/// A derived variable's answers, kept for the revision
/// ([`purebin_graph::Kept`]). A map's runs share their inputs, and each
/// asks them in every step: they then work their way down to the
/// variables they derive from once per revision, not once per run (1,600
/// runs: 1.6 ms a step).
#[derive(Default)]
struct Answers {
    ready: purebin_graph::Kept<bool>,
    tree: purebin_graph::Kept<Tree>,
}

/// What something kept was made of: a tree, by its identity
/// ([`Tree::digest`]). Equal to what it is [`now`](Self::now) while
/// nothing has to be made again: the tree has the same identity, and no
/// lost output came back meanwhile ([`made_again`]). That has the identity
/// it had, but what was made of it before holds the contents that were
/// lost. (Contents to come do come in the tree that waits for them, so
/// their coming changes nothing.)
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq)]
pub struct MadeOf {
    identity: [u8; 32],
    made_again: u32,
}

impl MadeOf {
    pub fn now(tree: &Tree) -> MadeOf {
        MadeOf {
            identity: tree.digest(),
            made_again: MADE_AGAIN.get(),
        }
    }
}

static MADE_AGAIN: KernelLocked<Cell<u32>> = KernelLocked::new(Cell::new(0));

/// Called when contents that were lost ([`Var::lost`]) are here again as
/// another tree of the same identity: all that was made of trees is made
/// again ([`MadeOf`]). It's rare, so which trees had them isn't kept.
#[doc(hidden)]
pub fn made_again() {
    MADE_AGAIN.set(MADE_AGAIN.get() + 1);
}

/// A tree made from other trees, kept while what it was made of is the
/// same ([`MadeOf`]), so contents are fetched and layers merged once.
#[derive(Default)]
struct Derived(RefCell<Option<Made>>);

struct Made {
    made_of: Vec<MadeOf>,
    inputs: Vec<Tree>,
    out: Tree,
}

impl Derived {
    /// The tree `make` made of `inputs`, or the last one if the inputs
    /// are the same trees as then.
    fn get(&self, inputs: Vec<Tree>, make: impl FnOnce(&[Tree]) -> Tree) -> Tree {
        if let Some(out) = self.of(&inputs) {
            return out;
        }
        let out = make(&inputs);
        *self.0.borrow_mut() = Some(Made {
            made_of: inputs.iter().map(MadeOf::now).collect(),
            inputs,
            out: out.clone(),
        });
        out
    }

    /// The tree made of `inputs`, if it's the last one made.
    fn of(&self, inputs: &[Tree]) -> Option<Tree> {
        let kept = self.0.borrow();
        let kept = kept.as_ref()?;
        let same = kept.made_of.iter().copied().eq(inputs.iter().map(MadeOf::now));
        same.then(|| kept.out.clone())
    }

    /// The last tree made.
    fn last(&self) -> Option<Tree> {
        self.0.borrow().as_ref().map(|k| k.out.clone())
    }

    /// The trees `out` was made of, if it's the last one made. Only the
    /// last is kept: a tree its variable no longer holds has none.
    fn inputs_of(&self, out: &Tree) -> Option<Vec<Tree>> {
        let kept = self.0.borrow();
        kept.as_ref().filter(|k| k.out.is(out)).map(|k| k.inputs.clone())
    }
}

/// A variable that keeps the last value its input had while ready
/// ([`last_ready`]).
pub struct LastReady {
    input: &'static dyn Var,
    /// The input's tree when last seen ready.
    last: RefCell<Option<Tree>>,
    kept: Answers,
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
        kept: Answers::default(),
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
        self.kept.ready.get(|| {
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
        self.kept.tree.get(|| {
            self.refresh();
            self.last.borrow().clone().unwrap_or_else(Tree::empty)
        })
    }
    /// Its tree is the input's, as it was: a use goes to the input as it
    /// is, with the tree it held.
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        each(self.input);
    }
}

/// The tree at a path of what a variable holds, as a variable of its own
/// ([`at`]), e.g. the `node_modules` of npm's output.
pub struct Subtree {
    var: &'static dyn Var,
    path: &'static str,
    /// The last tree `var` held whose part was known, and that part.
    last: Derived,
    /// What the part of `var`'s last tree that had to be asked for will be.
    asked: RefCell<Option<(MadeOf, Fetch<Tree>)>>,
    kept: Answers,
}

/// The tree at `path` (absolute) of what `var` holds ([`Tree::at`]), as a
/// variable: an empty directory where nothing is. Ready when `var` is and
/// the part's identity is known, which it asks for ([`Tree::part`]). Lives
/// for the rest of the boot.
pub fn at(var: &'static dyn Var, path: &'static str) -> &'static Subtree {
    assert!(path.starts_with('/'), "fs::at: an absolute path: {path}");
    Box::leak(Box::new(Subtree {
        var,
        path,
        last: Derived::default(),
        asked: RefCell::default(),
        kept: Answers::default(),
    }))
}

impl Subtree {
    /// Its part of what `var` holds now, if that's known without asking.
    fn known(&self) -> Option<Tree> {
        let base = self.var.tree();
        if let Some(part) = self.last.of(slice::from_ref(&base)) {
            return Some(part);
        }
        let part = base.known_at(self.path.as_bytes())?;
        Some(self.last.get(alloc::vec![base], |_| part))
    }
}

impl Node for Subtree {
    fn ready(&self) -> bool {
        self.kept
            .ready
            .get(|| self.var.ready() && self.known().is_some())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.var);
    }
    /// Asks for the part's identity. If it can't be had, what made the tree
    /// makes it again; if nothing can, the part is an empty directory.
    fn advance(&self) -> Step {
        if !self.var.ready() {
            return Step::Waits;
        }
        let base = self.var.tree();
        let of = MadeOf::now(&base);
        let mut asked = self.asked.borrow_mut();
        let (_, part) = match asked.take() {
            Some(a) if a.0 == of => asked.insert(a),
            _ => asked.insert((of, base.part(self.path))),
        };
        let Some(part) = part.clone().now_or_never() else {
            return Step::WaitsOutside;
        };
        *asked = None; // one that can't be had is asked for anew
        drop(asked);
        let part = match part {
            Ok(part) => part,
            Err(Lost) if self.var.lost() => return Step::Moved,
            Err(Lost) => {
                purebin_machine::klog!("fs: what is at {} can't be had: empty", self.path);
                Tree::empty()
            }
        };
        self.last.get(alloc::vec![base], |_| part);
        Step::Moved
    }
}

impl Var for Subtree {
    fn tree(&self) -> Tree {
        self.kept.tree.get(|| {
            self.known()
                .or_else(|| self.last.last())
                .unwrap_or_else(Tree::empty)
        })
    }
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        each(self.var);
    }
    /// The part at its path joined with `at` of the tree `tree` was cut
    /// from. Nothing if `tree` is no longer the last it cut.
    fn used(&self, tree: &Tree, at: &[u8], what: Use) {
        let Some(base) = self.last.inputs_of(tree) else {
            return;
        };
        let Ok(path) = super::Path::parse(self.path.as_bytes()) else {
            return;
        };
        let path = match at {
            [] => path.as_bytes().to_vec(),
            _ => super::join(path.as_bytes(), at),
        };
        self.var.used(&base[0], &path, what);
    }
}

pub struct AsOne {
    var: &'static dyn Var,
    /// The last tree whose identity `var` was told is used ([`Var::used`]).
    told: RefCell<Option<Tree>>,
}

/// What `var` holds, cached as one: a run that reads anything of it has
/// read all of it, its identity ([`Tree::identity`]). The identity is
/// known without the contents, so a run decides without them. Checking a
/// result again is one comparison instead of one per path (thousands for
/// a Node tool's `node_modules`), and the record is that much smaller.
/// But a change anywhere in it misses, read or not, and cancels an
/// execution reading it. For a tree that changes rarely and as a whole.
/// Lives for the rest of the boot.
pub fn cache_as_one(var: &'static dyn Var) -> &'static AsOne {
    Box::leak(Box::new(AsOne {
        var,
        told: RefCell::new(None),
    }))
}

impl Node for AsOne {
    fn ready(&self) -> bool {
        self.var.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.var);
    }
}

impl Var for AsOne {
    /// Whoever looks at it compares its identity: what made it is told, once
    /// per tree. Here, as a run whose input is another tree of the same
    /// identity keeps its result without asking for one.
    fn tree(&self) -> Tree {
        let tree = self.var.tree();
        let told = self.told.borrow().as_ref().is_some_and(|t| t.is(&tree));
        if !told && self.ready() {
            *self.told.borrow_mut() = Some(tree.clone());
            self.var.used(&tree, b"", Use::Identity);
        }
        tree
    }
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        each(self.var);
    }
    fn as_one(&self) -> bool {
        true
    }
}

pub struct Overlaid {
    layers: Box<[&'static dyn Var]>,
    /// The last trees overlaid and the result.
    last: Derived,
    kept: Answers,
}

/// What `layers` hold, each over the ones before it ([`Tree::overlay`]),
/// as a variable: an empty directory if there are none. Ready when all
/// are. E.g. a run's input with its output over it, as the input of the
/// next run in a chain of commands on one tree. Lives for the rest of the
/// boot.
pub fn overlay(layers: &[&'static dyn Var]) -> &'static Overlaid {
    Box::leak(Box::new(Overlaid {
        layers: layers.into(),
        last: Derived::default(),
        kept: Answers::default(),
    }))
}

impl Node for Overlaid {
    fn ready(&self) -> bool {
        self.kept
            .ready
            .get(|| self.layers.iter().all(|l| l.ready()))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for &l in &self.layers {
            each(l);
        }
    }
}

impl Var for Overlaid {
    fn tree(&self) -> Tree {
        self.kept.tree.get(|| {
            let trees = self.layers.iter().map(|l| l.tree()).collect();
            self.last.get(trees, Tree::overlay)
        })
    }
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        for &l in &self.layers {
            each(l);
        }
    }
    /// Goes to the layers it concerns ([`used_in_layers`]). Nothing
    /// if `tree` is no longer the last it overlaid.
    fn used(&self, tree: &Tree, at: &[u8], what: Use) {
        if let Some(trees) = self.last.inputs_of(tree) {
            used_in_layers(&self.layers, &trees, tree, at, what);
        }
    }
}

/// [`Var::used`] of `tree`, the overlay of `layers` whose trees were
/// `trees` (bottom first). For contents, each layer whose tree holds what
/// the overlay holds at `at` is told, or each if a layer's contents were
/// still to come. For an identity, each is, of all of it: what is at a path
/// of an overlay is identified by the overlay, and that by its layers. If
/// `tree` is just one of them, as the others are empty, that one is told of
/// the path too.
#[doc(hidden)]
pub fn used_in_layers(
    layers: &[&'static dyn Var],
    trees: &[Tree],
    tree: &Tree,
    at: &[u8],
    what: Use,
) {
    if trees.len() != layers.len() {
        return;
    }
    if what == Use::Identity {
        for (l, t) in layers.iter().zip(trees) {
            l.used(t, b"", what);
            if !at.is_empty() && t.is(tree) {
                l.used(t, at, what);
            }
        }
        return;
    }
    let supplying = super::tree::supplying_layers(trees, at);
    for i in supplying.unwrap_or_else(|| (0..layers.len()).collect()) {
        layers[i].used(&trees[i], at, what);
    }
}
