//! [`Ram`]: a writable file system in kernel RAM. It is the layer a
//! program writes in over its inputs, which are trees (`fs/overlay.rs`),
//! with whiteouts for what it deleted below. It's the only file system
//! anything is written in. `#[doc(hidden)]`: harnesses give programs
//! trees.
//!
//! Programs create, write, truncate, rename and unlink files. A file
//! added by the kernel (`file`) keeps bytes compiled into the kernel
//! until its first write. An unlinked file stays usable through
//! descriptors that are still open, as on Linux.
//!
//! Directories are entries in the same table. The root always exists.
//! Creating a file or directory here creates any missing parent
//! directories, which the overlay's copy-up and mount points need. A
//! program never relies on it: [`Files`](super::Files) answers `ENOENT`
//! for a missing parent first, as Linux does. A directory opens like a
//! file, read-only; the descriptor's offset is then the position in its
//! listing ([`read_dir`](Table::read_dir)).
//!
//! File contents are [`Bytes`]. A file lets go of
//! them when it's gone (unlinked and closed) or moves to a bigger buffer.
//! They're freed with their last holder: a tree published from the file,
//! a program mapping them, a layer's copy. A write to bytes someone else
//! holds copies them first, so a holder's bytes never change.
//!
//! Lookups go through an index by path: a Nix closure is tens of
//! thousands of entries, and Node looks up thousands of paths per run.
//! New entries reuse free slots.
//!
//! Runs write in a `Ram` and not in a [`Tree`](super::Tree) updated per
//! write because what a run writes is private to it, so a `Ram` there
//! can't change under anyone else. Its output is frozen into a tree when
//! the run ends ([`Files::output_tree`](super::Files::output_tree)).
//! Measured (2026-11-28, freezing a `Ram`): devserver's `node_modules`
//! 38 µs, git-clone's repository 0-1 µs, next to runs of tens to
//! hundreds of ms. Revisit when a program writes a big output, with it as
//! the measurement.
//!
//! Shortcuts: every file and directory is mode 0755, owned by root. A
//! file's `x` bit isn't kept: a harness hides what a program mustn't run.
//! Directories can't be renamed.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{RefCell, RefMut};
use core::ops::Bound;

use purebin_machine::syscall::{Ctx, Errno};
use purebin_machine::{Bytes, clock, mmu};

use super::{Access, FileSystem, Path, name_of, names_directory, parent};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};

#[derive(Clone)]
pub(super) struct File {
    path: Path,
    /// Embedded bytes, or frames it may share (a layer's copy, a
    /// published tree, a program's mapping). Written in place only when
    /// nobody else holds them, else copied first.
    data: Bytes,
    /// False once unlinked; the slot is freed when the last descriptor closes.
    linked: bool,
    open: u32,
    dir: bool,
    /// A symbolic link's target; then it has no data.
    link: Option<Rc<[u8]>>,
    /// Last modification, in seconds since the Unix epoch.
    pub mtime: u64,
    /// A layer's mark that the path below it is deleted. Not an entry a
    /// program sees.
    whiteout: bool,
    /// A layer's directory, made where a whiteout was, that hides the one
    /// below it.
    opaque: bool,
    /// For a layer's copy of an entry below it, the `st_dev` and `st_ino`
    /// it keeps, so a program that compares them sees the same file.
    origin: Option<(u64, u64)>,
}

impl File {
    /// The normalized path, without a leading `/`.
    pub(super) fn path(&self) -> &[u8] {
        self.path.as_bytes()
    }

    /// A new linked entry at `path`: a directory, a link to `link`, or a
    /// file holding `data`; not a layer's mark or copy.
    fn new(path: Path, dir: bool, link: Option<Rc<[u8]>>, data: Bytes, mtime: u64) -> File {
        File {
            path,
            data,
            linked: true,
            open: 0,
            dir,
            link,
            mtime,
            whiteout: false,
            opaque: false,
            origin: None,
        }
    }

