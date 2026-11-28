//! [`Output`]: a tree one program produces and others consume: a
//! variable ([`Var`]) holding the last published [`Tree`].
//!
//! ```ignore
//! let deps = sys::fs::Output::new(sys::fs::Publish::Exit);
//! npm_files.output("/app/node_modules", deps);              // npm's run writes here
//! server_files.mount("/app/node_modules", deps);           // the server reads the last published tree
//! ```
//!
//! The producer is the program whose [`Files`](super::Files) has the
//! output at a path ([`Files::output`](super::Files::output)): each of its
//! runs writes there into a fresh, empty tree, or one that starts as a
//! copy of another output's last published tree ([`start_from`](Output::start_from):
//! for a command that changes its input, like `git commit`); nobody else
//! sees it. Processes the program starts write the same tree (their
//! `Files` have the output too), but only the program's own exit ends the
//! run. When the run is done
//! (per its [`Publish`] rule), that tree becomes the published one: the
//! output, mounted by a consumer, shows it from then on, read-only, and
//! consumers never see a half-written tree. Before the first publish it
//! is an empty directory, but a program that mounts it at setup
//! ([`Files::mount`](super::Files::mount)) waits for it: the server starts
//! the first time `deps` publishes (at the next idle moment).
//!
//! A consumer that mounts the output is given the tree published when its
//! run started, for the whole run ([`Files::mount`](super::Files::mount)).
//! Its [`Reads`](super::Reads) compare that with the latest published
//! tree: with [`rerun::when_changed`](crate::rerun::when_changed), a
//! consumer is restarted only if the files it read differ in the new
//! tree.
//!
//! Shortcut: a run's tree is written in a `Ram` and copied into a tree
//! when published (and back into a `Ram` for a run that starts from it).

use alloc::boxed::Box;
use core::cell::{Cell, RefCell};

use alloc::rc::Rc;
use alloc::vec::Vec;

use super::{Access, FileSystem, Kind, Ram, Tree, Var};
use crate::fd::{OpenFile, Stat};
use purebin::syscall::{Ctx, Errno};
use purebin::kernel::{Program, Node};

/// When an [`Output`]'s producer has finished a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Publish {
    /// When the producer exits with status 0 (a build step, `npm ci`). A
    /// failed run publishes nothing: consumers keep the last good tree.
    Exit,
}

/// A produced tree: the producer's run writes it, consumers mount the
/// output as a variable holding the last published tree.
pub struct Output {
    publish: Publish,
    /// The tree the producer writes in its current run (its view).
    writing: &'static Writer,
    /// Each run's tree starts as a copy of this output's published tree
    /// (else empty).
    start: Cell<Option<&'static Output>>,
    /// The tree consumers see.
    published: RefCell<Tree>,
    publishes: Cell<u32>,
    /// What produces it when demanded ([`produced_by`](Output::produced_by)).
    producer: Cell<Option<&'static dyn Node>>,
}

