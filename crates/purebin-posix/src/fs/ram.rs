//! [`Ram`]: a writable file system in kernel RAM, the usual root.
//!
//! `root.file(path, data)` adds a file whose initial contents are compiled
//! into the kernel; it is copied into RAM on its first write (the embedded
//! bytes never change). Programs can also create, write, truncate, rename
//! and unlink files. An unlinked file stays usable through descriptors that
//! are still open, as on Linux.
//!
//! Directories are entries in the same table (`File::is_dir`). The root
//! always exists; `root.file` and creating a file or directory create any
//! missing parent directories (Linux would say `ENOENT`), so `/tmp/x` works
//! without a `mkdir /tmp`. A directory opens like a file (read-only); the
//! descriptor's offset is then the position in its listing
//! ([`read_dir`](Table::read_dir)).
//!
//! File contents are [`Bytes`](purebin::Bytes): a file lets go of them
//! when it's gone (unlinked and closed) or moves to a bigger buffer, and
//! they're freed with their last holder (a tree published from the file,
//! a program mapping them, a layer's copy). A write to bytes someone else
//! holds copies them first, so a holder's bytes never change. Lookups go through an
//! index by path (a Nix closure is tens of thousands of entries, and Node
//! looks up thousands of paths per run); new entries reuse free slots.
//!
//! Used as a program's root ([`Files::new`](super::Files::new)), the
//! harness's `Ram` stays as it is: the program writes in a layer over
//! it and its mounts (`fs/overlay.rs`), another `Ram` ([`Ram::view`],
//! with whiteouts for what it deleted below), empty at each run's start.
//! What should carry over is an input of its own: an
//! [`Output`](super::Output) the next run starts from.
//!
//! Why runs write in a `Ram` and not in a [`Tree`](super::Tree) updated
//! per write: what a run writes is private to it (its root layer, an
//! output being written, a map run's `/out`), so a `Ram` there can't
//! change under anyone else; it's frozen into a tree when published
//! ([`Tree::from_fs`](super::Tree::from_fs)). Measured (2026-11-28): publishing devserver's
//! `node_modules` 38 µs, git-clone's repository 0-1 µs, starting a git
//! command from the last repository ([`Ram::fill_from`]) 1-3 µs, next to
//! runs of tens to hundreds of ms. Revisit when a program writes a big
//! output, with it as the measurement.
//!
//! Shortcuts: every file is mode
//! 0644 (but [`Ram::executable`]'s, 0755), every directory 0755, all owned by root; directories can't be
//! renamed.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Access, FileSystem, Path, names_directory};
use purebin::{Bytes, mmu};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};
use purebin::syscall::{Ctx, Errno};

/// A file or directory (see `fs/ram.rs`'s module docs).
#[derive(Clone)]
pub struct File {
    path: Path,
    /// Its contents: embedded bytes, or frames it may share (a layer's
    /// copy, a published tree, a program's mapping); written in place
    /// only when nobody else holds them, else copied first.
    data: Bytes,
    /// False once unlinked; the slot is freed when the last descriptor closes.
    linked: bool,
    open: u32,
    dir: bool,
    /// A symbolic link's target (then it has no data).
    link: Option<Rc<[u8]>>,
    /// Last modification, in seconds since the Unix epoch.
    pub mtime: u64,
    /// Mode 0755 ([`Ram::executable`]).
    exec: bool,
    /// A layer's mark that the path below it is deleted: not an entry a
    /// program sees ([`Files`](super::Files)' overlay).
    whiteout: bool,
    /// A layer's directory that hides the one below it (made where a
    /// whiteout was): nothing below shows through.
    opaque: bool,
    /// A layer's copy of an entry below it: the `st_dev` and `st_ino` it
    /// keeps (a program that compares them sees the same file).
    origin: Option<(u64, u64)>,
}

impl File {
    /// The normalized path (no leading `/`).
    pub fn path(&self) -> &[u8] {
        self.path.as_bytes()
    }

    /// The current contents.
    pub fn data(&self) -> &[u8] {
        self.data.as_slice()
    }