    /// True if this entry is directly inside the directory with normalized
    /// path `dir` (`b""` for `/`).
    fn is_child_of(&self, dir: &[u8]) -> bool {
        let p = self.path();
        self.linked && !self.whiteout && !p.is_empty() && parent(p) == dir
    }

    pub(super) fn name(&self) -> &[u8] {
        name_of(self.path())
    }
}

/// The entries of a [`Ram`] file system.
pub(super) struct Table {
    files: Vec<Option<File>>,
    /// The linked entries by path, so lookups don't scan `files`.
    index: BTreeMap<Rc<[u8]>, usize>,
    /// The linked entries, whiteouts too, by their directory's path, in
    /// slot order, so listings don't scan `files` either.
    children: BTreeMap<Rc<[u8]>, BTreeSet<usize>>,
    /// Slots of dropped entries in `files`, reused first.
    free: Vec<usize>,
    /// Set when an operation failed because of a kernel limit rather than
    /// something the program did.
    limit: Option<&'static str>,
    /// The most RAM file contents may take, in bytes ([`Ram::ram_limit`]).
    max: Option<usize>,
}

/// Wall-clock time, in seconds since the Unix epoch.
fn now() -> u64 {
    clock::unix_ns() / 1_000_000_000
}

/// When the kernel booted, in seconds since the Unix epoch: the time of
/// files nobody wrote.
fn boot_secs() -> u64 {
    clock::boot_unix_ns() / 1_000_000_000
}

impl Table {
    fn new() -> Self {
        // The root directory (empty normalized path).
        let files = vec![Some(File::new(
            Path::parse(b"").unwrap(),
            true,
            None,
            Bytes::EMPTY,
            boot_secs(),
        ))];
        Table::of(files)
    }