impl Output {
    /// A tree a program writes at a path of its namespace
    /// ([`Files::output`](super::Files::output)), published per `publish`.
    /// Lives for the rest of the run.
    pub fn new(publish: Publish) -> &'static Output {
        Box::leak(Box::new(Output {
            publish,
            writing: Box::leak(Box::new(Writer(Ram::new()))),
            start: Cell::new(None),
            published: RefCell::new(Tree::empty()),
            publishes: Cell::new(0),
            producer: Cell::new(None),
        }))
    }

    /// `producer` makes it when it's demanded (a cached action: its
    /// program runs only then, see [`Node`](purebin::kernel::Node)).
    pub fn produced_by(&self, producer: &'static dyn Node) -> &Self {
        self.producer.set(Some(producer));
        self
    }

    /// Each run of the producer starts with a copy of `input`'s last
    /// published tree (empty before its first publish) instead of an
    /// empty one: the output of a command that changes its input. The
    /// copy shares the files' bytes until the producer writes them, and
    /// `input` stays as it was (a failed run changes nothing). `input`
    /// may be this output: each run continues from the last good one
    /// (commands on one repository, one after another).
    pub fn start_from(&'static self, input: &'static Output) -> &'static Output {
        self.start.set(Some(input));
        self
    }

    /// The producer's view ([`Files::output`](super::Files::output) mounts it).
    pub(super) fn writer(&self) -> &'static dyn FileSystem {
        self.writing
    }

    /// The tree the last run wrote (published or not: the action cache
    /// stores it with the run's status).
    pub fn written(&self) -> &'static dyn FileSystem {
        self.writing.get()
    }

    /// The producer starts a run: a fresh tree, written in the same `Ram`
    /// emptied (the last run's files stay with the tree published from
    /// them, which shares their bytes).
    pub(super) fn start_run(&self) {
        let ram = self.writing.get();
        ram.clear();
        if let Some(input) = self.start.get() {
            let tree = input.published.borrow().clone();
            ram.fill_from(&tree);
        }
    }

    /// The producer's run `p` ended: its tree is published if the rule
    /// says so for its status.
    pub(super) fn end_run(&self, p: &Program) {
        if let Some(purebin::Ended::Exited(status)) = p.ended()
            && self.publishes_on(status)
        {
            self.publish(Tree::from_fs(self.writing.get()), p.name());
        }
    }

    /// Publishes `tree` as if the producer had written it (from the cache:
    /// the producer didn't run). Consumers see it like any new tree.
    pub fn publish_tree(&self, tree: &'static dyn FileSystem) {
        self.publish(Tree::from_fs(tree), "cache");
    }

    fn publish(&self, tree: Tree, by: &str) {
        *self.published.borrow_mut() = tree;
        self.publishes.set(self.publishes.get() + 1);
        purebin::klog!("[{by}] output published (tree {})", self.publishes.get());
    }

    /// How many trees were published so far.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if a run that exited with `status` publishes its tree (per
    /// the [`Publish`] rule): for a run restored from the action cache.
    pub fn publishes_on(&self, status: u32) -> bool {
        match self.publish {
            Publish::Exit => status == 0,
        }
    }
}

impl Node for Output {
    /// Once it has published, and while its producer (if one runs on
    /// demand) is current: not while the producer decides or runs again.
    fn current(&self) -> bool {
        self.publishes() > 0 && self.producer.get().is_none_or(|p| p.current())
    }

    /// Its producer, if one runs on demand (a cached action): needing the
    /// output needs it. A goal writing it runs anyway.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some(p) = self.producer.get() {
            each(p);
        }
    }
}

/// The consumers' side: the last published tree (empty before the
/// first publish). A consumer's run is given the one published when it
/// started.
impl Var for Output {
    fn tree(&self) -> Tree {
        self.published.borrow().clone()
    }
}

/// What the producer's runs write ([`Files::output`](super::Files::output)):
/// one `Ram`, emptied when a run starts, seen as the run's own output (not
/// an input: [`Kind::Fixed`]).
struct Writer(&'static Ram);

impl Writer {
    fn get(&self) -> &'static Ram {
        self.0
    }
}

impl FileSystem for Writer {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        FileSystem::stat(self.get(), node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        self.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<purebin::Bytes> {
        self.get().contents(node)
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.get().create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        FileSystem::mkdir(self.get(), path)
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        FileSystem::unlink(self.get(), path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        FileSystem::rmdir(self.get(), path)
    }
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        self.get().rename(ctx, from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        FileSystem::truncate(self.get(), node, len)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.get().take_limit()
    }
    fn read_only(&self) -> bool {
        false
    }
    /// A run's own output, not an input.
    fn kind(&self) -> Kind {
        Kind::Fixed
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.get().readlink(node)
    }
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        FileSystem::symlink(self.get(), path, target)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.get().children(node)
    }
}
