//! [`Output`]: a tree one program produces and others consume, as
//! immutable snapshots.
//!
//! ```ignore
//! let deps = sys::fs::Output::new(npm, sys::fs::Publish::Exit);
//! npm_files.mount("/app/node_modules", deps.writer());     // npm writes here
//! server_files.mount("/app/node_modules", deps.reader());  // the server reads the last published tree
//! ```
//!
//! The producer writes into a fresh, empty tree every run (the
//! [`writer`](Output::writer)); nobody else sees it. When the run is done
//! (per its [`Publish`] rule), that tree becomes the published one: the
//! [`reader`](Output::reader) shows it from then on, read-only, and
//! consumers never see a half-written tree. Before the first publish the
//! reader is an empty directory.
//!
//! The reader is the same file system object across publishes, so a
//! consumer's [`Reads`](super::Reads) of it compare snapshots: with
//! [`rerun::when_changed`](crate::sys::rerun::when_changed), a consumer is
//! restarted only if the files it read differ in the new snapshot.
//!
//! Shortcut: snapshots are never freed (a retired one may still be open in
//! a consumer); fine for trees of a few MB.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

use super::{Access, FileSystem, Ram};
use crate::kernel::{Program, Subsystem};
use crate::sys::fd::{OpenFile, Stat};
use crate::syscall::{Ctx, Errno};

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
    producer: &'static Program,
    publish: Publish,
    /// The tree the producer writes in its current run.
    writing: Cell<&'static Ram>,
    /// The tree consumers see.
    published: Cell<&'static Ram>,
    /// The current run hasn't been published yet.
    unpublished: Cell<bool>,
    publishes: Cell<u32>,
    writer: OnceCell<&'static Side>,
    reader: OnceCell<&'static Side>,
}

/// The writer or reader view of an [`Output`].
struct Side {
    out: &'static Output,
    write: bool,
}

impl Output {
    /// A tree `producer` writes (through [`writer`](Self::writer)),
    /// published per `publish`. Lives for the rest of the run.
    pub fn new(producer: &'static Program, publish: Publish) -> &'static Output {
        let out: &'static Output = Box::leak(Box::new(Output {
            producer,
            publish,
            writing: Cell::new(Ram::new()),
            published: Cell::new(Ram::new()),
            unpublished: Cell::new(true),
            publishes: Cell::new(0),
            writer: OnceCell::new(),
            reader: OnceCell::new(),
        }));
        let _ = out.writer.set(Box::leak(Box::new(Side { out, write: true })));
        let _ = out.reader.set(Box::leak(Box::new(Side { out, write: false })));
        crate::kernel::register_subsystem(out);
        out
    }

    /// The producer's view: its current run's tree, writable. Mount it in
    /// the producer's [`Files`](super::Files).
    pub fn writer(&self) -> &'static dyn FileSystem {
        *self.writer.get().unwrap()
    }

    /// Consumers' view: the last published tree, read-only.
    pub fn reader(&self) -> &'static dyn FileSystem {
        *self.reader.get().unwrap()
    }

    /// How many trees were published so far.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    fn is_producer(&self, p: &Program) -> bool {
        core::ptr::eq(p, self.producer)
    }
}

impl Subsystem for Output {
    fn program_exited(&self, p: &'static Program) {
        if self.is_producer(p) && self.publish == Publish::Exit && p.exit_status() == Some(0) && self.unpublished.get() {
            self.published.set(self.writing.get());
            self.unpublished.set(false);
            self.publishes.set(self.publishes.get() + 1);
            crate::klog!("[{}] output published (snapshot {})", p.name(), self.publishes.get());
        }
    }

    fn program_started(&self, p: &'static Program) {
        if self.is_producer(p) {
            self.writing.set(Ram::new());
            self.unpublished.set(true);
        }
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
