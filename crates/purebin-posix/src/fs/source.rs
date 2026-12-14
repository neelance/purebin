//! [`Source`]: a tree the harness builds and edits. It's a variable
//! ([`Var`]) whose edits make new trees, and programs see one tree per run.
//!
//! ```ignore
//! let app = purebin_posix::fs::Source::new();
//! app.file("/package.json", include_bytes!("../app/package.json"));
//! files.mount("/app", app);            // read-only; fixed for each run
//! // later (the harness): a new tree, for the next run
//! app.file("/package.json", include_bytes!("../edits/package.json"));
//! ```
//!
//! A run is given the tree the source holds when it starts, and keeps it.
//! Read tracking ([`Files::inputs`](super::Files::inputs)) records what the
//! run saw and compares it with the source as it is now, so an edit makes
//! a tool's run execute again. Processes a program starts see the same
//! tree, as they share its files ([`purebin_posix::spawn`](crate::spawn)).

use alloc::boxed::Box;
use core::cell::RefCell;

use purebin_graph::Node;

use super::{Tree, Var};

/// A tree the harness builds. Programs can't write it.
pub struct Source {
    tree: RefCell<Tree>,
}

impl Source {
    /// An empty tree. Lives for the rest of the boot.
    pub fn new() -> &'static Source {
        Box::leak(Box::new(Source {
            tree: RefCell::new(Tree::empty()),
        }))
    }

    /// A change from outside the graph ([`subsystem::changed`]): a reading
    /// after it doesn't go on with a pass from before
    /// ([`purebin_graph::in_pass`]), and the next step asks again.
    ///
    /// [`subsystem::changed`]: purebin_machine::subsystem::changed
    fn edit(&self, f: impl FnOnce(&Tree) -> Tree) -> &Self {
        let next = f(&self.tree.borrow());
        *self.tree.borrow_mut() = next;
        purebin_machine::subsystem::changed();
        self
    }

    /// Adds or replaces the file at `path`.
    pub fn file(&self, path: &'static str, data: &'static [u8]) -> &Self {
        self.edit(|t| t.file(path, data))
    }

    /// Adds an empty directory at `path`, replacing what was there.
    pub fn dir(&self, path: &str) -> &Self {
        self.edit(|t| t.dir(path))
    }

    /// Holds `tree` from now on.
    pub fn set(&self, tree: Tree) -> &Self {
        self.edit(|_| tree)
    }

    /// Removes the file or link at `path`.
    pub fn remove(&self, path: &'static str) -> &Self {
        self.edit(|t| t.remove(path))
    }

    /// Adds a symbolic link at `path` to `target`.
    pub fn symlink(&self, path: &str, target: &str) -> &Self {
        self.edit(|t| t.symlink(path, target))
    }
}

/// Always ready.
impl Node for Source {
    fn ready(&self) -> bool {
        true
    }
}

impl Var for Source {
    fn tree(&self) -> Tree {
        self.tree.borrow().clone()
    }
}