    /// A table of `files`, indexed.
    fn of(files: Vec<Option<File>>) -> Self {
        let index: BTreeMap<Rc<[u8]>, usize> = files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.as_ref()
                    .filter(|f| f.linked)
                    .map(|f| (f.path.shared(), i))
            })
            .collect();
        let free = files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.is_none())
            .map(|(i, _)| i)
            .collect();
        let mut t = Table {
            files,
            index: BTreeMap::new(),
            children: BTreeMap::new(),
            free,
            limit: None,
            max: None,
        };
        for (path, i) in index {
            t.link(path, i);
        }
        t
    }

    /// Indexes entry `i` at `path`, by path and in its directory.
    fn link(&mut self, path: Rc<[u8]>, i: usize) {
        if !path.is_empty() {
            self.children
                .entry(Rc::from(parent(&path)))
                .or_default()
                .insert(i);
        }
        self.index.insert(path, i);
    }

    fn unlink_index(&mut self, path: &[u8], i: usize) {
        self.index.remove(path);
        if let Some(c) = self.children.get_mut(parent(path)) {
            c.remove(&i);
            if c.is_empty() {
                self.children.remove(parent(path));
            }
        }
    }

    fn add_file(&mut self, path: &str, data: Bytes) {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        // A file already there is replaced (open ones keep their contents).
        if self
            .lookup(path.as_bytes())
            .is_ok_and(|f| !self.file(f).dir)
        {
            let _ = self.unlink(&path.as_bytes()[1..]);
        }
        let idx = self
            .create(path.as_bytes())
            .expect("Ram::file: path too long or under a file");
        let f = self.file_mut(idx);
        f.data = data;
        f.mtime = boot_secs();
    }

    /// Why the last failed operation failed, if it was a kernel limit (out
    /// of RAM), and clears it. Handlers then abort the run
    /// (`Process::abort`).
    pub(super) fn take_limit(&mut self) -> Option<&'static str> {
        self.limit.take()
    }

    fn hit_limit(&mut self, why: &'static str) -> Errno {
        self.limit = Some(why);
        Errno::ENOSPC
    }

    /// The entry at normalized path `p`, a whiteout too.
    fn find_any(&self, p: &[u8]) -> Option<usize> {
        self.index.get(p).copied()
    }

    /// The entry at normalized path `p`, not a whiteout.
    fn find(&self, p: &[u8]) -> Option<usize> {
        self.find_any(p).filter(|&i| !self.file(i).whiteout)
    }

    /// The file or directory at `path`, absolute or relative to `/`;
    /// `ENOENT` if there is none, `ENOTDIR` if a parent is a file.
    pub(super) fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        let Some(found) = self.find(p.as_bytes()) else {
            // "a.txt/b" is ENOTDIR on Linux when a.txt is a file.
            let parent_is_file = p
                .as_bytes()
                .iter()
                .enumerate()
                .filter(|&(_, &b)| b == b'/')
                .any(|(i, _)| {
                    self.find(&p.as_bytes()[..i])
                        .is_some_and(|f| !self.file(f).dir)
                });
            return Err(if parent_is_file {
                Errno::ENOTDIR
            } else {
                Errno::ENOENT
            });
        };
        // "file.txt/" names a directory, and a file isn't one.
        if names_directory(path) && !self.file(found).dir {
            Err(Errno::ENOTDIR)
        } else {
            Ok(found)
        }
    }

    /// Creates an empty file at `path`, which must not exist yet, and any
    /// missing parent directories.
    pub(super) fn create(&mut self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if p.as_bytes().is_empty() || names_directory(path) {
            return Err(Errno::EISDIR);
        }
        self.add_entry(p, false, None)
    }

    /// Creates a symbolic link at `path`, which must not exist yet, to
    /// `target`.
    pub(super) fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if p.as_bytes().is_empty() || self.find(p.as_bytes()).is_some() {
            return Err(Errno::EEXIST);
        }
        self.add_entry(p, false, Some(Rc::from(target)))
    }

    /// Creates a directory at `path`, and any missing parent directories;
    /// `EEXIST` if anything is there.
    pub(super) fn mkdir(&mut self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if self.find(p.as_bytes()).is_some() {
            return Err(Errno::EEXIST);
        }
        self.add_entry(p, true, None)
    }

    /// Creates the missing parent directories of `p`; `ENOTDIR` if one of
    /// them is a file.
    fn make_parents(&mut self, p: &Path) -> Result<(), Errno> {
        let bytes = p.as_bytes();
        for (i, _) in bytes.iter().enumerate().filter(|&(_, &b)| b == b'/') {
            match self.find(&bytes[..i]) {
                Some(f) if self.file(f).dir => {}
                Some(_) => return Err(Errno::ENOTDIR),
                None => {
                    self.add_entry(Path::parse(&bytes[..i])?, true, None)?;
                }
            }
        }
        Ok(())
    }

    fn add_entry(&mut self, p: Path, dir: bool, link: Option<Rc<[u8]>>) -> Result<usize, Errno> {
        self.make_parents(&p)?;
        let data = Bytes::EMPTY;
        Ok(self.put(File::new(p, dir, link, data, now())))
    }

    /// Stores `file`, linked, in a free slot, and returns its index.
    fn put(&mut self, file: File) -> usize {
        let path = file.path.shared();
        if let Some(whiteout) = self.find_any(&path) {
            self.remove(whiteout); // a new entry where a layer had a whiteout
        }
        let slot = match self.free.pop() {
            Some(slot) => {
                self.files[slot] = Some(file);
                slot
            }
            None => {
                self.files.push(Some(file));
                self.files.len() - 1
            }
        };
        self.link(path, slot);
        slot
    }

    /// The entry of directory `dir` at listing position `pos`, and the
    /// position after it; `None` at the end. Positions 0 and 1 are `.` and
    /// `..`, returned as `dir` itself and its parent: callers name them.
    /// Entries created or removed during a listing may or may not show up,
    /// as on Linux.
    pub(super) fn read_dir(&self, dir: usize, pos: usize) -> Option<(usize, usize)> {
        let d = self.file(dir).path();
        match pos {
            0 => return Some((dir, 1)),
            1 => return Some((self.find(parent(d)).unwrap_or(0), 2)),
            _ => {}
        }
        self.children
            .get(d)?
            .range(pos - 2..)
            .copied()
            .find(|&i| self.file(i).is_child_of(d))
            .map(|i| (i, i + 3))
    }

    /// Removes the empty directory at `path`.
    pub(super) fn rmdir(&mut self, path: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(path)?;
        // A layer's whiteouts in it go with it.
        let under = [self.file(idx).path(), b"/"].concat();
        let marks: Vec<usize> = self
            .index
            .range::<[u8], _>((Bound::Included(&under[..]), Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(&under))
            .map(|(_, &i)| i)
            .filter(|&i| self.file(i).whiteout)
            .collect();
        for m in marks {
            self.remove(m);
        }
        self.remove(idx);
        Ok(())
    }

    fn remove(&mut self, idx: usize) {
        let path = self.file(idx).path.shared();
        self.unlink_index(&path, idx);
        let f = self.file_mut(idx);
        f.linked = false;
        if f.open == 0 {
            self.drop_entry(idx);
        }
    }

    /// Frees entry `idx`, an unlinked file nobody has open any more, and
    /// lets go of its contents.
    fn drop_entry(&mut self, idx: usize) {
        self.files[idx] = None;
        self.free.push(idx);
    }

    /// Counts an open file referring to file `idx`.
    pub(super) fn open_ref(&mut self, idx: usize) {
        self.file_mut(idx).open += 1;
    }

    /// An unlinked file is gone once the last open file referring to it
    /// ends.
    pub(super) fn close_ref(&mut self, idx: usize) {
        let f = self.file_mut(idx);
        f.open -= 1;
        if !f.linked && f.open == 0 {
            self.drop_entry(idx);
        }
    }

    /// `EISDIR` for a directory.
    pub(super) fn read_at(&self, idx: usize, pos: usize, buf: &mut [u8]) -> Result<usize, Errno> {
        let f = self.file(idx);
        if f.dir {
            return Err(Errno::EISDIR);
        }
        Ok(copy_at(f.data.as_slice(), pos, buf))
    }

    pub(super) fn file(&self, idx: usize) -> &File {
        self.files[idx].as_ref().expect("bad file index")
    }

    fn file_mut(&mut self, idx: usize) -> &mut File {
        self.files[idx].as_mut().expect("bad file index")
    }

    /// Shrinking drops the end, growing adds zeros. `EISDIR` for a
    /// directory.
    pub(super) fn truncate(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        let f = self.file_mut(idx);
        if f.dir {
            return Err(Errno::EISDIR);
        }
        f.mtime = now();
        if len <= f.data.len() && f.data.is_shared() {
            f.data = f.data.slice(0..len); // no copy needed
            return Ok(());
        }
        self.set_len(idx, len)
    }

    /// Removes file `path` from the namespace. Open descriptors keep
    /// working; the file is gone once the last one closes.
    pub(super) fn unlink(&mut self, path: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(path)?;
        self.remove(idx);
        Ok(())
    }

    /// Renames file `from` to `to`, replacing any file at `to` and creating
    /// missing parent directories.
    pub(super) fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(from)?;
        let target = Path::parse(to)?;
        if let Ok(existing) = self.lookup(to)
            && existing != idx
        {
            self.unlink(to)?;
        }
        if let Some(whiteout) = self.find_any(target.as_bytes()) {
            self.remove(whiteout);
        }
        self.make_parents(&target)?;
        let old = self.file(idx).path.shared();
        self.unlink_index(&old, idx);
        self.link(target.shared(), idx);
        self.file_mut(idx).path = target;
        Ok(())
    }

    /// Writes `bytes` at `offset` in file `idx`, growing it as needed,
    /// with zeros in any gap.
    pub(super) fn write_at(
        &mut self,
        idx: usize,
        offset: usize,
        bytes: &[u8],
    ) -> Result<(), Errno> {
        if bytes.is_empty() {
            return Ok(()); // a zero-length write never extends the file
        }
        let end = offset.checked_add(bytes.len()).ok_or(Errno::EINVAL)?;
        let len = self.file(idx).data.len().max(end);
        self.make_writable(idx, offset, len)?;
        self.file_mut(idx).data.write_at(offset, bytes);
        self.file_mut(idx).mtime = now();
        Ok(())
    }

    /// Makes file `idx`'s contents its own, copied if anyone else holds
    /// them, and exactly `len` bytes. Grows the buffer, doubling, and
    /// zeroes newly exposed bytes.
    fn set_len(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        self.make_writable(idx, len, len)
    }

    /// Makes file `idx` exactly `len` bytes, with bytes `from..len` its
    /// own to write (and the zeros it exposes): copied if anyone else
    /// holds a frame of them, or grown, doubling. Only those bytes' frames
    /// are checked, so a write costs what it writes, not the file's size.
    fn make_writable(&mut self, idx: usize, from: usize, len: usize) -> Result<(), Errno> {
        let f = self.file(idx);
        let from = from.min(f.data.len());
        if len > f.data.capacity() || f.data.is_shared_in(from..len) {
            self.grow(idx, len)?;
        }
        self.file_mut(idx).data.set_len(len);
        Ok(())
    }

    /// Gives file `idx` contents of its own with room for at least `len`
    /// bytes, keeping what it has up to `len`. Prefers doubling the
    /// capacity; grows in place when it can.
    fn grow(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        let shared = self.file(idx).data.is_shared();
        let old_cap = if shared {
            0
        } else {
            self.file(idx).data.capacity()
        };
        // Only its own contents count against the limit.
        let used: usize = match self.max {
            Some(_) => self
                .files
                .iter()
                .flatten()
                .filter(|f| !f.data.is_shared())
                .map(|f| f.data.capacity())
                .sum(),
            None => 0,
        };
        let fits = |t: usize| {
            self.max
                .is_none_or(|max| used - old_cap + mmu::align_up(t, mmu::PAGE_SIZE) <= max)
        };
        let targets: Vec<usize> = [len.max(old_cap * 2).max(4096), len.max(4096)]
            .into_iter()
            .filter(|&t| fits(t))
            .collect();
        if targets.is_empty() {
            return Err(self.hit_limit(
                "out of RAM for file contents (its file system's limit, Ram::ram_limit)",
            ));
        }
        // The newest allocation can grow in place: no copy, nothing wasted.
        if !shared {
            for &t in &targets {
                if self.file_mut(idx).data.extend(t) {
                    return Ok(());
                }
            }
        }
        // Otherwise a copy in a new buffer. The old one goes with its
        // last holder.
        for &t in &targets {
            if let Some(mut new) = Bytes::alloc(t) {
                let old = &self.file(idx).data;
                new.write_at(0, &old.as_slice()[..old.len().min(len)]);
                self.file_mut(idx).data = new;
                return Ok(());
            }
        }
        Err(self.hit_limit("out of RAM for file contents"))
    }
}

