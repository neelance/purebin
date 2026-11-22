//! Files by path: open, create, stat, truncate, rename, unlink, and
//! directories: mkdir, rmdir, listing (see [`fs`](crate::fs) for how files
//! are stored).
//!
//! ```ignore
//! let fds = sys::fd::Fds::new();
//! let files = sys::fs::Files::new(fds);
//! k.syscall(nr::OPENAT, files.openat());
//! k.syscall(nr::READ, fds.read());      // reading an open file is a descriptor call
//! ```
//!
//! A file opened here is a [`RamFile`] in the descriptor table: reading,
//! writing, `fstat`, `getdents64` and so on go through
//! [`sys::fd`](crate::sys::fd)'s handlers.
//!
//! Shortcuts: creating a file or directory creates missing parent
//! directories, relative paths resolve against `/`, paths relative to a
//! directory fd and renaming a directory are UNSUPPORTED.

use alloc::boxed::Box;
use alloc::rc::Rc;
use core::cell::Cell;

use crate::args::{FdNum, UserPtr};
use crate::fs::{Access, File, FileSystem};
use crate::handler;
use crate::sys::fd::{O_ACCMODE, O_APPEND, O_CLOEXEC, OpenFile, S_IFDIR, S_IFREG, Stat, seek_to};
use crate::sys::fd::Fds;
use crate::syscall::{Ctx, Errno, HandlerFn};

const AT_EMPTY_PATH: u32 = 0x1000;
const AT_REMOVEDIR: u32 = 0x200;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const O_DIRECTORY: u32 = 0o40000; // AArch64 value
const PATH_MAX: usize = 4096;

/// Turns a file system error into the handler's error, reporting it as
/// UNSUPPORTED when it came from a kernel limit (file table full, out of RAM).
pub fn fs_error(ctx: &mut Ctx, e: Errno) -> Errno {
    match ctx.fs().take_limit() {
        Some(why) => ctx.unsupported(e, format_args!("{why}")),
        None => e,
    }
}

/// The file table (`k.file` adds to it).
fn table() -> &'static mut FileSystem {
    &mut crate::kernel::get().fs
}

/// The path syscalls, bound to the descriptor table that files are opened
/// into (see the [module docs](self)).
pub struct Files {
    fds: &'static Fds,
}

impl Files {
    /// Path syscalls over the in-memory files (`k.file`); `openat` puts
    /// what it opens into `fds`. Lives for the rest of the run.
    pub fn new(fds: &'static Fds) -> &'static Files {
        Box::leak(Box::new(Files { fds }))
    }
}

// The bound handlers, one per syscall; see `handlers` for what each does.
#[allow(missing_docs)]
impl Files {
    pub fn openat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::openat(self, ctx, args) }
    pub fn newfstatat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::newfstatat(self, ctx, args) }
    pub fn faccessat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::faccessat(self, ctx, args) }
    pub fn truncate(&'static self) -> impl HandlerFn { move |ctx, args| handlers::truncate(self, ctx, args) }
    pub fn unlinkat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::unlinkat(self, ctx, args) }
    pub fn mkdirat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::mkdirat(self, ctx, args) }
    pub fn renameat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::renameat(self, ctx, args) }
    pub fn fchownat_fchmodat_ignore(&'static self) -> impl HandlerFn { move |ctx, args| handlers::fchownat_fchmodat_ignore(self, ctx, args) }
}

/// Reads the path argument. Only absolute paths and paths relative to the
/// current directory (`/`) are supported.
fn path_arg(ctx: &mut Ctx, dirfd: FdNum, path: UserPtr<u8>) -> Result<&'static [u8], Errno> {
    let p = path.cstr(ctx, PATH_MAX)?;
    if p.is_empty() {
        return Err(Errno::ENOENT);
    }
    if !p.starts_with(b"/") && dirfd != FdNum::AT_FDCWD {
        return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("paths relative to a directory fd")));
    }
    Ok(p)
}

