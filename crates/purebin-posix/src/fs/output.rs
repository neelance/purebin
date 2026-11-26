//! [`Output`]: a tree one program produces and others consume, as
//! immutable snapshots.
//!
//! ```ignore
//! let deps = sys::fs::Output::new(sys::fs::Publish::Exit);
//! npm_files.output("/app/node_modules", deps);              // npm's run writes here
//! server_files.mount("/app/node_modules", deps.reader());  // the server reads the last published tree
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
//! [`reader`](Output::reader) shows it from then on, read-only, and
//! consumers never see a half-written tree. Before the first publish the
//! reader is an empty directory; a consumer that needs the tree can wait
//! for it: `server.start_after(deps)` starts the server the first time
//! `deps` publishes (at the next idle moment).
//!
//! A consumer that mounts the reader sees the tree published when its run
//! started, for the whole run (a per-run view: [`Files::mount`](super::Files::mount)).
//! Its [`Reads`](super::Reads) compare that with the latest published
//! tree: with [`rerun::when_changed`](crate::rerun::when_changed), a
//! consumer is restarted only if the files it read differ in the new
//! snapshot.
//!
//! Shortcut: snapshots are never freed (a retired one may still be open in
//! a consumer); fine for trees of a few MB.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use super::{Access, FileSystem, Ram};
use purebin::kernel::{Program, StartSignal, Subsystem};
use crate::fd::{OpenFile, Stat};
use purebin::syscall::{Ctx, Errno};

/// When an [`Output`]'s producer has finished a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Publish {
    /// When the producer exits with status 0 (a build step, `npm ci`). A
    /// failed run publishes nothing: consumers keep the last good tree.
    Exit,
}

/// A produced tree (see the [module docs](self)).
pub struct Output {
    publish: Publish,
    /// The tree the producer writes in its current run.
    writing: Cell<&'static Ram>,
    /// Each run's tree starts as a copy of this output's published tree
    /// (else empty).
    start: Cell<Option<&'static Output>>,
    /// The tree consumers see.
    published: Cell<&'static Ram>,
    /// The current run hasn't been published yet.
    unpublished: Cell<bool>,
    publishes: Cell<u32>,
    /// When the last tree was published (ms since boot).
    published_at: Cell<Option<u64>>,
    /// Programs to start once a tree is published ([`Program::start_after`]).
    waiting: RefCell<Vec<&'static Program>>,
    writer: OnceCell<&'static Side>,
    reader: OnceCell<&'static Side>,
}

/// The writer or reader view of an [`Output`].
struct Side {
    out: &'static Output,
    write: bool,
}