    /// The current contents as a handle: they stay as they are (a later
    /// write copies).
    pub fn bytes(&self) -> Bytes {
        self.data.clone()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// False once unlinked (the file lives on while descriptors are open).
    pub fn is_linked(&self) -> bool {
        self.linked
    }

    /// The target, for a symbolic link.
    pub fn link(&self) -> Option<Rc<[u8]>> {
        self.link.clone()
    }

    /// True for a directory (its data is always empty).
    pub fn is_dir(&self) -> bool {
        self.dir
    }

    /// True if this entry is directly inside the directory with normalized
    /// path `dir` (`b""` for `/`).
    fn is_child_of(&self, dir: &[u8]) -> bool {
        let p = self.path();
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        self.linked && !self.whiteout && !p.is_empty() && parent == dir
    }

    /// The last path component (the name in its directory).
    pub fn name(&self) -> &[u8] {
        let p = self.path();
        p.iter().rposition(|&b| b == b'/').map_or(p, |i| &p[i + 1..])
    }
}

/// The entries of a [`Ram`] file system.
pub struct Table {
    files: Vec<Option<File>>,
    /// The linked entries by path: lookups don't scan `files`.
    index: BTreeMap<Rc<[u8]>, usize>,
    /// Free slots in `files` (dropped entries), reused first.
    free: Vec<usize>,
    /// Set when an operation failed because of a kernel limit rather than
    /// something the program did; see [`take_limit`](Self::take_limit).
    limit: Option<&'static str>,
    /// The most RAM file contents may take ([`Ram::ram_limit`]).
    max: Option<usize>,
}

/// Current wall-clock time in seconds (see [`sys::time`](crate::time)).
fn now() -> u64 {
    crate::time::BOOT_EPOCH + crate::time::uptime_ns() / 1_000_000_000
}

impl Table {
    fn new() -> Self {
        // The root directory (empty normalized path).
        let files = vec![Some(File {
            path: Path::parse(b"").unwrap(),
            data: Bytes::EMPTY,
            linked: true,
            open: 0,
            dir: true,
            link: None,
            mtime: crate::time::BOOT_EPOCH,
            exec: false,
            whiteout: false,
            opaque: false,
            origin: None,
        })];
        Table::of(files)
    }

    /// A table of `files`, indexed.
    fn of(files: Vec<Option<File>>) -> Self {
        let index = files.iter().enumerate().filter_map(|(i, f)| f.as_ref().filter(|f| f.linked).map(|f| (f.path.shared(), i))).collect();
        let free = files.iter().enumerate().filter(|(_, f)| f.is_none()).map(|(i, _)| i).collect();
        Table { files, index, free, limit: None, max: None }
    }

    fn add_file(&mut self, path: &str, data: Bytes) {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        // A file already there is replaced (open ones keep their contents).
        if self.lookup(path.as_bytes()).is_ok_and(|f| !self.file(f).is_dir()) {
            let _ = self.unlink(&path.as_bytes()[1..]);
        }
        let idx = self.create(path.as_bytes()).expect("Ram::file: path too long or under a file");
        let f = self.file_mut(idx);
        f.data = data;
        f.mtime = crate::time::BOOT_EPOCH;
    }

    /// Why the last failed operation failed, if it was a kernel limit (out
    /// of RAM). Clears it. Handlers abort the run (`Program::abort`).
    pub fn take_limit(&mut self) -> Option<&'static str> {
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

    /// The entry at normalized path `p` (not a whiteout).
    fn find(&self, p: &[u8]) -> Option<usize> {
        self.find_any(p).filter(|&i| !self.file(i).whiteout)
    }

    /// Index of the file or directory at `path` (absolute, or relative to
    /// `/`); `ENOENT` if there is none, `ENOTDIR` if a parent is a file.
    pub fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        let Some(found) = self.find(p.as_bytes()) else {
            // "a.txt/b" is ENOTDIR on Linux when a.txt is a file.
            let parent_is_file = p.as_bytes().iter().enumerate().filter(|&(_, &b)| b == b'/').any(|(i, _)| {
                self.find(&p.as_bytes()[..i]).is_some_and(|f| !self.file(f).dir)
            });
            return Err(if parent_is_file { Errno::ENOTDIR } else { Errno::ENOENT });
        };
        // "file.txt/" names a directory, and a file isn't one.
        if names_directory(path) && !self.file(found).dir { Err(Errno::ENOTDIR) } else { Ok(found) }
    }

