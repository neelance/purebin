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
//! File contents are freed when a file is gone (unlinked and closed) and
//! when a growing file moves to a bigger buffer. Lookups go through an
//! index by path (a Nix closure is tens of thousands of entries, and Node
//! looks up thousands of paths per run); new entries reuse free slots.
//!
//! Used as a program's root ([`Files::new`](super::Files::new)), the
//! harness's `Ram` is the base: the program sees and writes its run's
//! layer ([`Ram::view`]), a copy of the base that each run starts
//! afresh. A copy, not an overlay: entries share their bytes until
//! written, so there are no whiteouts or merged listings (an overlay
//! was tried first: 298 lines; the copy is a few dozen).
//! What should carry over is an input of its own: an
//! [`Output`](super::Output) the next run starts from.
//!
//! Why runs write in a `Ram` and not in a [`Tree`](super::Tree) updated
//! per write: what a run writes is private to it (its root layer, an
//! output being written, a map run's `/out`), so a `Ram` there can't
//! change under anyone else; it's frozen into a tree when published
//! ([`Tree::from_fs`](super::Tree::from_fs)). Measured (2026-11-28): publishing devserver's
//! `node_modules` 38 µs, git-clone's repository 0-1 µs, starting a git
//! command from the last repository ([`Ram::from_tree`]) 1-3 µs, a root
//! layer's refill 0-12 µs, next to runs of tens to hundreds of ms.
//! Writing trees instead would take an overlay (the one rejected above)
//! or every harness's root as a `Tree`. Revisit when a program writes a
//! big output or root, with it as the measurement.
//!
//! Shortcuts: every file is mode
//! 0644 (but [`Ram::executable`]'s and [`Ram::program`]'s, 0755), every directory 0755, all owned by root; directories can't be
//! renamed.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Access, FileSystem, Path, names_directory};
use purebin::mmu;
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};
use purebin::syscall::{Ctx, Errno};

#[derive(Clone, Copy)]
enum Data {
    /// Compiled into the kernel; copied to RAM on the first write.
    Embedded(&'static [u8]),
    /// `cap` bytes of RAM at `addr`, the first `len` in use.
    Ram { addr: usize, len: usize, cap: usize },
}

/// A file or directory (see the [module docs](self)).
#[derive(Clone)]
pub struct File {
    path: Path,
    data: Data,
    /// False once unlinked; the slot is freed when the last descriptor closes.
    linked: bool,
    open: u32,
    dir: bool,
    /// A symbolic link's target (then it has no data).
    link: Option<&'static [u8]>,
    /// Last modification, in seconds since the Unix epoch.
    pub mtime: u64,
    /// Mode 0755: a program's entry ([`Ram::program`]).
    exec: bool,
}

impl File {
    /// The normalized path (no leading `/`).
    pub fn path(&self) -> &[u8] {
        self.path.as_bytes()
    }

    /// The current contents. Valid until the file is next written.
    pub fn data(&self) -> &'static [u8] {
        match self.data {
            Data::Embedded(d) => d,
            Data::Ram { len: 0, .. } => &[],
            Data::Ram { addr, len, .. } => unsafe { core::slice::from_raw_parts(addr as *const u8, len) },
        }
    }

    pub fn len(&self) -> usize {
        self.data().len()
    }

