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
//! copy of its last published tree ([`continues`](Output::continues):
//! for commands that change it, like `git commit`); nobody else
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

use super::{FileSystem, Ram, Tree, Var};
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
    /// The tree the producer writes in its current run (its view): one
    /// `Ram`, emptied when a run starts, the run's own output (not an
    /// input: a `Ram` is [`Kind::Fixed`](super::Kind::Fixed)).
    writing: &'static Ram,
    /// Each run's tree starts as a copy of the published tree (else empty).
    continues: Cell<bool>,
    /// The tree consumers see.
    published: RefCell<Tree>,
    publishes: Cell<u32>,
}

impl Output {
    /// A tree a program writes at a path of its namespace
    /// ([`Files::output`](super::Files::output)), published per `publish`.
    /// Lives for the rest of the run.
    pub fn new(publish: Publish) -> &'static Output {
        Box::leak(Box::new(Output {
            publish,
            writing: Ram::new(),
            continues: Cell::new(false),
            published: RefCell::new(Tree::empty()),
            publishes: Cell::new(0),
        }))
    }

    /// Each run of the producer starts with a copy of the last published
    /// tree (empty before the first publish) instead of an empty one: it
    /// continues from the last good run (commands on one repository, one
    /// after another). The copy shares the files' bytes until the
    /// producer writes them, and the published tree stays as it was (a
    /// failed run changes nothing).
    pub fn continues(&'static self) -> &'static Output {
        self.continues.set(true);
        self
    }

    /// The tree the producer writes (the last run's, published or not),
    /// and what [`Files::output`](super::Files::output) mounts.
    pub fn written(&self) -> &'static dyn FileSystem {
        self.writing
    }

    /// The producer starts a run: a fresh tree, written in the same `Ram`
    /// emptied (the last run's files stay with the tree published from
    /// them, which shares their bytes).
    pub(super) fn start_run(&self) {
        self.writing.clear();
        if self.continues.get() {
            let tree = self.published.borrow().clone();
            self.writing.fill_from(&tree);
        }
    }

    /// The producer's run `p` ended: its tree is published if the rule
    /// says so for its status.
    pub(super) fn end_run(&self, p: &Program) {
        if let Some(purebin::Ended::Exited(status)) = p.ended()
            && match self.publish {
                Publish::Exit => status == 0,
            }
        {
            *self.published.borrow_mut() = Tree::from_fs(self.writing);
            self.publishes.set(self.publishes.get() + 1);
            purebin::klog!("[{}] output published (tree {})", p.name(), self.publishes.get());
        }
    }

    /// How many trees were published so far.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }
}

impl Node for Output {
    /// Once it has published (its producer, a goal, runs anyway).
    fn current(&self) -> bool {
        self.publishes() > 0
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
