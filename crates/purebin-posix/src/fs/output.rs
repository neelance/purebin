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
//! is an empty directory, but a program that mounts it at setup
//! ([`Files::mount`](super::Files::mount)) waits for it: the server starts
//! the first time `deps` publishes (at the next idle moment).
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
use core::cell::Cell;

use super::{Access, FileSystem, Ram, Swap};
use purebin::kernel::{Program, Node};
use crate::fd::{OpenFile, Stat};
use purebin::syscall::Errno;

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
    /// The tree the producer writes in its current run (its view).
    writing: &'static Swap<Ram>,
    /// Each run's tree starts as a copy of this output's published tree
    /// (else empty).
    start: Cell<Option<&'static Output>>,
    /// The tree consumers see.
    published: Cell<&'static Ram>,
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
            writing: Swap::writable(Ram::new()),
            start: Cell::new(None),
            published: Cell::new(Ram::new()),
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
        if let Some(purebin::Ended::Exited(status)) = p.ended()
            && self.publishes_on(status)
        {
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

impl Node for Output {
    /// Once it has published.
    fn current(&self) -> bool {
        self.publishes() > 0
    }

    /// Its producer, if one runs on demand (a cached action): needing the
    /// output needs it. A goal writing it runs anyway.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some(p) = self.producer.get() {
            each(p);
        }
    }
}

// The consumers' view: changes with each publish, so a consumer sees the
// tree published when its run started (`Files::mount`), an input.
read_only_through!(Output, self => self.published.get(), {
    /// A consumer starts once it was published.
    fn ready_signal(&'static self) -> Option<&'static dyn purebin::kernel::Node> {
        Some(self)
    }
    /// Its publishes: the published tree changes only then.
    fn version(&self) -> Option<u64> {
        Some(self.publishes.get() as u64)
    }
    fn snapshot(&self) -> Option<&'static dyn FileSystem> {
        Some(self.published.get())
    }
});
