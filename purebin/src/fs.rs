//! In-memory files and the file descriptor table.
//!
//! Files live in kernel RAM. `k.file(path, data)` adds one whose initial
//! contents are compiled into the kernel; it is copied into RAM on its first
//! write (the embedded bytes never change). Programs can also create, write,
//! truncate, rename and unlink files. An unlinked file stays usable through
//! descriptors that are still open, as on Linux.
//!
//! Directories are entries in the same table (`File::is_dir`). `/` always
//! exists; `k.file` and creating a file or directory create any missing
//! parent directories (Linux would say `ENOENT`), so `/tmp/x` works without
//! a `mkdir /tmp`. A directory opens like a file (read-only); the
//! descriptor's offset is then the position in its listing
//! ([`read_dir`](FileSystem::read_dir)). Relative paths are relative to `/`.
//! fd 0 reads from `k.stdin(data)` (empty by default), fd 1 and 2 write to
//! stdout and stderr.
//!
//! Shortcuts: memory is never freed (a growing file leaves its old buffer
//! behind, and an unlinked file's data stays allocated); every file is mode
//! 0644, every directory 0755, all owned by root; directories can't be
//! renamed.

use crate::mmu;
use crate::syscall::Errno;

pub const MAX_FILES: usize = 128;
pub const MAX_FDS: usize = 64;
/// Longest path, after normalization, without the leading `/`.
pub const MAX_PATH: usize = 255;

/// A normalized path: no leading `/`, no `.` segments or repeated slashes,
/// `..` resolved. `/data/x.txt` and `data//./x.txt` are both `data/x.txt`.
#[derive(Clone, Copy)]
pub struct Path {
    buf: [u8; MAX_PATH],
    len: usize,
}

impl Path {
    pub fn parse(path: &[u8]) -> Result<Path, Errno> {
        let mut p = Path { buf: [0; MAX_PATH], len: 0 };
        for seg in path.split(|&b| b == b'/') {
            match seg {
                b"" | b"." => {}
                b".." => p.len = p.as_bytes().iter().rposition(|&b| b == b'/').unwrap_or(0),
                _ => {
                    let sep = if p.len > 0 { 1 } else { 0 };
                    if p.len + sep + seg.len() > MAX_PATH {
                        return Err(Errno::ENAMETOOLONG);
                    }
                    if sep == 1 {
                        p.buf[p.len] = b'/';
                    }
                    p.buf[p.len + sep..p.len + sep + seg.len()].copy_from_slice(seg);
                    p.len += sep + seg.len();
                }
            }
        }
        Ok(p)
    }

    /// The normalized path without the leading `/` (empty for `/` itself).
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// System locations a Linux program may look in, which exist here only if
/// the kernel adds files there (`k.file`).
const SYSTEM_DIRS: [&[u8]; 6] = [b"proc/", b"sys/", b"dev/", b"etc/", b"run/", b"var/"];
const MAX_MISSING: usize = 8;
const MISSING_LEN: usize = 64;

/// Missing system paths that lookups asked for, for the exit summary.
struct Missing {
    paths: [([u8; MISSING_LEN], usize); MAX_MISSING],
    count: usize,
}
static mut MISSING: Missing = Missing { paths: [([0; MISSING_LEN], 0); MAX_MISSING], count: 0 };

#[allow(static_mut_refs)]
fn missing() -> &'static mut Missing {
    // Single core; only the kernel touches it.
    unsafe { &mut MISSING }
}

/// Remembers a lookup of a missing path under a system directory (`/proc`,
/// `/etc`, ...): often a sign the program needs a file the kernel doesn't
/// provide, even when it handles the `ENOENT` itself.
fn note_if_system_path(p: &[u8]) {
    if !SYSTEM_DIRS.iter().any(|d| p.starts_with(d)) {
        return;
    }
    let m = missing();
    let n = p.len().min(MISSING_LEN);
    if m.paths[..m.count].iter().any(|(b, len)| &b[..*len] == &p[..n]) || m.count == MAX_MISSING {
        return;
    }
    m.paths[m.count].0[..n].copy_from_slice(&p[..n]);
    m.paths[m.count].1 = n;
    m.count += 1;
}

/// Missing system paths the program looked up (normalized, without the
/// leading `/`, at most 64 bytes each), in the order first asked for.
pub fn missing_system_paths() -> impl Iterator<Item = &'static [u8]> {
    let m = missing();
    m.paths[..m.count].iter().map(|(b, len)| &b[..*len])
}