    /// The contents if they are still the embedded bytes (never written).
    pub fn embedded(&self) -> Option<&'static [u8]> {
        match self.data {
            Data::Embedded(d) => Some(d),
            Data::Ram { .. } => None,
        }
    }

    /// False once unlinked (the file lives on while descriptors are open).
    pub fn is_linked(&self) -> bool {
        self.linked
    }

    /// True for a directory (its data is always empty).
    /// The target, for a symbolic link.
    pub fn link(&self) -> Option<&'static [u8]> {
        self.link
    }

    pub fn is_dir(&self) -> bool {
        self.dir
    }

    /// True if this entry is directly inside the directory with normalized
    /// path `dir` (`b""` for `/`).
    fn is_child_of(&self, dir: &[u8]) -> bool {
        let p = self.path();
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        self.linked && !p.is_empty() && parent == dir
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
            data: Data::Ram { addr: 0, len: 0, cap: 0 },
            linked: true,
            open: 0,
            dir: true,
            link: None,
            mtime: crate::time::BOOT_EPOCH,
            exec: false,
        })];
        Table::of(files)
    }

    /// A table of `files`, indexed.
    fn of(files: Vec<Option<File>>) -> Self {
        let index = files.iter().enumerate().filter_map(|(i, f)| f.as_ref().filter(|f| f.linked).map(|f| (f.path.shared(), i))).collect();
        let free = files.iter().enumerate().filter(|(_, f)| f.is_none()).map(|(i, _)| i).collect();
        Table { files, index, free, limit: None, max: None }
    }

    fn add_file(&mut self, path: &'static str, data: &'static [u8]) {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        // A file already there is replaced (open ones keep their contents).
        if self.lookup(path.as_bytes()).is_ok_and(|f| !self.file(f).is_dir()) {
            let _ = self.unlink(&path.as_bytes()[1..]);
        }
        let idx = self.create(path.as_bytes()).expect("Ram::file: path too long or under a file");
        let f = self.file_mut(idx);
        f.data = Data::Embedded(data);
        f.mtime = crate::time::BOOT_EPOCH;
    }

    /// Sets file `idx`'s executable bit (mode 0755 or 0644).
    pub fn set_exec(&mut self, idx: usize, exec: bool) {
        self.file_mut(idx).exec = exec;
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

    fn find(&self, p: &[u8]) -> Option<usize> {
        self.index.get(p).copied()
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
    pub fn symlink(&mut self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if p.as_bytes().is_empty() || self.find(p.as_bytes()).is_some() {
            return Err(Errno::EEXIST);
        }
        self.add_entry(p, false, Some(target))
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
    fn add_entry(&mut self, p: Path, dir: bool, link: Option<&'static [u8]>) -> Result<usize, Errno> {
        self.make_parents(&p)?;
        let data = Data::Ram { addr: 0, len: 0, cap: 0 };
        Ok(self.put(File { path: p, data, linked: true, open: 0, dir, link, mtime: now(), exec: false }))
    }

    /// Stores `file` (linked) in a free slot; its index.
    fn put(&mut self, file: File) -> usize {
        let path = file.path.shared();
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

    /// Frees entry `idx` and its RAM buffer (an unlinked file nobody has
    /// open any more).
    fn drop_entry(&mut self, idx: usize) {
        if let Some(File { data: Data::Ram { addr, cap, .. }, .. }) = self.files[idx]
            && cap > 0
        {
            mmu::free_contiguous(addr, cap);
        }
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
        if let Data::Embedded(d) = f.data
            && len <= d.len()
        {
            f.data = Data::Embedded(&d[..len]); // no copy needed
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
        if let Data::Ram { addr, .. } = self.file(idx).data {
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), (addr + offset) as *mut u8, bytes.len()) };
        }
        self.file_mut(idx).mtime = now();
        Ok(())
    }

    /// Makes file `idx` a RAM file of exactly `len` bytes: copies embedded
    /// data, grows the buffer (doubling), and zeroes newly exposed bytes.
    fn set_len(&mut self, idx: usize, len: usize) -> Result<(), Errno> {
        let (addr, cur, cap) = match self.file(idx).data {
            Data::Ram { addr, len: cur, cap } if len <= cap => (addr, cur, cap),
            _ => self.grow(idx, len)?,
        };
        if len > cur {
            unsafe { core::ptr::write_bytes((addr + cur) as *mut u8, 0, len - cur) };
        }
        self.file_mut(idx).data = Data::Ram { addr, len, cap };
        Ok(())
    }

    /// Gives file `idx` a RAM buffer of at least `len` bytes, keeping its
    /// contents (up to `len`). Prefers doubling the capacity. Returns the
    /// buffer's address, the length of the kept contents, and the capacity.
    fn grow(&mut self, idx: usize, len: usize) -> Result<(usize, usize, usize), Errno> {
        let data = self.file(idx).data;
        let old = self.file(idx).data();
        let old_cap = match data {
            Data::Ram { cap, .. } => cap,
            Data::Embedded(_) => 0,
        };
        // Under its limit, if it has one (the contents' buffers only).
        let used: usize = self.files.iter().flatten().map(|f| if let Data::Ram { cap, .. } = f.data { cap } else { 0 }).sum();
        let fits = |t: usize| self.max.is_none_or(|max| used - old_cap + mmu::align_up(t, mmu::PAGE_SIZE) <= max);
        let targets: Vec<usize> = [len.max(old_cap * 2).max(4096), len.max(4096)].into_iter().filter(|&t| fits(t)).collect();
        if targets.is_empty() {
            return Err(self.hit_limit("out of RAM for file contents (its file system's limit, Ram::ram_limit)"));
        }
        // The newest allocation can grow in place: no copy, nothing wasted.
        if let Data::Ram { addr, len: cur, cap } = data
            && cap > 0
        {
            for &t in &targets {
                if mmu::extend_contiguous(addr, cap, t) {
                    return Ok((addr, cur, mmu::align_up(t, mmu::PAGE_SIZE)));
                }
            }
        }
        // Otherwise copy to a new buffer and free the old one.
        for &t in &targets {
            if let Some(addr) = mmu::alloc_contiguous(t) {
                let keep = old.len().min(len);
                unsafe { core::ptr::copy_nonoverlapping(old.as_ptr(), addr as *mut u8, keep) };
                if let Data::Ram { addr: old_addr, cap, .. } = data
                    && cap > 0
                {
                    mmu::free_contiguous(old_addr, cap);
                }
                return Ok((addr, keep, mmu::align_up(t, mmu::PAGE_SIZE)));
            }
        }
        Err(self.hit_limit("out of RAM for file contents"))
    }
}

/// A writable in-memory file system (see the [module docs](self)).
pub struct Ram {
    table: RefCell<Table>,
    /// `st_dev` of its files: unique per file system instance.
    dev: u64,
    /// How its programs see it as their root: a layer, a fresh copy of it
    /// for each run ([`view`](Ram::view)).
    view: core::cell::OnceCell<&'static Ram>,
    /// For a layer: what each run starts as a copy of.
    base: Option<&'static Ram>,
}

/// `f` as an entry of a copy: its bytes shared until written (as
/// embedded files are), not open.
fn copied(f: &File) -> File {
    File { data: Data::Embedded(f.data()), open: 0, ..f.clone() }
}

impl Ram {
    /// An empty file system (just its root directory). Lives for the rest
    /// of the run; mount it with [`Files::new`](super::Files::new) or
    /// [`Files::mount`](super::Files::mount).
    pub fn new() -> &'static Ram {
        Box::leak(Box::new(Ram { table: RefCell::new(Table::new()), dev: super::next_dev(), view: Default::default(), base: None }))
    }


    /// A new `Ram` holding `tree`'s files (sharing their bytes until
    /// written): a tree to write on (an output's run that starts from
    /// another's published tree). Lives for the rest of the run.
    pub fn from_tree(tree: &super::Tree) -> &'static Ram {
        use crate::fd::{S_IFDIR, S_IFLNK};
        let ram = Ram::new();
        let fs = tree.mount();
        for (path, node) in super::walk(fs, b"") {
            let at = purebin::leak_str(&[b"/", &path[..]].concat());
            let st = fs.stat(node);
            match st.mode & 0o170000 {
                S_IFDIR => drop(ram.dir(at)),
                S_IFLNK => drop(ram.symlink(at, purebin::leak_str(fs.readlink(node).unwrap_or(b"")))),
                _ => {
                    let data = fs.contents(node).unwrap_or(b"");
                    if st.mode & 0o111 != 0 { ram.executable(at, data) } else { ram.file(at, data) };
                }
            }
        }
        ram
    }

    /// This file system as its programs see it, used as their root
    /// ([`Files::new`](super::Files::new)): the run's layer, which starts
    /// each run as a copy of it (sharing the bytes until written), so
    /// what a run writes never reaches it and is gone at the next run.
    /// The harness reads what a run wrote here, until the next run starts.
    pub fn view(&'static self) -> &'static Ram {
        self.view.get_or_init(|| {
            let layer: &'static Ram = Box::leak(Box::new(Ram { table: RefCell::new(Table::new()), dev: super::next_dev(), view: Default::default(), base: Some(self) }));
            layer.table.borrow_mut().max = self.table.borrow().max;
            layer.refill();
            layer
        })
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

    /// A mount point at `path`: a directory here and, for a layer, in its
    /// base (which each run's copy starts from).
    pub(super) fn mount_point(&self, path: &[u8]) {
        if let Some(base) = self.base {
            base.mount_point(path);
        }
        let _ = self.table.borrow_mut().mkdir(path);
    }

    /// A layer's new run: its entries go (files still open stay usable
    /// until closed; then their RAM is freed: copy what the last run wrote
    /// first, [`Tree::copied_from`](super::Tree::copied_from)), and the
    /// base's are copied in. [`Files`](super::Files) does this for its
    /// root at each run; for another layer (a pooled image's output) its
    /// owner does.
    pub fn refill(&self) {
        let Some(base) = self.base else { return };
        let mut t = self.table.borrow_mut();
        for idx in 1..t.files.len() {
            if t.files[idx].as_ref().is_some_and(|f| f.linked) {
                t.remove(idx);
            }
        }
        t.limit = None;
        for f in base.table.borrow().files.iter().skip(1).flatten().filter(|f| f.linked) {
            t.put(copied(f));
        }
    }

    /// Adds a file at `path` (absolute within this file system, e.g.
    /// `"/data/words.txt"`), with initial contents `data` compiled into the
    /// kernel (copied to RAM on its first write), replacing a file already
    /// there (descriptors open on it keep its contents). Creates missing
    /// parent directories.
    pub fn file(&self, path: &'static str, data: &'static [u8]) -> &Self {
        self.table.borrow_mut().add_file(path, data);
        self
    }

    /// Adds an empty executable file (mode 0755) at `path`: where a
    /// program expects a program it starts (git looks for
    /// `git-remote-https` in its exec path before it runs it). The entry
    /// isn't the binary: what an `execve` of it runs is the exec
    /// handler's decision (`sys::spawn`).
    pub fn program(&self, path: &'static str) -> &Self {
        self.executable(path, b"")
    }

    /// As [`file`](Self::file), with mode 0755 (a script, a binary from a
    /// package: programs check the bit before they run it).
    pub fn executable(&self, path: &'static str, data: &'static [u8]) -> &Self {
        let mut t = self.table.borrow_mut();
        t.add_file(path, data);
        let idx = t.lookup(path.as_bytes()).expect("just added");
        t.file_mut(idx).exec = true;
        drop(t);
        self
    }

    /// Adds an empty directory at `path` (absolute within this file
    /// system), and missing parents: for programs that write into a
    /// directory they expect to exist (creating a file under a missing
    /// directory is `ENOENT`, as on Linux).
    pub fn dir(&self, path: &'static str) -> &Self {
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
    pub fn symlink(&self, path: &'static str, target: &'static str) -> &Self {
        assert!(path.starts_with('/'), "link path must be absolute: {path}");
        let mut t = self.table.borrow_mut();
        let p = Path::parse(path.as_bytes()).expect("Ram::symlink: path too long");
        t.make_parents(&p).expect("Ram::symlink: a parent is a file");
        t.symlink(path.as_bytes(), target.as_bytes()).expect("Ram::symlink: path exists");
        drop(t);
        self
    }

    /// The entries, for custom handlers that need more than [`FileSystem`].
    pub fn table(&self) -> core::cell::RefMut<'_, Table> {
        self.table.borrow_mut()
    }

    fn stat_entry(&self, index: usize, file: &File) -> Stat {
        // Linux reports directories as 4096 bytes on ext4.
        let size = match file.link {
            Some(target) => target.len(),
            None if file.is_dir() => 4096,
            None => file.len(),
        };
        let t = file.mtime as i64;
        Stat {
            dev: self.dev,
            ino: index as u64 + 10,
            mode: match file.link {
                Some(_) => S_IFLNK | 0o777,
                None if file.is_dir() => S_IFDIR | 0o755,
                None if file.exec => S_IFREG | 0o755,
                None => S_IFREG | 0o644,
            },
            // 0 once unlinked (still open). Shortcut: directories say 2,
            // without counting subdirectories.
            nlink: if file.is_dir() { 2 * file.is_linked() as u32 } else { file.is_linked() as u32 },
            size: size as i64,
            blksize: 4096,
            blocks: size.div_ceil(512) as i64,
            atime: t,
            mtime: t,
            ctime: t,
            ..Stat::default()
        }
    }
}

impl FileSystem for Ram {
    fn kind(&self) -> super::Kind {
        super::Kind::Fixed // the harness's files, or a run's own
    }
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
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        let t = self.table.borrow();
        let f = t.file(node);
        (!f.is_dir()).then(|| f.data())
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.table.borrow_mut().mkdir(path)
    }
    fn as_root(&'static self) -> Option<&'static Ram> {
        Some(if self.base.is_some() { self } else { self.view() })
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
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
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
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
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

    /// A write failed. One that hit a kernel limit (out of RAM) isn't the
    /// program's: its run is aborted ([`Program::abort`](purebin::Program::abort)).
    fn limit_error(&self, ctx: &mut Ctx, e: Errno) -> Errno {
        if let Some(why) = self.fs.take_limit() {
            ctx.program().abort(why);
        }
        e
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
        r.map_err(|e| self.limit_error(ctx, e))?;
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
        r.map_err(|e| self.limit_error(ctx, e))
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
            Some((entry as u64 + 10, dtype, name, next))
        })
    }

    /// Embedded contents not written yet: a later write copies the file to
    /// RAM, leaving these bytes (and a mapping of them) unchanged.
    fn fixed_contents(&self) -> Option<&'static [u8]> {
        self.fs.table.borrow().file(self.file).embedded()
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.table.borrow().file(self.file).path().to_vec())
    }
}
