//! [`Output`]: a tree one program produces and others consume, as
//! immutable snapshots.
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
//! is an empty directory; a consumer that needs the tree can wait
//! for it: `server.start_after(deps)` starts the server the first time
//! `deps` publishes (at the next idle moment).
//!
//! A consumer that mounts the output sees the tree published when its run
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

/// A produced tree (see the [module docs](self)). As a file system, it's
/// the consumers' view: the last published tree, read-only.
pub struct Output {
    publish: Publish,
    /// The tree the producer writes in its current run.
    writing: Cell<&'static Ram>,
    /// Each run's tree starts as a copy of this output's published tree
    /// (else empty).
    start: Cell<Option<&'static Output>>,
    /// The tree consumers see.
    published: Cell<&'static Ram>,
    publishes: Cell<u32>,
    /// Programs to start once a tree is published ([`Program::start_after`]).
    waiting: RefCell<Vec<&'static Program>>,
    writer: OnceCell<&'static Writer>,
}

/// The producer's view of an [`Output`]: its current run's tree, writable.
struct Writer(&'static Output);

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
            publishes: Cell::new(0),
            waiting: RefCell::new(Vec::new()),
            writer: OnceCell::new(),
        }));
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
        self
    }

    /// The producer's view ([`Files::output`](super::Files::output) mounts it).
    pub(super) fn writer(&'static self) -> &'static dyn FileSystem {
        *self.writer.get_or_init(|| Box::leak(Box::new(Writer(self))))
    }

    /// The tree the last run wrote (published or not: the action cache
    /// stores it with the run's status).
    pub fn written(&self) -> &'static dyn FileSystem {
        self.writing.get()
    }

    /// The producer starts a run: a fresh tree.
    pub(super) fn start_run(&self) {
        self.writing.set(match self.start.get() {
            Some(input) => Ram::copy_of(input.published.get()),
            None => Ram::new(),
        });
    }

    /// The producer's run `p` ended: its tree is published if the rule
    /// says so for its status.
    pub(super) fn end_run(&self, p: &Program) {
        if p.exit_status().is_some_and(|s| self.publishes_on(s)) {
            self.publish(self.writing.get(), p.name());
        }
    }

    /// Publishes `tree` as if the producer had written it (from the cache:
    /// the producer didn't run). Consumers see it like any new snapshot.
    pub fn publish_tree(&self, tree: &'static Ram) {
        self.publish(tree, "cache");
    }

    fn publish(&self, tree: &'static Ram, by: &str) {
        self.published.set(tree);
        self.publishes.set(self.publishes.get() + 1);
        purebin::klog!("[{by}] output published (snapshot {})", self.publishes.get());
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

// The consumers' view: changes with each publish, so a consumer sees the
// tree published when its run started (`Files::mount`), an input.
read_only_through!(Output, self => self.published.get(), {
    fn tracked(&self) -> bool {
        true
    }
    fn snapshot(&self) -> Option<&'static dyn FileSystem> {
        Some(self.published.get())
    }
});

impl Writer {
    fn fs(&self) -> &'static Ram {
        self.0.writing.get()
    }
}

impl FileSystem for Writer {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.fs().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.fs().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        self.fs().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.fs().contents(node)
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.fs().create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.fs().mkdir(path)
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.fs().unlink(path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.fs().rmdir(path)
    }
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        self.fs().rename(ctx, from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.fs().truncate(node, len)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.fs().take_limit()
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.fs().readlink(node)
    }
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        FileSystem::symlink(self.fs(), path, target)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.fs().children(node)
    }
}
