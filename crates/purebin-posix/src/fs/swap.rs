//! [`Swap`]: a file system shown through another, which code can swap
//! for a new one (an output's tree for each run, a download's tree once
//! it's unpacked, a map's published tree).

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

use super::{Access, FileSystem, Kind};
use crate::fd::{OpenFile, Stat};
use purebin::kernel::StartSignal;
use purebin::syscall::{Ctx, Errno};

/// Shows the tree last [`set`](Self::set) (see the [module docs](self)).
pub struct Swap<T: ?Sized + 'static> {
    fs: Cell<&'static T>,
    write: bool,
    kind: Kind,
    /// Each tree it shows is fixed once set, so one is a snapshot: how
    /// to show it as a file system ([`published`](Swap::published)).
    fixed: Option<fn(&'static T) -> &'static dyn FileSystem>,
    /// What says its tree is there ([`ready_when`](Swap::ready_when)).
    signal: Cell<Option<&'static dyn StartSignal>>,
    /// How often [`set`](Swap::set) swapped in a tree.
    sets: Cell<u64>,
}

impl<T: ?Sized + FileSystem> Swap<T> {
    fn new(fs: &'static T, write: bool, kind: Kind, fixed: Option<fn(&'static T) -> &'static dyn FileSystem>) -> &'static Swap<T> {
        Box::leak(Box::new(Swap { fs: Cell::new(fs), write, kind, fixed, signal: Cell::new(None), sets: Cell::new(0) }))
    }

    /// Programs may write it (the tree shown at the time): a run's own
    /// output, not an input ([`Kind::Fixed`]).
    pub fn writable(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, true, Kind::Fixed, None)
    }

    /// Read-only, and an input whose reads are tracked ([`Kind::Tracked`]):
    /// it changes as the kernel runs.
    pub fn input(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, false, Kind::Tracked, None)
    }

    /// Read-only, and content-addressed ([`Kind::Named`]: the Nix store,
    /// whose paths name their contents): reads are recorded by name.
    pub fn named(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, false, Kind::Named(""), None)
    }

    /// Its tree is there once `signal` is ready (a map's first publish, a
    /// checkout): a program mounting it starts then
    /// ([`FileSystem::ready_signal`]).
    pub fn ready_when(&self, signal: &'static dyn StartSignal) -> &Self {
        self.signal.set(Some(signal));
        self
    }

    /// The tree it shows now.
    pub fn get(&self) -> &'static T {
        self.fs.get()
    }

    /// Shows `fs` from now on.
    pub fn set(&self, fs: &'static T) {
        self.sets.set(self.sets.get() + 1);
        self.fs.set(fs);
    }

    /// The tree, for writing calls: `EROFS` if it's read-only.
    fn w(&self) -> Result<&'static T, Errno> {
        if self.write { Ok(self.fs.get()) } else { Err(Errno::EROFS) }
    }
}

impl<T: FileSystem> Swap<T> {
    /// As [`input`](Self::input), for trees that never change once
    /// [`set`](Self::set) (a map's published trees): [`Files::mount`](super::Files::mount)
    /// gives a program the one shown when its run first looks, for the
    /// whole run ([`FileSystem::snapshot`]).
    pub fn published(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, false, Kind::Tracked, Some(|t| t))
    }
}

impl<T: ?Sized + FileSystem> FileSystem for Swap<T> {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.get().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write && !self.write {
            return Err(Errno::EROFS);
        }
        self.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.get().contents(node)
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.w()?.create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.w()?.mkdir(path)
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.w()?.unlink(path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.w()?.rmdir(path)
    }
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        self.w()?.rename(ctx, from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.w()?.truncate(node, len)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.get().take_limit()
    }
    fn read_only(&self) -> bool {
        !self.write || self.get().read_only()
    }
    fn kind(&self) -> Kind {
        self.kind
    }
    fn ready_signal(&'static self) -> Option<&'static dyn StartSignal> {
        self.signal.get()
    }
    /// Its swaps and its tree's changes (both only grow).
    fn version(&self) -> Option<u64> {
        Some(self.sets.get() + self.get().version()?)
    }
    fn snapshot(&self) -> Option<&'static dyn FileSystem> {
        self.fixed.map(|show| show(self.get()))
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.get().readlink(node)
    }
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        self.w()?.symlink(path, target)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.get().children(node)
    }
}