/// Resolves `dirfd` + `path` to an existing file.
fn lookup(ctx: &mut Ctx, dirfd: FdNum, path: UserPtr<u8>) -> Result<usize, Errno> {
    let p = path_arg(ctx, dirfd, path)?;
    ctx.fs().lookup(p)
}

handler! {
    /// `getcwd(buf, size)`: the current directory is always `/`. Returns the
    /// length including the NUL, like the raw Linux syscall. Needs no files.
    pub fn getcwd(ctx, buf: UserPtr<[u8; 2]>, size: usize) -> SysResult {
        if size < 2 {
            return Err(Errno::ERANGE);
        }
        buf.write(ctx, *b"/\0")?;
        Ok(2)
    }
}

/// The handlers behind [`Files`]' methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `openat(dirfd, path, flags, mode)`: opens or creates a file, or
        /// opens a directory (read-only; list it with `getdents64`).
        /// Supports `O_RDONLY`/`O_WRONLY`/`O_RDWR`, `O_CREAT`, `O_EXCL`,
        /// `O_TRUNC`, `O_APPEND`, `O_DIRECTORY` and `O_CLOEXEC`; other flags
        /// (`O_NOFOLLOW`, ...) are accepted and ignored. `mode` is ignored
        /// (every file is 0644).
        pub fn openat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
            let p = path_arg(ctx, dirfd, path)?;
            let access = match flags & O_ACCMODE {
                0 => Access::READ,
                1 => Access { read: false, write: true, append: flags & O_APPEND != 0 },
                2 => Access { read: true, write: true, append: flags & O_APPEND != 0 },
                _ => return Err(Errno::EINVAL),
            };
            let file = match ctx.fs().lookup(p) {
                Ok(_) if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL => return Err(Errno::EEXIST),
                Ok(file) => file,
                Err(Errno::ENOENT) if flags & O_CREAT != 0 => ctx.fs().create(p).map_err(|e| fs_error(ctx, e))?,
                Err(e) => return Err(e),
            };
            let is_dir = ctx.fs().file(file).is_dir();
            if flags & O_DIRECTORY != 0 && !is_dir {
                return Err(Errno::ENOTDIR);
            }
            if is_dir && (access.write || flags & O_CREAT != 0) {
                return Err(Errno::EISDIR);
            }
            if flags & O_TRUNC != 0 && access.write {
                ctx.fs().truncate(file, 0).map_err(|e| fs_error(ctx, e))?;
            }
            this.fds.install(Rc::new(RamFile::open(file, access)), flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `newfstatat(dirfd, path, statbuf, flags)`, including
        /// `AT_EMPTY_PATH` (stat of `dirfd` itself).
        pub fn newfstatat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<Stat>, flags: u32) -> SysResult {
            let st = if flags & AT_EMPTY_PATH != 0 && path.cstr(ctx, PATH_MAX)?.is_empty() {
                this.fds.get(dirfd.raw())?.stat()
            } else {
                let file = lookup(ctx, dirfd, path)?;
                stat_file(file, ctx.fs().file(file))
            };
            buf.write(ctx, st)?;
            Ok(0)
        }
    }

    handler! {
        /// `faccessat(dirfd, path, mode)` and `faccessat2(dirfd, path, mode,
        /// flags)`: existing files are readable and writable (mode 0644, and
        /// the program runs as root); executing is `EACCES`; missing files
        /// are `ENOENT`.
        pub fn faccessat(_this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, mode: u32) -> SysResult {
            const X_OK: u32 = 1;
            lookup(ctx, dirfd, path)?;
            if mode & X_OK != 0 { Err(Errno::EACCES) } else { Ok(0) }
        }
    }

    handler! {
        /// `truncate(path, length)`
        pub fn truncate(_this: &Files, ctx, path: UserPtr<u8>, length: i64) -> SysResult {
            if length < 0 {
                return Err(Errno::EINVAL);
            }
            let file = lookup(ctx, FdNum::AT_FDCWD, path)?;
            ctx.fs().truncate(file, length as usize).map_err(|e| fs_error(ctx, e))?;
            Ok(0)
        }
    }

    handler! {
        /// `unlinkat(dirfd, path, flags)`: removes a file (open descriptors
        /// keep working until closed), or with `AT_REMOVEDIR` an empty
        /// directory.
        pub fn unlinkat(_this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
            let p = path_arg(ctx, dirfd, path)?;
            if flags & AT_REMOVEDIR != 0 {
                ctx.fs().rmdir(p)?;
            } else {
                ctx.fs().unlink(p)?;
            }
            Ok(0)
        }
    }

    handler! {
        /// `mkdirat(dirfd, path, mode)`: creates a directory, and (shortcut)
        /// any missing parents, where Linux says `ENOENT`. `EEXIST` if
        /// anything is at `path`. `mode` is ignored (every directory is 0755).
        pub fn mkdirat(_this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            let p = path_arg(ctx, dirfd, path)?;
            ctx.fs().mkdir(p).map_err(|e| fs_error(ctx, e))?;
            Ok(0)
        }
    }

    handler! {
        /// `renameat(olddirfd, oldpath, newdirfd, newpath)` and
        /// `renameat2(..., flags)`: renames a file, replacing any file at the
        /// new path. `RENAME_NOREPLACE` is honored; `RENAME_EXCHANGE` and
        /// renaming a directory are UNSUPPORTED.
        pub fn renameat(_this: &Files, ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>, flags: u32) -> SysResult {
            const RENAME_NOREPLACE: u32 = 1;
            // Plain renameat has only four arguments; whatever is in x4 isn't flags.
            let flags = if ctx.nr == crate::nr::RENAMEAT2 { flags } else { 0 };
            if flags & !RENAME_NOREPLACE != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("rename flags {flags:#x}")));
            }
            let from = path_arg(ctx, olddirfd, oldpath)?;
            let to = path_arg(ctx, newdirfd, newpath)?;
            if flags & RENAME_NOREPLACE != 0 && ctx.fs().lookup(to).is_ok() {
                return Err(Errno::EEXIST);
            }
            if let Ok(f) = ctx.fs().lookup(from)
                && ctx.fs().file(f).is_dir()
            {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("renaming a directory")));
            }
            ctx.fs().rename(from, to)?;
            Ok(0)
        }
    }

    handler! {
        /// `fchownat(dirfd, path, ...)` and `fchmodat(dirfd, path, ...)`:
        /// checks that the file exists and does nothing. Shortcut: every file
        /// is owned by root with mode 0644.
        pub fn fchownat_fchmodat_ignore(_this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            lookup(ctx, dirfd, path)?;
            Ok(0)
        }
    }
}