/// A writable in-memory file system.
pub struct Ram {
    table: RefCell<Table>,
    /// `st_dev` of its files, unique per file system instance.
    dev: u64,
}

/// What a layer has at a path ([`Ram::at`]).
pub(super) enum Layered {
    /// An entry of its own, made or copied up by the run.
    Entry(usize),
    /// The path below is deleted.
    Whiteout,
    /// The path below shows through, unless [`hidden`](Ram::hidden).
    Absent,
}

/// What a layer copies up from below ([`Ram::copy_up`]).
pub(super) enum CopyUp {
    Dir,
    File { data: Bytes },
    Link(Rc<[u8]>),
}

impl Ram {
    /// An empty file system, just its root directory. Lives for the rest
    /// of the run; mount it with [`Files::new`](super::Files::new) or
    /// [`Files::mount`](super::Files::mount).
    pub fn new() -> &'static Ram {
        Box::leak(Box::new(Ram {
            table: RefCell::new(Table::new()),
            dev: super::next_dev(),
        }))
    }

    /// Makes the missing directories above `path` (normalized), where a
    /// file system is mounted, so the mount can be reached. They aren't
    /// the run's doing: as if copied up, not [`made`](Self::made).
    pub(super) fn mount_point(&self, path: &[u8]) {
        let mut t = self.table.borrow_mut();
        let ends = path
            .iter()
            .enumerate()
            .filter(|&(_, &b)| b == b'/')
            .map(|(i, _)| i);
        for end in ends {
            if t.find_any(&path[..end]).is_some() {
                continue;
            }
            let Ok(p) = Path::parse(&path[..end]) else {
                return;
            };
            let idx = t.put(File::new(p, true, None, Bytes::EMPTY, now()));
            let st = self.stat_entry(idx, t.file(idx));
            t.file_mut(idx).origin = Some((st.dev, st.ino));
        }
    }

    /// What this layer has at `path` (normalized).
    pub(super) fn at(&self, path: &[u8]) -> Layered {
        let t = self.table.borrow();
        match t.find_any(path) {
            Some(i) if t.file(i).whiteout => Layered::Whiteout,
            Some(i) => Layered::Entry(i),
            None => Layered::Absent,
        }
    }

    /// True if this layer has nothing above `path` (normalized) but
    /// directories that let what's below show through: no whiteout, link,
    /// file or opaque directory on the way.
    pub(super) fn passes_through(&self, path: &[u8]) -> bool {
        let t = self.table.borrow();
        path.iter()
            .enumerate()
            .filter(|&(_, &b)| b == b'/')
            .all(|(i, _)| {
                t.find_any(&path[..i]).is_none_or(|d| {
                    let f = t.file(d);
                    f.dir && !f.opaque && !f.whiteout
                })
            })
    }

    /// True if a directory of this layer above `path` (normalized) hides
    /// what's below it: an opaque one, made where a whiteout was.
    pub(super) fn hidden(&self, path: &[u8]) -> bool {
        let t = self.table.borrow();
        path.iter()
            .enumerate()
            .filter(|&(_, &b)| b == b'/')
            .any(|(i, _)| t.find(&path[..i]).is_some_and(|d| t.file(d).opaque))
    }

    /// Marks `path` (normalized) deleted, so what's below doesn't show
    /// through any more. Its parent directories must be here already.
    pub(super) fn whiteout(&self, path: &[u8]) {
        let mut t = self.table.borrow_mut();
        let p = Path::parse(path).expect("a walked path");
        t.put(File {
            whiteout: true,
            ..File::new(p, false, None, Bytes::EMPTY, now())
        });
    }

    /// The paths (normalized) where this layer hides what's below: its
    /// whiteouts, and its directories made where a whiteout was.
    pub(super) fn deleted(&self) -> Vec<Rc<[u8]>> {
        let t = self.table.borrow();
        t.index
            .iter()
            .filter(|&(_, &i)| t.file(i).whiteout || t.file(i).opaque)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// True if this layer's entry `node` was made by the run, not copied
    /// up from below.
    pub(super) fn made(&self, node: usize) -> bool {
        self.table.borrow().file(node).origin.is_none()
    }

    pub(super) fn is_opaque(&self, node: usize) -> bool {
        self.table.borrow().file(node).opaque
    }

    pub(super) fn set_opaque(&self, node: usize) {
        self.table.borrow_mut().file_mut(node).opaque = true;
    }

    /// Copies an entry from below up to `path` (normalized), keeping its
    /// `st_dev`, `st_ino` and time. Its parent directories must be here
    /// already. A file shares its bytes until written.
    pub(super) fn copy_up(
        &self,
        path: &[u8],
        item: CopyUp,
        origin: (u64, u64),
        mtime: u64,
    ) -> usize {
        let mut t = self.table.borrow_mut();
        let p = Path::parse(path).expect("a walked path");
        let (data, dir, link) = match item {
            CopyUp::Dir => (Bytes::EMPTY, true, None),
            CopyUp::File { data } => (data, false, None),
            CopyUp::Link(target) => (Bytes::EMPTY, false, Some(target)),
        };
        t.put(File {
            origin: Some(origin),
            ..File::new(p, dir, link, data, mtime)
        })
    }

    /// Limits the RAM its files' contents may take to `bytes`
    /// ([`Files::ram_limit`](super::Files::ram_limit)).
    pub(super) fn ram_limit(&self, bytes: usize) {
        self.table.borrow_mut().max = Some(bytes);
    }

    /// Removes every entry but the root, for the next run's layer. Files
    /// still open stay usable until closed, and bytes a tree or a mapping
    /// holds stay with it.
    pub(super) fn clear(&self) {
        let mut t = self.table.borrow_mut();
        for idx in 1..t.files.len() {
            if t.files[idx].as_ref().is_some_and(|f| f.linked) {
                t.remove(idx);
            }
        }
        t.limit = None;
    }

    /// Adds a file at `path`, absolute within this file system (e.g.
    /// `"/data/words.txt"`), and any missing parent directories. Its
    /// initial contents `data` are compiled into the kernel, copied to RAM
    /// on its first write. It replaces a file already there; descriptors
    /// open on that one keep its contents.
    pub fn file(&self, path: &str, data: &'static [u8]) -> &Self {
        self.table
            .borrow_mut()
            .add_file(path, Bytes::from_static(data));
        self
    }

    fn stat_entry(&self, index: usize, file: &File) -> Stat {
        // Linux reports directories as 4096 bytes on ext4.
        let size = match &file.link {
            Some(target) => target.len(),
            None if file.dir => 4096,
            None => file.data.len(),
        };
        let mode = match &file.link {
            Some(_) => S_IFLNK | 0o777,
            None if file.dir => S_IFDIR | 0o755,
            None => S_IFREG | 0o755,
        };
        // 0 once unlinked but still open. Shortcut: directories say 2,
        // without counting subdirectories.
        let nlink = if file.dir {
            2 * file.linked as u32
        } else {
            file.linked as u32
        };
        let mut st = Stat::node(self.dev, index, mode, nlink, size, file.mtime);
        if let Some((dev, ino)) = file.origin {
            (st.dev, st.ino) = (dev, ino);
        }
        st
    }
}

