//! [`Output`]: a tree one program produces and others consume: a
//! variable ([`Var`]) holding the last published [`Tree`].
//!
//! ```ignore
//! let repo = sys::fs::Output::new().continues();          // each command continues from the last good tree
//! git_files.output("/repo", repo);                         // git's runs write here
//! show_files.mount("/repo", repo);                         // another program reads the last published tree
//! ```
//!
//! A program that makes a tree from its inputs and nothing else (a build
//! step) is better a tool's run ([`crate::run`]): it can be answered from
//! the action cache. An output is for a program kept as a program (one
//! that starts others, a test's main program).
//!
//! The producer is the program whose [`Files`](super::Files) has the
//! output at a path ([`Files::output`](super::Files::output)): each of its
//! runs writes there into a fresh, empty tree, or one that starts as a
//! copy of its last published tree ([`continues`](Output::continues):
//! for commands that change it, like `git commit`); nobody else
//! sees it. Processes the program starts write the same tree (their
//! `Files` have the output too), but only the program's own exit ends the
//! run. When the run ends with exit status 0, that tree becomes the
//! published one, and the output is ready until the producer's
//! next run starts. A failed run publishes nothing, and the output isn't
//! ready until a run succeeds: consumers wait (one that would rather go on
//! with the last good tree takes [`last_ready`](super::last_ready) of it). The
//! output, mounted by a consumer, shows it from then on, read-only, and
//! consumers never see a half-written tree. Before the first publish it
//! is an empty directory, but a program that mounts it at setup
//! ([`Files::mount`](super::Files::mount)) waits for it: it starts the
//! first time the output publishes (at the next idle moment).
//!
//! A consumer that mounts the output is given the tree published when its
//! run started, for the whole run ([`Files::mount`](super::Files::mount)).
//! Its [`Reads`](super::Reads) compare that with the latest published
//! tree: a tool's run taking the output as an input is executed again
//! only if the files it read differ in the new tree.
//!
//! Shortcut: a run's tree is written in a `Ram` and copied into a tree
//! when published (and back into a `Ram` for a run that starts from it).

use alloc::boxed::Box;
use core::cell::{Cell, RefCell};

use super::{FileSystem, Ram, Tree, Var};
use purebin::kernel::{Program, Node};

/// A produced tree: the producer's run writes it, consumers mount the
/// output as a variable holding the last published tree.
pub struct Output {
    /// The tree the producer writes in its current run (its view): one
    /// `Ram`, emptied when a run starts, the run's own output (not an
    /// input: a writable file system is written in place, not under the
    /// layer, and its reads aren't recorded).
    writing: &'static Ram,
    /// Each run's tree starts as a copy of the published tree (else empty).
    continues: Cell<bool>,
    /// The tree consumers see.
    published: RefCell<Tree>,
    publishes: Cell<u32>,
    /// Where the producer's latest run is: ready only after a success.
    latest: Cell<Latest>,
}

/// The producer's latest run, as consumers of its output see it.
#[derive(Clone, Copy, PartialEq)]
enum Latest {
    /// None yet, or one going on: not ready.
    Pending,
    /// Exited with status 0: its tree is published, ready.
    Published,
    /// Ended otherwise (the producer's name, its status; an abort's is
    /// [`EXIT_ABORTED`](purebin::kernel::EXIT_ABORTED)): not ready until a
    /// run succeeds.
    Failed(&'static str, u32),
}

impl Output {
    /// A tree a program writes at a path of its namespace
    /// ([`Files::output`](super::Files::output)), published when a run of it
    /// exits with status 0.
    /// Lives for the rest of the run.
    pub fn new() -> &'static Output {
        Box::leak(Box::new(Output {
            writing: Ram::new(),
            continues: Cell::new(false),
            published: RefCell::new(Tree::empty()),
            publishes: Cell::new(0),
            latest: Cell::new(Latest::Pending),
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
        self.latest.set(Latest::Pending);
        self.writing.clear();
        if self.continues.get() {
            let tree = self.published.borrow().clone();
            self.writing.fill_from(&tree);
        }
    }

    /// The producer's run `p` ended: its tree is published if it exited
    /// with status 0.
    pub(super) fn end_run(&self, p: &Program) {
        match p.ended() {
            Some(purebin::Ended::Exited(0)) => {
                *self.published.borrow_mut() = Tree::from_fs(self.writing);
                self.publishes.set(self.publishes.get() + 1);
                self.latest.set(Latest::Published);
                purebin::klog!("[{}] output published (tree {})", p.name(), self.publishes.get());
            }
            Some(purebin::Ended::Exited(status)) => self.latest.set(Latest::Failed(p.name(), status)),
            Some(purebin::Ended::Aborted(_)) => self.latest.set(Latest::Failed(p.name(), purebin::kernel::EXIT_ABORTED)),
            None => {}
        }
    }

    /// How many trees were published so far.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }
}

impl Node for Output {
    /// While its producer's latest run exited with 0 (and no new one is
    /// going on): after a failure a consumer waits (or takes
    /// [`last_ready`](super::last_ready) of it).
    fn ready(&self) -> bool {
        self.latest.get() == Latest::Published
    }
    /// Its producer's latest run failed: nothing published.
    fn failed(&self, report: &mut dyn FnMut(core::fmt::Arguments)) {
        if let Latest::Failed(name, status) = self.latest.get() {
            report(format_args!("[{name}] its output: the run failed (exit {status}), nothing published"));
        }
    }
}

/// The consumers' side: the last published tree (empty before the
/// first publish; consumers wait while it isn't ready). A consumer's run
/// is given the one published when it started.
impl Var for Output {
    fn tree(&self) -> Tree {
        self.published.borrow().clone()
    }
}
