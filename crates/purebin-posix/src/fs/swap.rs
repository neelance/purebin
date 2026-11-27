//! [`Swap`]: a file system shown through another, which code can swap
//! for a new one (an output's tree for each run, a download's tree once
//! it's unpacked, a map's published tree).

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

use super::{Access, FileSystem};
use crate::fd::{OpenFile, Stat};
use purebin::syscall::{Ctx, Errno};

/// Shows the tree last [`set`](Self::set) (see the [module docs](self)).
pub struct Swap<T: ?Sized + 'static> {
    fs: Cell<&'static T>,
    write: bool,
    tracked: bool,
    /// Each tree it shows is fixed once set, so one is a snapshot: how
    /// to show it as a file system ([`published`](Swap::published)).
    fixed: Option<fn(&'static T) -> &'static dyn FileSystem>,
}

impl<T: ?Sized + FileSystem> Swap<T> {
    fn new(fs: &'static T, write: bool, tracked: bool, fixed: Option<fn(&'static T) -> &'static dyn FileSystem>) -> &'static Swap<T> {
        Box::leak(Box::new(Swap { fs: Cell::new(fs), write, tracked, fixed }))
    }

    /// Programs may write it (the tree shown at the time).
    pub fn writable(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, true, false, None)
    }

    /// Read-only, and an input whose reads are tracked
    /// ([`FileSystem::tracked`]): it changes as the kernel runs.
    pub fn input(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, false, true, None)
    }


    /// Read-only, and fixed by the kernel image once it's there (a
    /// download pinned by hash): not tracked.
    pub fn pinned(fs: &'static T) -> &'static Swap<T> {
        Swap::new(fs, false, false, None)
    }

    /// The tree it shows now.
    pub fn get(&self) -> &'static T {
        self.fs.get()
    }

    /// Shows `fs` from now on.
    pub fn set(&self, fs: &'static T) {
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
        Swap::new(fs, false, true, Some(|t| t))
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
    fn tracked(&self) -> bool {
        self.tracked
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
