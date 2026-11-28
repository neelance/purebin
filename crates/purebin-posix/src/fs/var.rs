//! [`Var`]: something that changes over time as a variable holding a
//! [`Tree`]: a [`Source`](super::Source), an [`Output`](super::Output), a
//! map's result, a checkout. It replaces its tree, never edits it.
//!
//! A program mounting one ([`Files::mount`](super::Files::mount)) is
//! given, for each run, the tree the variable holds when the run starts:
//! a publish during the run replaces the variable's tree, while the run
//! keeps reading the one it was given. A value can't change under a
//! running program, whatever the variable is. (The graph decides when a
//! run starts, not what it sees afterwards: the scheduler goes on while
//! the program blocks, and a producer may publish then. Per-run stability
//! used to be opt-in per file system, and a map's reader once missed it:
//! `programs/trees` checks this.) Mounting one live (a
//! viewer: [`Files::mount_live`](super::Files::mount_live)) shows its
//! current tree at each look instead.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Access, FileSystem, Kind, Tree};
use crate::fd::{OpenFile, Stat};
use purebin::kernel::Node;
use purebin::syscall::Errno;

/// A variable holding a tree: it replaces its tree, never edits it, and a
/// program mounting it is given one tree per run. As a node of the
/// kernel's graph, it's current when its tree is up to date.
pub trait Var: Node {
    /// The tree it holds now.
    fn tree(&self) -> Tree;
    /// What a cache key needs of a run's reads of it ([`Kind`]): tracked,
    /// unless its trees name themselves (a closure's store paths).
    fn kind(&self) -> Kind {
        Kind::Tracked
    }
}

/// A tree shown as a file system, made once per tree held. Replaced by
/// the next, it's retired: freed when the kernel is next idle ([`retire`]).
struct Shown {
    tree: Tree,
    fs: Box<super::TreeFs>,
}

impl Shown {
    fn of(tree: Tree) -> Shown {
        Shown { fs: Box::new(tree.view()), tree }
    }

    /// Its file system, for as long as it's shown or retired (callers use
    /// it within a syscall or a node's step, never across an idle point).
    fn fs(&self) -> &'static dyn FileSystem {
        // SAFETY: the box isn't freed before the kernel is idle (`retire`),
        // and no caller keeps the reference past that.
        unsafe { &*(&*self.fs as *const super::TreeFs) }
    }
}

/// Views replaced since the kernel was last idle.
struct Retired(RefCell<Vec<Shown>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Retired {}

static RETIRED: Retired = Retired(RefCell::new(Vec::new()));

/// `old` is no longer shown: freed once nothing can be using it.
fn retire(old: Option<Shown>) {
    if let Some(old) = old {
        RETIRED.0.borrow_mut().push(old);
        purebin::kernel::at_idle(|| drop(core::mem::take(&mut *RETIRED.0.borrow_mut())));
    }
}

/// What one run of a program sees of a mounted [`Var`]: the tree it held
/// when the run started ([`bind`](Bound::bind)).
pub(super) struct Bound {
    var: &'static dyn Var,
    run: RefCell<Option<Shown>>,
}

impl Bound {
    pub(super) fn new(var: &'static dyn Var) -> &'static Bound {
        Box::leak(Box::new(Bound { var, run: RefCell::new(None) }))
    }

    /// A run starts: it sees the variable's tree as it is now.
    pub(super) fn bind(&self) {
        let tree = self.var.tree();
        let same = self.run.borrow().as_ref().is_some_and(|s| s.tree.is(&tree));
        if !same {
            retire(self.run.borrow_mut().replace(Shown::of(tree)));
        }
    }

    /// This run's tree (bound now if no run started yet: harness code
    /// looking before the first run).
    fn get(&self) -> &'static dyn FileSystem {
        if self.run.borrow().is_none() {
            self.bind();
        }
        self.run.borrow().as_ref().expect("bound").fs()
    }
}

read_only_through!(Bound, self => self.get(), {
    fn kind(&self) -> Kind {
        self.var.kind()
    }
});

/// A [`Var`]'s current tree at each look: what read tracking compares a
/// run's reads with, and what a live mount shows.
pub(super) struct Latest {
    var: &'static dyn Var,
    shown: RefCell<Option<Shown>>,
}

impl Latest {
    pub(super) fn new(var: &'static dyn Var) -> &'static Latest {
        Box::leak(Box::new(Latest { var, shown: RefCell::new(None) }))
    }

    fn get(&self) -> &'static dyn FileSystem {
        let tree = self.var.tree();
        let same = self.shown.borrow().as_ref().is_some_and(|s| s.tree.is(&tree));
        if !same {
            retire(self.shown.borrow_mut().replace(Shown::of(tree)));
        }
        self.shown.borrow().as_ref().expect("shown").fs()
    }
}

read_only_through!(Latest, self => self.get(), {
    fn kind(&self) -> Kind {
        self.var.kind()
    }
});