fn stat_file(index: usize, file: &File) -> Stat {
    // Linux reports directories as 4096 bytes on ext4.
    let size = if file.is_dir() { 4096 } else { file.len() };
    let t = file.mtime as i64;
    Stat {
        dev: 1,
        ino: index as u64 + 10,
        mode: if file.is_dir() { S_IFDIR | 0o755 } else { S_IFREG | 0o644 },
        // 0 once unlinked (still open). Shortcut: directories say 2, without
        // counting subdirectories.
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

/// An open in-memory file or directory: the file table entry, the offset
/// (for a directory: the position in its listing) and the access mode.
/// The entry stays alive while open, even after an unlink.
pub struct RamFile {
    file: usize,
    pos: Cell<usize>,
    access: Cell<Access>,
}

impl RamFile {
    /// Opens file table entry `file` (from [`FileSystem::lookup`]).
    pub fn open(file: usize, access: Access) -> RamFile {
        table().open_ref(file);
        RamFile { file, pos: Cell::new(0), access: Cell::new(access) }
    }
}

impl Drop for RamFile {
    fn drop(&mut self) {
        table().close_ref(self.file);
    }
}

impl OpenFile for RamFile {
    fn read(&self, _ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        if !self.access.get().read {
            return Err(Errno::EBADF);
        }
        let n = table().read_at(self.file, self.pos.get(), buf)?;
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn write(&self, ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> {
        let access = self.access.get();
        if !access.write {
            return Err(Errno::EBADF);
        }
        let at = if access.append { table().file(self.file).len() } else { self.pos.get() };
        table().write_at(self.file, at, buf).map_err(|e| fs_error(ctx, e))?;
        self.pos.set(at + buf.len());
        Ok(buf.len())
    }

    fn read_at(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        if !self.access.get().read {
            return Err(Errno::EBADF);
        }
        table().read_at(self.file, off, buf)
    }

    fn write_at(&self, ctx: &mut Ctx, buf: &[u8], off: usize) -> Result<usize, Errno> {
        let access = self.access.get();
        if !access.write {
            return Err(Errno::EBADF);
        }
        // Linux appends even with an offset on an O_APPEND descriptor.
        let at = if access.append { table().file(self.file).len() } else { off };
        table().write_at(self.file, at, buf).map_err(|e| fs_error(ctx, e))?;
        Ok(buf.len())
    }

    fn seek(&self, off: i64, whence: u32) -> Result<u64, Errno> {
        let new = seek_to(self.pos.get(), table().file(self.file).len(), off, whence)?;
        self.pos.set(new);
        Ok(new as u64)
    }

    fn stat(&self) -> Stat {
        stat_file(self.file, table().file(self.file))
    }

    fn status_flags(&self) -> u32 {
        let a = self.access.get();
        let mode = match (a.read, a.write) {
            (true, false) => 0,
            (false, true) => 1,
            _ => 2,
        };
        mode | if a.append { O_APPEND } else { 0 }
    }

    fn set_append(&self, append: bool) {
        self.access.set(Access { append, ..self.access.get() });
    }

    fn truncate(&self, ctx: &mut Ctx, len: usize) -> Result<(), Errno> {
        if !self.access.get().write {
            return Err(Errno::EINVAL);
        }
        table().truncate(self.file, len).map_err(|e| fs_error(ctx, e))
    }

    /// Records start with `.` and `..`, then entries in creation order.
    fn getdents(&self, _ctx: &mut Ctx, out: &mut [u8]) -> Result<usize, Errno> {
        const DT_DIR: u8 = 4;
        const DT_REG: u8 = 8;
        let fs = table();
        let dir = self.file;
        if !fs.file(dir).is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let (mut pos, mut n) = (self.pos.get(), 0);
        while let Some((entry, next)) = fs.read_dir(dir, pos) {
            let f = fs.file(entry);
            let name: &[u8] = match pos {
                0 => b".",
                1 => b"..",
                _ => f.name(),
            };
            // ino, off, reclen, type, name, NUL; padded to 8 bytes.
            let reclen = (8 + 8 + 2 + 1 + name.len() + 1).next_multiple_of(8);
            if n + reclen > out.len() {
                break;
            }
            let rec = &mut out[n..n + reclen];
            rec.fill(0);
            rec[0..8].copy_from_slice(&(entry as u64 + 10).to_le_bytes()); // as stat's ino
            rec[8..16].copy_from_slice(&(next as u64).to_le_bytes());
            rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
            rec[18] = if f.is_dir() { DT_DIR } else { DT_REG };
            rec[19..19 + name.len()].copy_from_slice(name);
            n += reclen;
            pos = next;
        }
        if n == 0 && fs.read_dir(dir, pos).is_some() {
            return Err(Errno::EINVAL); // buffer too small for the next record
        }
        self.pos.set(pos);
        Ok(n)
    }

    fn path(&self) -> Option<&'static [u8]> {
        Some(table().file(self.file).path())
    }
}