/// True if `path` ends with `/` (or `/.`), i.e. must name a directory:
/// looking up a file that way fails with `ENOTDIR`, and creating a file that
/// way fails with `EISDIR`, as on Linux.
fn names_directory(path: &[u8]) -> bool {
    path.len() > 1 && (path.ends_with(b"/") || path.ends_with(b"/."))
}

#[derive(Clone, Copy)]
enum Data {
    /// Compiled into the kernel; copied to RAM on the first write.
    Embedded(&'static [u8]),
    /// `cap` bytes of RAM at `addr`, the first `len` in use.
    Ram { addr: usize, len: usize, cap: usize },
}

/// A file (see the [module docs](self)).
#[derive(Clone, Copy)]
pub struct File {
    path: Path,
    data: Data,
    /// False once unlinked; the slot is freed when the last descriptor closes.
    linked: bool,
    open: u32,
    dir: bool,
    /// Last modification, in seconds since the Unix epoch.
    pub mtime: u64,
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

    /// False once unlinked (the file lives on while descriptors are open).
    pub fn is_linked(&self) -> bool {
        self.linked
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
        self.linked && !p.is_empty() && parent == dir
    }

    /// The last path component (the name in its directory).
    pub fn name(&self) -> &[u8] {
        let p = self.path();
        p.iter().rposition(|&b| b == b'/').map_or(p, |i| &p[i + 1..])
    }
}

/// How a file descriptor may be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
    /// Every write goes to the end of the file (`O_APPEND`).
    pub append: bool,
}

impl Access {
    pub const READ: Access = Access { read: true, write: false, append: false };
}

/// What an open file descriptor refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fd {
    /// Reads from the kernel's stdin bytes.
    Stdin { pos: usize },
    /// Writes to the UART (QEMU stdout).
    Stdout,
    /// Writes to the host's stderr.
    Stderr,
    /// An open file or directory (index into the file table), its offset
    /// (for a directory: the position in its listing) and access mode.
    File { file: usize, pos: usize, access: Access },
    /// An `eventfd` counter (see [`sys::poll`](crate::sys::poll)).
    EventFd { count: u64 },
    /// An epoll instance: index into the table in [`sys::poll`](crate::sys::poll).
    Epoll { id: usize },
}

/// Wait key for "some descriptor may have become ready": epoll waiters block
/// on it, and writes to an eventfd wake it (see [`thread::wake`](crate::thread::wake)).
pub fn ready_key() -> u64 {
    static READY: u8 = 0;
    &raw const READY as u64
}

pub struct FileSystem {
    files: [Option<File>; MAX_FILES],
    fds: [Option<Fd>; MAX_FDS],
    stdin: &'static [u8],
    /// Set when an operation failed because of a kernel limit rather than
    /// something the program did; see [`take_limit`](Self::take_limit).
    limit: Option<&'static str>,
}

/// Current wall-clock time in seconds (see [`sys::time`](crate::sys::time)).
fn now() -> u64 {
    crate::sys::time::BOOT_EPOCH + crate::sys::time::uptime_ns() / 1_000_000_000
}

impl FileSystem {
    pub(crate) const fn new() -> Self {
        let mut fds = [None; MAX_FDS];
        fds[0] = Some(Fd::Stdin { pos: 0 });
        fds[1] = Some(Fd::Stdout);
        fds[2] = Some(Fd::Stderr);
        let mut files = [None; MAX_FILES];
        // The root directory, `/` (empty normalized path).
        files[0] = Some(File {
            path: Path { buf: [0; MAX_PATH], len: 0 },
            data: Data::Ram { addr: 0, len: 0, cap: 0 },
            linked: true,
            open: 0,
            dir: true,
            mtime: crate::sys::time::BOOT_EPOCH,
        });
        FileSystem { files, fds, stdin: &[], limit: None }
    }

    pub(crate) fn add_file(&mut self, path: &'static str, data: &'static [u8]) {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        let idx = self.create(path.as_bytes()).expect("k.file: path too long, under a file, or too many files");
        let f = self.file_mut(idx);
        f.data = Data::Embedded(data);
        f.mtime = crate::sys::time::BOOT_EPOCH;
    }

    pub(crate) fn set_stdin(&mut self, data: &'static [u8]) {
        self.stdin = data;
    }