impl Output {
    /// A tree a program writes at a path of its namespace
    /// ([`Files::output`](super::Files::output)), published per `publish`.
    /// Lives for the rest of the run.
    pub fn new(publish: Publish) -> &'static Output {
        let out: &'static Output = Box::leak(Box::new(Output {
            publish,
            writing: Cell::new(Ram::new()),
            start: Cell::new(None),
            published: Cell::new(Ram::new()),
            unpublished: Cell::new(true),
            publishes: Cell::new(0),
            published_at: Cell::new(None),
            waiting: RefCell::new(Vec::new()),
            writer: OnceCell::new(),
            reader: OnceCell::new(),
        }));
        let _ = out.writer.set(Box::leak(Box::new(Side { out, write: true })));
        let _ = out.reader.set(Box::leak(Box::new(Side { out, write: false })));
        purebin::kernel::register_subsystem(out);
        out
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
        if self.publishes.get() == 0 && input.publishes.get() > 0 {
            self.writing.set(Ram::copy_of(input.published.get()));
        }
        self
    }

    /// The tree a run starts with.
    fn fresh(&self) -> &'static Ram {
        match self.start.get() {
            Some(input) => Ram::copy_of(input.published.get()),
            None => Ram::new(),
        }
    }

    /// The producer's view: its current run's tree, writable
    /// ([`Files::output`](super::Files::output) mounts it).
    pub(super) fn writer(&self) -> &'static dyn FileSystem {
        *self.writer.get().unwrap()
    }

    /// The tree the last run wrote (published or not: the action cache
    /// stores it with the run's status).
    pub fn written(&self) -> &'static dyn FileSystem {
        self.writing.get()
    }

    /// The producer starts a run: a fresh tree.
    pub(super) fn start_run(&self) {
        self.writing.set(self.fresh());
        self.unpublished.set(true);
    }

    /// The producer's run `p` ended: its tree is published if the rule
    /// says so for its status.
    pub(super) fn end_run(&self, p: &Program) {
        if self.unpublished.get() && p.exit_status().is_some_and(|s| self.publishes_on(s)) {
            self.published.set(self.writing.get());
            self.unpublished.set(false);
            self.publishes.set(self.publishes.get() + 1);
            self.published_at.set(Some(purebin::clock::uptime_ns() / 1_000_000));
            purebin::klog!("[{}] output published (snapshot {})", p.name(), self.publishes.get());
        }
    }

    /// Consumers' view: the last published tree, read-only.
    pub fn reader(&self) -> &'static dyn FileSystem {
        *self.reader.get().unwrap()
    }

    /// How many trees were published so far.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// Publishes `tree` as if the producer had written it (from the cache:
    /// the producer didn't run). Consumers see it like any new snapshot.
    pub fn publish_tree(&self, tree: &'static Ram) {
        self.published.set(tree);
        self.unpublished.set(false);
        self.publishes.set(self.publishes.get() + 1);
        self.published_at.set(Some(purebin::clock::uptime_ns() / 1_000_000));
        purebin::klog!("output published from the cache (snapshot {})", self.publishes.get());
    }

    /// True if a run that exited with `status` publishes its tree (per
    /// the [`Publish`] rule): for a run restored from the action cache.
    pub fn publishes_on(&self, status: u32) -> bool {
        match self.publish {
            Publish::Exit => status == 0,
        }
    }

    /// When the last tree was published (ms since boot), if one was.
    pub fn published_at(&self) -> Option<u64> {
        self.published_at.get()
    }
}

impl Subsystem for Output {
    /// Starts the programs waiting for the first published tree.
    fn idle(&self) -> bool {
        if self.publishes.get() == 0 || self.waiting.borrow().is_empty() {
            return false;
        }
        let waiting = core::mem::take(&mut *self.waiting.borrow_mut());
        for p in waiting {
            p.start();
        }
        true
    }
}

impl StartSignal for Output {
    fn add_waiting(&self, program: &'static Program) {
        self.waiting.borrow_mut().push(program);
    }

    /// Once it has published: a program that waits for it and for other
    /// signals (its binary's store paths) doesn't start before that.
    fn ready(&self) -> bool {
        self.publishes() > 0
    }
}

impl Side {
    fn fs(&self) -> &'static Ram {
        if self.write { self.out.writing.get() } else { self.out.published.get() }
    }

    fn writable(&self) -> Result<&'static Ram, Errno> {
        if self.write { Ok(self.fs()) } else { Err(Errno::EROFS) }
    }
}

impl FileSystem for Side {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.fs().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.fs().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            self.writable()?;
        }
        self.fs().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.fs().contents(node)
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.writable()?.create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.writable()?.mkdir(path)
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.writable()?.unlink(path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.writable()?.rmdir(path)
    }
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        self.writable()?.rename(ctx, from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.writable()?.truncate(node, len)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.fs().take_limit()
    }
    fn read_only(&self) -> bool {
        !self.write
    }
    /// The reader changes with each publish: a consumer sees the tree
    /// published when its run started ([`Files::mount`](super::Files::mount)).
    fn changes(&self) -> bool {
        !self.write
    }
    fn tracked(&self) -> bool {
        !self.write
    }
    fn snapshot(&self) -> Option<&'static dyn FileSystem> {
        (!self.write).then(|| self.out.published.get() as &'static dyn FileSystem)
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.fs().readlink(node)
    }
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        FileSystem::symlink(self.writable()?, path, target)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.fs().children(node)
    }
}
