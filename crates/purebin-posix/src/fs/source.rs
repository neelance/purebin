//! [`Source`]: a tree the harness builds and edits, which programs see as
//! one snapshot per run; and the per-run view [`Files::mount`] gives a
//! program of anything that changes over time (a `Source`, an output's
//! reader). See `docs/TREES.md`.
//!
//! ```ignore
//! let app = sys::fs::Source::new();
//! app.file("/package.json", include_bytes!("../app/package.json"));
//! files.mount("/app", app);            // read-only; fixed for each run
//! // later (the harness): a new snapshot for the next run
//! app.file("/package.json", include_bytes!("../edits/package.json"));
//! ```
//!
//! A run's snapshot is taken when it first looks at the mount, and kept
//! until the program starts another run. Read tracking
//! ([`Files::track`]) records what the run saw and compares it with the
//! source as it is now, so an edit still starts a rule's next run.
//!
//! Shortcut: a spawned process has views of its own, so it may see a
//! later snapshot than its parent if the source changed in between.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

use super::{Access, FileSystem, Ram};
use crate::fd::{OpenFile, Stat};
use purebin::syscall::Errno;

/// A tree the harness builds (see the [module docs](self)). Programs
/// can't write it.
pub struct Source {
    ram: &'static Ram,
    /// Edits so far, and the snapshot of the last count, if one was taken.
    edits: Cell<u64>,
    snapshot: Cell<Option<(u64, &'static Ram)>>,
}

impl Source {
    /// An empty tree. Lives for the rest of the run.
    pub fn new() -> &'static Source {
        Box::leak(Box::new(Source { ram: Ram::new(), edits: Cell::new(0), snapshot: Cell::new(None) }))
    }

    fn edited(&self) -> &Self {
        self.edits.set(self.edits.get() + 1);
        self
    }

    /// Adds or replaces the file at `path` ([`Ram::file`]).
    pub fn file(&self, path: &'static str, data: &'static [u8]) -> &Self {
        self.ram.file(path, data);
        self.edited()
    }

    /// As [`file`](Self::file), mode 0755 ([`Ram::executable`]).
    pub fn executable(&self, path: &'static str, data: &'static [u8]) -> &Self {
        self.ram.executable(path, data);
        self.edited()
    }

    /// Adds an empty directory and missing parents ([`Ram::dir`]).
    pub fn dir(&self, path: &'static str) -> &Self {
        self.ram.dir(path);
        self.edited()
    }

    /// Removes the file or link at `path`.
    pub fn remove(&self, path: &'static str) -> &Self {
        let _ = FileSystem::unlink(self.ram, path.as_bytes());
        self.edited()
    }

    /// Adds a symbolic link ([`Ram::symlink`]).
    pub fn symlink(&self, path: &'static str, target: &'static str) -> &Self {
        self.ram.symlink(path, target);
        self.edited()
    }
}

/// `FileSystem` for a read-only window on another file system (`$base`,
/// from `$s`): reads go there, writes fail with `EROFS`; `$extra` adds
/// methods.
macro_rules! read_only_through {
    ($t:ty, $s:ident => $base:expr, { $($extra:tt)* }) => {
        impl FileSystem for $t {
            fn lookup(&$s, path: &[u8]) -> Result<usize, Errno> { $base.lookup(path) }
            fn stat(&$s, node: usize) -> Stat { $base.stat(node) }
            fn open(&'static $s, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
                if access.write { return Err(Errno::EROFS) }
                $base.open(node, access)
            }
            fn contents(&$s, node: usize) -> Option<&'static [u8]> { $base.contents(node) }
            fn read_only(&$s) -> bool { true }
            fn readlink(&$s, node: usize) -> Option<&'static [u8]> { $base.readlink(node) }
            fn children(&$s, node: usize) -> Vec<(Vec<u8>, usize)> { $base.children(node) }
            $($extra)*
        }
    };
}

// As it is now (for read tracking and the harness).
read_only_through!(Source, self => self.ram, {
    fn changes(&self) -> bool {
        true
    }
    fn tracked(&self) -> bool {
        true
    }
    /// A copy that shares the files' bytes: the harness's files are
    /// embedded (never freed), and edits replace entries, so the copy
    /// stays as it was. One copy per state.
    fn snapshot(&self) -> Option<&'static dyn FileSystem> {
        let edits = self.edits.get();
        if let Some((at, ram)) = self.snapshot.get()
            && at == edits
        {
            return Some(ram);
        }
        let ram = Ram::copy_of(self.ram);
        self.snapshot.set(Some((edits, ram)));
        Some(ram)
    }
});

/// A program's view of something that changes: one snapshot per run,
/// read-only ([`Files::mount`](super::Files::mount) makes it).
pub(super) struct PerRun {
    source: &'static dyn FileSystem,
    current: Cell<Option<&'static dyn FileSystem>>,
}

impl PerRun {
    pub(super) fn new(source: &'static dyn FileSystem) -> &'static PerRun {
        Box::leak(Box::new(PerRun { source, current: Cell::new(None) }))
    }

    /// This run's snapshot (taken now if it has none yet).
    fn tree(&self) -> &'static dyn FileSystem {
        if let Some(t) = self.current.get() {
            return t;
        }
        let t = self.source.snapshot().unwrap_or(self.source);
        self.current.set(Some(t));
        t
    }
}

read_only_through!(PerRun, self => self.tree(), {
    fn tracked(&self) -> bool {
        self.source.tracked()
    }
    fn latest(&self) -> Option<&'static dyn FileSystem> {
        Some(self.source)
    }
    fn next_run(&self) {
        self.current.set(None);
    }
});