    /// Creates an empty file at `path` (which must not exist yet), and any
    /// missing parent directories.
    pub fn create(&mut self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if p.as_bytes().is_empty() || names_directory(path) {
            return Err(Errno::EISDIR);
        }
        self.add_entry(p, false, None)
    }

    /// Creates a symbolic link at `path` (which must not exist yet) to `target`.
    pub fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if p.as_bytes().is_empty() || self.find(p.as_bytes()).is_some() {
            return Err(Errno::EEXIST);
        }
        self.add_entry(p, false, Some(Rc::from(target)))
    }

    /// Creates a directory at `path` (`EEXIST` if anything is there), and any
    /// missing parent directories.
    pub fn mkdir(&mut self, path: &[u8]) -> Result<usize, Errno> {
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

    /// Adds an entry at `p` after making sure its parent directories exist.
    fn add_entry(&mut self, p: Path, dir: bool, link: Option<Rc<[u8]>>) -> Result<usize, Errno> {
        self.make_parents(&p)?;
        let data = Bytes::EMPTY;
        Ok(self.put(File { path: p, data, linked: true, open: 0, dir, link, mtime: now(), exec: false, whiteout: false, opaque: false, origin: None }))
    }

    /// Stores `file` (linked) in a free slot; its index.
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
        self.index.insert(path, slot);
        slot
    }

    /// The entry of directory `dir` at listing position `pos`, and the
    /// position after it; `None` at the end. Positions 0 and 1 are `.` and
    /// `..` (returned as `dir` itself and its parent, whose names aren't
    /// "." and ".."; callers name them). Entries created or removed during a
    /// listing may or may not show up, as on Linux.
    pub fn read_dir(&self, dir: usize, pos: usize) -> Option<(usize, usize)> {
        let d = self.file(dir).path();
        match pos {
            0 => return Some((dir, 1)),
            1 => {
                let parent = d.iter().rposition(|&b| b == b'/').map_or(&d[..0], |i| &d[..i]);
                return Some((self.find(parent).unwrap_or(0), 2));
            }
            _ => {}
        }
        (pos - 2..self.files.len())
            .find(|&i| self.files[i].as_ref().is_some_and(|f| f.is_child_of(d)))
            .map(|i| (i, i + 3))
    }

    /// True if directory `dir` has no entries.
    pub fn is_empty_dir(&self, dir: usize) -> bool {
        self.read_dir(dir, 2).is_none()
    }

    /// Removes the empty directory at `path` (`rmdir`).
    pub fn rmdir(&mut self, path: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(path)?;
        if !self.file(idx).dir {
            return Err(Errno::ENOTDIR);
        }
        if idx == 0 {
            return Err(Errno::EBUSY);
        }
        if !self.is_empty_dir(idx) {
            return Err(Errno::ENOTEMPTY);
        }
        // A layer's whiteouts in it go with it.
        let under = [self.file(idx).path(), b"/"].concat();
        let marks: Vec<usize> = self.index.range::<[u8], _>((core::ops::Bound::Included(&under[..]), core::ops::Bound::Unbounded)).take_while(|(k, _)| k.starts_with(&under)).map(|(_, &i)| i).filter(|&i| self.file(i).whiteout).collect();
        for m in marks {
            self.remove(m);
        }
        self.remove(idx);
        Ok(())
    }

    fn remove(&mut self, idx: usize) {
        let path = self.file(idx).path.shared();
        self.index.remove(&path);
        let f = self.file_mut(idx);
        f.linked = false;
        if f.open == 0 {
            self.drop_entry(idx);
        }
    }

    /// Frees entry `idx` and lets go of its contents (an unlinked file
    /// nobody has open any more).
    fn drop_entry(&mut self, idx: usize) {
        self.files[idx] = None;
        self.free.push(idx);
    }

    /// Counts an open file referring to file `idx` (see [`close_ref`](Self::close_ref)).
    pub fn open_ref(&mut self, idx: usize) {
        self.file_mut(idx).open += 1;
    }

    /// Ends an open file's reference to file `idx`; an unlinked file is
    /// gone once the last one ends.
    pub fn close_ref(&mut self, idx: usize) {
        let f = self.file_mut(idx);
        f.open -= 1;
        if !f.linked && f.open == 0 {
            self.drop_entry(idx);
        }
    }

    /// Reads file `idx` from `pos` into `buf`; `EISDIR` for a directory.
    pub fn read_at(&self, idx: usize, pos: usize, buf: &mut [u8]) -> Result<usize, Errno> {
        let f = self.file(idx);
        if f.dir {
            return Err(Errno::EISDIR);
        }
        Ok(copy_at(f.data(), pos, buf))
    }

    /// The entry with index `idx` (from [`lookup`](Self::lookup)).
    pub fn file(&self, idx: usize) -> &File {
        self.files[idx].as_ref().expect("bad file index")
    }

    fn file_mut(&mut self, idx: usize) -> &mut File {
        self.files[idx].as_mut().expect("bad file index")
    }

    /// Sets the length of file `idx`: shrinking drops the end, growing adds
    /// zeros. `EISDIR` for a directory.
    pub fn truncate(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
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

    /// Removes file `path` from the namespace (`EISDIR` for a directory).
    /// Open descriptors keep working; the file is gone once the last one
    /// closes.
    pub fn unlink(&mut self, path: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(path)?;
        if self.file(idx).dir {
            return Err(Errno::EISDIR);
        }
        self.remove(idx);
        Ok(())
    }

    /// Renames file `from` to `to`, replacing any file at `to` and creating
    /// missing parent directories. Renaming a directory is `EISDIR` here
    /// (a kernel limit: callers report it as UNSUPPORTED).
    pub fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        let idx = self.lookup(from)?;
        if self.file(idx).dir {
            return Err(Errno::EISDIR);
        }
        if names_directory(to) {
            return Err(Errno::ENOTDIR);
        }
        let target = Path::parse(to)?;
        if target.as_bytes().is_empty() {
            return Err(Errno::EISDIR);
        }
        match self.lookup(to) {
            Ok(existing) if self.file(existing).dir => return Err(Errno::EISDIR),
            Ok(existing) if existing != idx => self.unlink(to)?,
            _ => {}
        }
        if let Some(whiteout) = self.find_any(target.as_bytes()) {
            self.remove(whiteout);
        }
        self.make_parents(&target)?;
        let old = self.file(idx).path.shared();
        self.index.remove(&old);
        self.index.insert(target.shared(), idx);
        self.file_mut(idx).path = target;
        Ok(())
    }

    /// Writes `bytes` at `offset` in file `idx`, growing it (with zeros in
    /// any gap) as needed.
    pub fn write_at(&mut self, idx: usize, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        if bytes.is_empty() {
            return Ok(()); // a zero-length write never extends the file
        }
        let end = offset.checked_add(bytes.len()).ok_or(Errno::EINVAL)?;
        let len = self.file(idx).len().max(end);
        self.set_len(idx, len)?;
        self.file_mut(idx).data.write_at(offset, bytes);
        self.file_mut(idx).mtime = now();
        Ok(())
    }

    /// Makes file `idx`'s contents its own (copied if anyone else holds
    /// them) and exactly `len` bytes: grows the buffer (doubling) and
    /// zeroes newly exposed bytes.
    fn set_len(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        let f = self.file(idx);
        if f.data.is_shared() || len > f.data.capacity() {
            self.grow(idx, len)?;
        }
        self.file_mut(idx).data.set_len(len);
        Ok(())
    }

    /// Gives file `idx` contents of its own with room for at least `len`
    /// bytes, keeping what it has (up to `len`). Prefers doubling the
    /// capacity; grows in place when it can.
    fn grow(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        let shared = self.file(idx).data.is_shared();
        let old_cap = if shared { 0 } else { self.file(idx).data.capacity() };
        // Under its limit, if it has one (its own contents only).
        let used: usize = match self.max {
            Some(_) => self.files.iter().flatten().filter(|f| !f.data.is_shared()).map(|f| f.data.capacity()).sum(),
            None => 0,
        };
        let fits = |t: usize| self.max.is_none_or(|max| used - old_cap + mmu::align_up(t, mmu::PAGE_SIZE) <= max);
        let targets: Vec<usize> = [len.max(old_cap * 2).max(4096), len.max(4096)].into_iter().filter(|&t| fits(t)).collect();
        if targets.is_empty() {
            return Err(self.hit_limit("out of RAM for file contents (its file system's limit, Ram::ram_limit)"));
        }
        // The newest allocation can grow in place: no copy, nothing wasted.
        if !shared {
            for &t in &targets {
                if self.file_mut(idx).data.extend(t) {
                    return Ok(());
                }
            }
        }
        // Otherwise a copy in a new buffer (the old one goes with its
        // last holder).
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

/// A writable in-memory file system (see `fs/ram.rs`'s module docs).
pub struct Ram {
    table: RefCell<Table>,
    /// `st_dev` of its files: unique per file system instance.
    dev: u64,
    /// The layer its programs write in, with it as their root
    /// ([`view`](Ram::view)).
    view: core::cell::OnceCell<&'static Ram>,
    /// For a layer: what each run starts as a copy of.
    base: Option<&'static Ram>,
}

/// What a layer has at a path ([`Ram::at`]).
pub(super) enum Layered {
    /// An entry of its own (made or copied up by the run).
    Entry(usize),
    /// A whiteout: the path below is deleted.
    Whiteout,
    /// Nothing: the path below shows through (unless [`hidden`](Ram::hidden)).
    Absent,
}

/// What a layer copies up from below ([`Ram::copy_up`]).
pub(super) enum CopyUp {
    Dir,
    File { data: Bytes, exec: bool },
    Link(Rc<[u8]>),
}

impl Ram {
    /// An empty file system (just its root directory). Lives for the rest
    /// of the run; mount it with [`Files::new`](super::Files::new) or
    /// [`Files::mount`](super::Files::mount).
    pub fn new() -> &'static Ram {
        Box::leak(Box::new(Ram { table: RefCell::new(Table::new()), dev: super::next_dev(), view: Default::default(), base: None }))
    }


    /// Adds `tree`'s files (sharing their bytes until written).
    pub fn fill_from(&self, tree: &super::Tree) {
        for (path, item) in tree.walk() {
            match item {
                super::Item::Dir => drop(self.dir(&path)),
                super::Item::Link(target) => drop(self.symlink(&path, core::str::from_utf8(&target).unwrap_or("?"))),
                super::Item::File { bytes, exec } => drop(self.file_bytes(&path, bytes, exec)),
            }
        }
    }

    /// What its programs write, used as their root
    /// ([`Files::new`](super::Files::new)): the run's layer over this
    /// file system and the others mounted, empty at each run's start, so
    /// what a run writes never reaches what's below and is gone at the
    /// next run. The harness reads what a run wrote here (only that),
    /// until the next run starts.
    pub fn view(&'static self) -> &'static Ram {
        self.view.get_or_init(|| {
            let layer: &'static Ram = Box::leak(Box::new(Ram { table: RefCell::new(Table::new()), dev: super::next_dev(), view: Default::default(), base: Some(self) }));
            layer.table.borrow_mut().max = self.table.borrow().max;
            layer
        })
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

    /// True if a directory of this layer above `path` (normalized) hides
    /// what's below it: an opaque one, made where a whiteout was.
    pub(super) fn hidden(&self, path: &[u8]) -> bool {
        let t = self.table.borrow();
        path.iter().enumerate().filter(|&(_, &b)| b == b'/').any(|(i, _)| t.find(&path[..i]).is_some_and(|d| t.file(d).opaque))
    }

    /// Marks `path` (normalized) deleted: what's below doesn't show
    /// through any more. Its parent directories must be here already.
    pub(super) fn whiteout(&self, path: &[u8]) {
        let mut t = self.table.borrow_mut();
        let p = Path::parse(path).expect("a walked path");
        t.put(File { path: p, data: Bytes::EMPTY, linked: true, open: 0, dir: false, link: None, mtime: now(), exec: false, whiteout: true, opaque: false, origin: None });
    }

    /// True if this layer's entry `node` was made by the run (not copied
    /// up from below).
    pub(super) fn made(&self, node: usize) -> bool {
        self.table.borrow().file(node).origin.is_none()
    }

    /// True if directory `node` hides what's below it.
    pub(super) fn is_opaque(&self, node: usize) -> bool {
        self.table.borrow().file(node).opaque
    }

    /// Makes directory `node` hide what's below it.
    pub(super) fn set_opaque(&self, node: usize) {
        self.table.borrow_mut().file_mut(node).opaque = true;
    }

    /// Copies an entry from below up to `path` (normalized; its parent
    /// directories must be here already), keeping its identity
    /// (`origin`: `st_dev`, `st_ino`) and time; a file shares its bytes
    /// until written.
    pub(super) fn copy_up(&self, path: &[u8], item: CopyUp, origin: (u64, u64), mtime: u64) -> usize {
        let mut t = self.table.borrow_mut();
        let p = Path::parse(path).expect("a walked path");
        let (data, dir, link, exec) = match item {
            CopyUp::Dir => (Bytes::EMPTY, true, None, false),
            CopyUp::File { data, exec } => (data, false, None, exec),
            CopyUp::Link(target) => (Bytes::EMPTY, false, Some(target), false),
        };
        t.put(File { path: p, data, linked: true, open: 0, dir, link, mtime, exec, whiteout: false, opaque: false, origin: Some(origin) })
    }

    /// Limits the RAM its files' contents may take (and its runs' layer's,
    /// [`view`](Self::view)) to `bytes`: a write past it fails as when
    /// RAM runs out (`ENOSPC`, and the run is aborted). For tests of what
    /// happens then.
    pub fn ram_limit(&self, bytes: usize) -> &Self {
        self.table.borrow_mut().max = Some(bytes);
        if let Some(layer) = self.view.get() {
            layer.table.borrow_mut().max = Some(bytes);
        }
        self
    }

    /// Removes every entry but the root (files still open stay usable
    /// until closed; bytes a tree or a mapping holds stay with it): the
    /// same `Ram` written afresh (an output's next run).
    pub fn clear(&self) {
        let mut t = self.table.borrow_mut();
        for idx in 1..t.files.len() {
            if t.files[idx].as_ref().is_some_and(|f| f.linked) {
                t.remove(idx);
            }
        }
        t.limit = None;
    }

    /// Adds a file at `path` (absolute within this file system, e.g.
    /// `"/data/words.txt"`), with initial contents `data` compiled into the
    /// kernel (copied to RAM on its first write), replacing a file already
    /// there (descriptors open on it keep its contents). Creates missing
    /// parent directories.
    pub fn file(&self, path: &str, data: &'static [u8]) -> &Self {
        self.table.borrow_mut().add_file(path, Bytes::from_static(data));
        self
    }

    /// As [`file`](Self::file), with contents `data` (sharing them until
    /// written).
    pub fn file_bytes(&self, path: &str, data: Bytes, exec: bool) -> &Self {
        let mut t = self.table.borrow_mut();
        t.add_file(path, data);
        let idx = t.lookup(path.as_bytes()).expect("just added");
        t.file_mut(idx).exec = exec;
        drop(t);
        self
    }

    /// As [`file`](Self::file), with mode 0755 (a script, a binary from a
    /// package: programs check the bit before they run it).
    pub fn executable(&self, path: &str, data: &'static [u8]) -> &Self {
        self.file_bytes(path, Bytes::from_static(data), true)
    }

    /// Adds an empty directory at `path` (absolute within this file
    /// system), and missing parents: for programs that write into a
    /// directory they expect to exist (creating a file under a missing
    /// directory is `ENOENT`, as on Linux).
    pub fn dir(&self, path: &str) -> &Self {
        assert!(path.starts_with('/'), "directory path must be absolute: {path}");
        let mut t = self.table.borrow_mut();
        match t.mkdir(path.as_bytes()) {
            Ok(_) | Err(Errno::EEXIST) => {}
            Err(e) => panic!("Ram::dir({path}): {e:?}"),
        }
        drop(t);
        self
    }

    /// Adds a symbolic link at `path` (absolute within this file system) to
    /// `target` (any path; it may dangle), creating missing parent
    /// directories.
    pub fn symlink(&self, path: &str, target: &str) -> &Self {
        assert!(path.starts_with('/'), "link path must be absolute: {path}");
        let mut t = self.table.borrow_mut();
        t.symlink(path.as_bytes(), target.as_bytes()).expect("Ram::symlink: path too long or exists, or a parent is a file");
        drop(t);
        self
    }

    fn stat_entry(&self, index: usize, file: &File) -> Stat {
        // Linux reports directories as 4096 bytes on ext4.
        let size = match &file.link {
            Some(target) => target.len(),
            None if file.is_dir() => 4096,
            None => file.len(),
        };
        let mode = match &file.link {
            Some(_) => S_IFLNK | 0o777,
            None if file.is_dir() => S_IFDIR | 0o755,
            None if file.exec => S_IFREG | 0o755,
            None => S_IFREG | 0o644,
        };
        // 0 once unlinked (still open). Shortcut: directories say 2,
        // without counting subdirectories.
        let nlink = if file.is_dir() { 2 * file.is_linked() as u32 } else { file.is_linked() as u32 };
        let mut st = Stat::node(self.dev, index, mode, nlink, size, file.mtime);
        if let Some((dev, ino)) = file.origin {
            (st.dev, st.ino) = (dev, ino);
        }
        st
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
        (!f.is_dir()).then(|| f.bytes())
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().mkdir(path)
    }
    fn as_root(&'static self) -> Option<&'static Ram> {
        self.base.is_none().then(|| self.view())
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.table.borrow_mut().unlink(path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.table.borrow_mut().rmdir(path)
    }
    /// Renaming a directory is UNSUPPORTED.
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        let mut t = self.table.borrow_mut();
        if let Ok(f) = t.lookup(from)
            && t.file(f).is_dir()
        {
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("renaming a directory")));
        }
        t.rename(from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.table.borrow_mut().truncate(node, len)
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        self.table.borrow().file(node).link()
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
    fn symlink(&self, path: &[u8], target: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().symlink(path, target)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.table.borrow_mut().take_limit()
    }
}

/// An open file or directory of a [`Ram`]. The entry stays alive while
/// open, even after an unlink.
pub struct RamFile {
    fs: &'static Ram,
    file: usize,
}

impl RamFile {
    fn open(fs: &'static Ram, file: usize) -> RamFile {
        fs.table.borrow_mut().open_ref(file);
        RamFile { fs, file }
    }

    fn table(&self) -> core::cell::RefMut<'_, Table> {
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

    fn write(&self, ctx: &mut Ctx, buf: &[u8], off: usize) -> Result<usize, Errno> {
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

    fn truncate(&self, ctx: &mut Ctx, len: usize) -> Result<(), Errno> {
        let r = self.table().truncate(self.file, len);
        r.map_err(|e| super::limit_error(ctx, self.fs, e))
    }

    /// Records start with `.` and `..`, then entries in creation order.
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        let fs = self.table();
        let dir = self.file;
        if !fs.file(dir).is_dir() {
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
            let dtype = if f.link().is_some() {
                super::DT_LNK
            } else if f.is_dir() {
                super::DT_DIR
            } else {
                super::DT_REG
            };
            // The inode number as stat reports it.
            Some((f.origin.map_or(entry as u64 + 10, |o| o.1), dtype, name, next))
        })
    }

    /// The contents as they are: a later write copies the file (the
    /// handle shares them), leaving these bytes (and a mapping of them)
    /// unchanged.
    fn contents(&self) -> Option<Bytes> {
        Some(self.fs.table.borrow().file(self.file).bytes())
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.table.borrow().file(self.file).path().to_vec())
    }
}