/// What only a [`Ram`] does, for the layer; `fs/overlay.rs` decides
/// where a write goes. Paths are normalized, within it. The syscalls and
/// the overlay checked what the program asked: a file where a file is
/// removed, an empty directory, no directory replaced by a rename.
impl Ram {
    /// Creates an empty file; the caller checked nothing is there.
    pub(super) fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().create(path)
    }
    /// Creates a directory; `EEXIST` if anything is there.
    pub(super) fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().mkdir(path)
    }
    pub(super) fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.table.borrow_mut().unlink(path)
    }
    /// Removes an empty directory, and a layer's whiteouts in it.
    pub(super) fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.table.borrow_mut().rmdir(path)
    }
    /// Renames a file, replacing any file at `to`. Renaming a directory
    /// is UNSUPPORTED.
    pub(super) fn rename(&self, ctx: &mut Ctx<'_>, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        let mut t = self.table.borrow_mut();
        if let Ok(f) = t.lookup(from)
            && t.file(f).dir
        {
            return Err(ctx.unsupported(format_args!("renaming a directory")));
        }
        t.rename(from, to)
    }
    pub(super) fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.table.borrow_mut().truncate(node, len)
    }
    /// Appends `bytes` to the file at `path`, made with its parents if it
    /// isn't there.
    pub(super) fn append(&self, path: &[u8], bytes: &[u8]) -> Result<(), Errno> {
        let mut t = self.table.borrow_mut();
        let idx = match t.lookup(path) {
            Ok(idx) => idx,
            Err(_) => t.create(path)?,
        };
        let end = t.file(idx).data.len();
        t.write_at(idx, end, bytes)
    }

    /// Creates a symbolic link at `path` to `target`. The caller checked
    /// that nothing is there and the parent directory exists.
    pub(super) fn make_link(&self, path: &[u8], target: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().symlink(path, target)
    }
    /// Why the last failed write or truncate failed, if it was a kernel
    /// limit (e.g. out of RAM) rather than the program's doing. Then the
    /// run is aborted.
    pub(super) fn take_limit(&self) -> Option<&'static str> {
        self.table.borrow_mut().take_limit()
    }
}