    /// Why the last failed operation failed, if it was a kernel limit (file
    /// table full, out of RAM). Clears it. Handlers report it as UNSUPPORTED.
    pub fn take_limit(&mut self) -> Option<&'static str> {
        self.limit.take()
    }

    fn hit_limit(&mut self, why: &'static str) -> Errno {
        self.limit = Some(why);
        Errno::ENOSPC
    }

    fn find(&self, p: &[u8]) -> Option<usize> {
        self.files.iter().position(|f| f.as_ref().is_some_and(|f| f.linked && f.path() == p))
    }

    /// Index of the file or directory at `path` (absolute, or relative to
    /// `/`); `ENOENT` if there is none, `ENOTDIR` if a parent is a file.
    pub fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        let Some(found) = self.find(p.as_bytes()) else {
            note_if_system_path(p.as_bytes());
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
        self.add_entry(p, false)
    }

    /// Creates a directory at `path` (`EEXIST` if anything is there), and any
    /// missing parent directories.
    pub fn mkdir(&mut self, path: &[u8]) -> Result<usize, Errno> {
        let p = Path::parse(path)?;
        if self.find(p.as_bytes()).is_some() {
            return Err(Errno::EEXIST);
        }
        self.add_entry(p, true)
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
                    self.add_entry(Path::parse(&bytes[..i])?, true)?;
                }
            }
        }
        Ok(())
    }

    /// Adds an entry at `p` after making sure its parent directories exist.
    fn add_entry(&mut self, p: Path, dir: bool) -> Result<usize, Errno> {
        self.make_parents(&p)?;
        let Some(slot) = self.files.iter().position(|f| f.is_none()) else {
            return Err(self.hit_limit("the file table is full (MAX_FILES in purebin/src/fs.rs)"));
        };
        let data = Data::Ram { addr: 0, len: 0, cap: 0 };
        self.files[slot] = Some(File { path: p, data, linked: true, open: 0, dir, mtime: now() });
        Ok(slot)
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
        (pos - 2..MAX_FILES)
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
        let f = self.file_mut(idx);
        f.linked = false;
        if f.open == 0 {
            self.files[idx] = None;
        }
    }

    /// The file with index `idx` (from [`lookup`](Self::lookup) or an `Fd::File`).
    pub fn file(&self, idx: usize) -> &File {
        self.files[idx].as_ref().expect("bad file index")
    }

    fn file_mut(&mut self, idx: usize) -> &mut File {
        self.files[idx].as_mut().expect("bad file index")
    }

    /// Opens file `idx` at the lowest free descriptor number, like Linux.
    pub fn open(&mut self, idx: usize, access: Access) -> Result<u64, Errno> {
        let fd = self.alloc(Fd::File { file: idx, pos: 0, access })?;
        Ok(fd)
    }

    /// Installs `fd` at the lowest free descriptor number.
    pub fn alloc(&mut self, fd: Fd) -> Result<u64, Errno> {
        let n = self.fds.iter().position(|f| f.is_none()).ok_or(Errno::EMFILE)?;
        if let Fd::File { file, .. } = fd {
            self.file_mut(file).open += 1;
        }
        self.fds[n] = Some(fd);
        Ok(n as u64)
    }

    /// The open descriptor `fd`, or `EBADF`.
    pub fn get(&mut self, fd: u64) -> Result<&mut Fd, Errno> {
        self.fds.get_mut(fd as usize).and_then(|f| f.as_mut()).ok_or(Errno::EBADF)
    }

    pub fn close(&mut self, fd: u64) -> Result<(), Errno> {
        let old = *self.get(fd)?;
        self.fds[fd as usize] = None;
        if let Fd::File { file, .. } = old {
            let f = self.file_mut(file);
            f.open -= 1;
            if !f.linked && f.open == 0 {
                self.files[file] = None;
            }
        }
        Ok(())
    }

    /// Reads from the current offset and advances it.
    pub fn read(&mut self, fd: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let stdin = self.stdin;
        let fd_entry = *self.get(fd)?;
        match fd_entry {
            Fd::Stdin { pos } => {
                let n = copy_at(stdin, pos, buf);
                *self.get(fd)? = Fd::Stdin { pos: pos + n };
                Ok(n)
            }
            Fd::File { file, .. } if self.file(file).dir => Err(Errno::EISDIR),
            Fd::File { file, pos, access } if access.read => {
                let n = copy_at(self.file(file).data(), pos, buf);
                *self.get(fd)? = Fd::File { file, pos: pos + n, access };
                Ok(n)
            }
            // Shortcut: always non-blocking (`EFD_NONBLOCK` is required at creation).
            Fd::EventFd { count } => {
                if buf.len() < 8 {
                    return Err(Errno::EINVAL);
                }
                if count == 0 {
                    return Err(Errno::EAGAIN);
                }
                buf[..8].copy_from_slice(&count.to_le_bytes());
                *self.get(fd)? = Fd::EventFd { count: 0 };
                Ok(8)
            }
            _ => Err(Errno::EBADF),
        }
    }

    /// Writes at the current offset (or the end, for `O_APPEND`) and advances it.
    pub fn write(&mut self, fd: u64, bytes: &[u8]) -> Result<usize, Errno> {
        match *self.get(fd)? {
            Fd::Stdout => crate::uart::write_bytes(bytes),
            Fd::Stderr => crate::console::write_stderr(bytes),
            Fd::File { file, pos, access } if access.write => {
                let at = if access.append { self.file(file).len() } else { pos };
                self.write_at(file, at, bytes)?;
                *self.get(fd)? = Fd::File { file, pos: at + bytes.len(), access };
            }
            Fd::EventFd { count } => {
                let add = u64::from_le_bytes(bytes.get(..8).ok_or(Errno::EINVAL)?.try_into().unwrap());
                if add == u64::MAX {
                    return Err(Errno::EINVAL);
                }
                // Shortcut: a counter that would overflow saturates instead of blocking.
                *self.get(fd)? = Fd::EventFd { count: count.saturating_add(add).min(u64::MAX - 1) };
                crate::thread::wake(ready_key(), usize::MAX);
                return Ok(8);
            }
            _ => return Err(Errno::EBADF),
        }
        Ok(bytes.len())
    }

    /// Reads at `offset` without moving the descriptor's offset.
    pub fn pread(&mut self, fd: u64, buf: &mut [u8], offset: usize) -> Result<usize, Errno> {
        let fd_entry = *self.get(fd)?;
        match fd_entry {
            Fd::File { file, .. } if self.file(file).dir => Err(Errno::EISDIR),
            Fd::File { file, access, .. } if access.read => Ok(copy_at(self.file(file).data(), offset, buf)),
            Fd::File { .. } => Err(Errno::EBADF),
            _ => Err(Errno::ESPIPE),
        }
    }

    /// Writes at `offset` without moving the descriptor's offset.
    pub fn pwrite(&mut self, fd: u64, bytes: &[u8], offset: usize) -> Result<usize, Errno> {
        match *self.get(fd)? {
            Fd::File { file, access, .. } if access.write => {
                // Linux appends even with an offset on an O_APPEND descriptor.
                let at = if access.append { self.file(file).len() } else { offset };
                self.write_at(file, at, bytes)?;
                Ok(bytes.len())
            }
            Fd::File { .. } => Err(Errno::EBADF),
            _ => Err(Errno::ESPIPE),
        }
    }

    /// Size of what a readable or seekable descriptor refers to; `ESPIPE`
    /// for stdout/stderr.
    pub fn size(&mut self, fd: u64) -> Result<usize, Errno> {
        let stdin = self.stdin.len();
        match *self.get(fd)? {
            Fd::Stdin { .. } => Ok(stdin),
            Fd::File { file, .. } => Ok(self.file(file).len()),
            _ => Err(Errno::ESPIPE),
        }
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
        self.file_mut(idx).path = target;
        Ok(())
    }

    /// Writes `bytes` at `offset` in file `idx`, growing it (with zeros in
    /// any gap) as needed.
    fn write_at(&mut self, idx: usize, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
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
        let targets = [len.max(old_cap * 2).max(4096), len.max(4096)];
        // The newest allocation can grow in place: no copy, nothing wasted.
        if let Data::Ram { addr, len: cur, cap } = data
            && cap > 0
        {
            for t in targets {
                if mmu::extend_contiguous(addr, cap, t) {
                    return Ok((addr, cur, mmu::align_up(t, mmu::PAGE_SIZE)));
                }
            }
        }
        // Otherwise copy to a new buffer; the old one is never freed.
        for t in targets {
            if let Some(addr) = mmu::alloc_contiguous(t) {
                let keep = old.len().min(len);
                unsafe { core::ptr::copy_nonoverlapping(old.as_ptr(), addr as *mut u8, keep) };
                return Ok((addr, keep, mmu::align_up(t, mmu::PAGE_SIZE)));
            }
        }
        Err(self.hit_limit("out of RAM for file contents (128 MiB in total)"))
    }
}

/// Copies `data[pos..]` into `buf`; returns the number of bytes copied.
pub fn copy_at(data: &[u8], pos: usize, buf: &mut [u8]) -> usize {
    let avail = data.get(pos..).unwrap_or(&[]);
    let n = avail.len().min(buf.len());
    buf[..n].copy_from_slice(&avail[..n]);
    n
}