impl FileSystem for Ram {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        let t = self.table.borrow();
        self.stat_entry(node, t.file(node))
    }
    fn open(&'static self, node: usize, _access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        Ok(Rc::new(RamFile::open(self, node)))
    }
    fn contents(&self, node: usize) -> Option<Bytes> {
        let t = self.table.borrow();
        let f = t.file(node);
        (!f.dir).then(|| f.data.clone())
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        self.table.borrow().file(node).link.clone()
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let t = self.table.borrow();
        let mut out = Vec::new();
        let mut pos = 2; // after `.` and `..`
        while let Some((entry, next)) = t.read_dir(node, pos) {
            out.push((t.file(entry).name().to_vec(), entry));
            pos = next;
        }
        out
    }
}

/// An open file or directory of a [`Ram`]. The entry stays alive while
/// open, even after an unlink.
pub(super) struct RamFile {
    fs: &'static Ram,
    file: usize,
}

impl RamFile {
    fn open(fs: &'static Ram, file: usize) -> RamFile {
        fs.table.borrow_mut().open_ref(file);
        RamFile { fs, file }
    }

    fn table(&self) -> RefMut<'_, Table> {
        self.fs.table.borrow_mut()
    }
}

impl Drop for RamFile {
    fn drop(&mut self) {
        self.table().close_ref(self.file);
    }
}

impl OpenFile for RamFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        self.table().read_at(self.file, off, buf)
    }

    fn write(&self, ctx: &mut Ctx<'_>, buf: &[u8], off: usize) -> Result<usize, Errno> {
        let r = self.table().write_at(self.file, off, buf);
        r.map_err(|e| super::limit_error(ctx, self.fs, e))?;
        Ok(buf.len())
    }

    fn seekable(&self) -> bool {
        true
    }

    fn stat(&self) -> Stat {
        self.fs.stat(self.file)
    }

    fn truncate(&self, ctx: &mut Ctx<'_>, len: usize) -> Result<(), Errno> {
        let r = self.table().truncate(self.file, len);
        r.map_err(|e| super::limit_error(ctx, self.fs, e))
    }

    /// Records start with `.` and `..`, then entries in slot order.
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        let fs = self.table();
        let dir = self.file;
        if !fs.file(dir).dir {
            return Err(Errno::ENOTDIR);
        }
        super::put_dirents(out, pos, |pos| {
            let (entry, next) = fs.read_dir(dir, pos)?;
            let f = fs.file(entry);
            let name: &[u8] = match pos {
                0 => b".",
                1 => b"..",
                _ => f.name(),
            };
            let dtype = if f.link.is_some() {
                super::DT_LNK
            } else if f.dir {
                super::DT_DIR
            } else {
                super::DT_REG
            };
            // The inode number as stat reports it.
            Some((
                f.origin.map_or(entry as u64 + 10, |o| o.1),
                dtype,
                name,
                next,
            ))
        })
    }

    /// The contents as they are. The handle shares them, so a later write
    /// copies the file, leaving these bytes and a mapping of them
    /// unchanged.
    fn contents(&self) -> Option<Bytes> {
        Some(self.fs.table.borrow().file(self.file).data.clone())
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.table.borrow().file(self.file).path().to_vec())
    }
}
