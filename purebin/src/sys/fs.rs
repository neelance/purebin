//! Files by path: open, create, stat, truncate, rename, unlink (see
//! [`fs`](crate::fs) for how files are stored).
//!
//! Shortcuts: there are no directories (any path can be created; opening a
//! directory or removing one is UNSUPPORTED), relative paths resolve against
//! `/`, and paths relative to a directory fd are UNSUPPORTED.

use crate::args::{FdNum, UserPtr};
use crate::fs::{Access, Fd, File};
use crate::handler;
use crate::syscall::{Ctx, Errno};

const AT_EMPTY_PATH: u32 = 0x1000;
const AT_REMOVEDIR: u32 = 0x200;
const O_ACCMODE: u32 = 3;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const O_APPEND: u32 = 0o2000;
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
    /// `openat(dirfd, path, flags, mode)`: opens or creates a file.
    /// Supports `O_RDONLY`/`O_WRONLY`/`O_RDWR`, `O_CREAT`, `O_EXCL`, `O_TRUNC`
    /// and `O_APPEND`; other flags (`O_CLOEXEC`, `O_NOFOLLOW`, ...) are
    /// accepted and ignored. `mode` is ignored (every file is 0644).
    pub fn openat(ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
        let p = path_arg(ctx, dirfd, path)?;
        if flags & O_DIRECTORY != 0 {
            return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("there are no directories")));
        }
        let access = match flags & O_ACCMODE {
            0 => Access::READ,
            1 => Access { read: false, write: true, append: flags & O_APPEND != 0 },
            2 => Access { read: true, write: true, append: flags & O_APPEND != 0 },
            _ => return Err(Errno::EINVAL),
        };
        let file = match ctx.fs().lookup(p) {
            Ok(_) if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL => return Err(Errno::EEXIST),
            Ok(file) => file,
            Err(Errno::ENOENT) if flags & O_CREAT != 0 => {
                ctx.fs().create(p).map_err(|e| fs_error(ctx, e))?
            }
            Err(e) => return Err(e),
        };
        if flags & O_TRUNC != 0 && access.write {
            ctx.fs().truncate(file, 0).map_err(|e| fs_error(ctx, e))?;
        }
        ctx.fs().open(file, access)
    }
}

/// Linux `struct stat` on AArch64 (asm-generic layout).
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub pad1: u64,
    pub size: i64,
    pub blksize: i32,
    pub pad2: i32,
    pub blocks: i64,
    pub atime: i64,
    pub atime_nsec: i64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub unused: [u32; 2],
}
const _: () = assert!(core::mem::size_of::<Stat>() == 128);

const S_IFREG: u32 = 0o100000;
const S_IFCHR: u32 = 0o020000;

fn stat_file(index: usize, file: &File) -> Stat {
    let size = file.len();
    let t = file.mtime as i64;
    Stat {
        dev: 1,
        ino: index as u64 + 10,
        mode: S_IFREG | 0o644,
        nlink: file.is_linked() as u32, // 0 once unlinked (still open)
        size: size as i64,
        blksize: 4096,
        blocks: size.div_ceil(512) as i64,
        atime: t,
        mtime: t,
        ctime: t,
        ..Stat::default()
    }
}

fn stat_fd(ctx: &mut Ctx, fd: u64) -> Result<Stat, Errno> {
    Ok(match *ctx.fs().get(fd)? {
        Fd::File { file, .. } => stat_file(file, ctx.fs().file(file)),
        // stdin/stdout/stderr look like a terminal device's character file.
        Fd::Stdin { .. } | Fd::Stdout | Fd::Stderr => Stat {
            dev: 1,
            ino: fd + 1,
            mode: S_IFCHR | 0o620,
            nlink: 1,
            rdev: 0x8800,
            blksize: 4096,
            ..Stat::default()
        },
        // Anonymous inodes: neither a file nor a terminal.
        Fd::EventFd { .. } | Fd::Epoll { .. } => Stat { dev: 2, ino: fd + 1, mode: 0o600, nlink: 1, blksize: 4096, ..Stat::default() },
    })
}

handler! {
    /// `fstat(fd, statbuf)`
    pub fn fstat(ctx, fd: FdNum, buf: UserPtr<Stat>) -> SysResult {
        let st = stat_fd(ctx, fd.raw())?;
        buf.write(ctx, st)?;
        Ok(0)
    }
}

handler! {
    /// `newfstatat(dirfd, path, statbuf, flags)`, including `AT_EMPTY_PATH`
    /// (stat of `dirfd` itself).
    pub fn newfstatat(ctx, dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<Stat>, flags: u32) -> SysResult {
        let st = if flags & AT_EMPTY_PATH != 0 && path.cstr(ctx, PATH_MAX)?.is_empty() {
            stat_fd(ctx, dirfd.raw())?
        } else {
            let file = lookup(ctx, dirfd, path)?;
            stat_file(file, ctx.fs().file(file))
        };
        buf.write(ctx, st)?;
        Ok(0)
    }
}

handler! {
    /// `getcwd(buf, size)`: the current directory is always `/`. Returns the
    /// length including the NUL, like the raw Linux syscall.
    pub fn getcwd(ctx, buf: UserPtr<[u8; 2]>, size: usize) -> SysResult {
        if size < 2 {
            return Err(Errno::ERANGE);
        }
        buf.write(ctx, *b"/\0")?;
        Ok(2)
    }
}

handler! {
    /// `faccessat(dirfd, path, mode)` and `faccessat2(dirfd, path, mode, flags)`:
    /// existing files are readable and writable (mode 0644, and the program
    /// runs as root); executing is `EACCES`; missing files are `ENOENT`.
    pub fn faccessat(ctx, dirfd: FdNum, path: UserPtr<u8>, mode: u32) -> SysResult {
        const X_OK: u32 = 1;
        lookup(ctx, dirfd, path)?;
        if mode & X_OK != 0 { Err(Errno::EACCES) } else { Ok(0) }
    }
}

handler! {
    /// `ftruncate(fd, length)`: needs a descriptor open for writing.
    pub fn ftruncate(ctx, fd: FdNum, length: i64) -> SysResult {
        let Fd::File { file, access, .. } = *ctx.fs().get(fd.raw())? else {
            return Err(Errno::EINVAL);
        };
        if !access.write || length < 0 {
            return Err(Errno::EINVAL);
        }
        ctx.fs().truncate(file, length as usize).map_err(|e| fs_error(ctx, e))?;
        Ok(0)
    }
}

handler! {
    /// `truncate(path, length)`
    pub fn truncate(ctx, path: UserPtr<u8>, length: i64) -> SysResult {
        if length < 0 {
            return Err(Errno::EINVAL);
        }
        let file = lookup(ctx, FdNum::AT_FDCWD, path)?;
        ctx.fs().truncate(file, length as usize).map_err(|e| fs_error(ctx, e))?;
        Ok(0)
    }
}

handler! {
    /// `unlinkat(dirfd, path, flags)`: removes a file. Open descriptors keep
    /// working until closed. Removing a directory (`AT_REMOVEDIR`) is
    /// UNSUPPORTED.
    pub fn unlinkat(ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
        if flags & AT_REMOVEDIR != 0 {
            return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("there are no directories")));
        }
        let p = path_arg(ctx, dirfd, path)?;
        ctx.fs().unlink(p)?;
        Ok(0)
    }
}

handler! {
    /// `renameat(olddirfd, oldpath, newdirfd, newpath)` and
    /// `renameat2(..., flags)`: renames a file, replacing any file at the new
    /// path. `RENAME_NOREPLACE` is honored; `RENAME_EXCHANGE` is UNSUPPORTED.
    pub fn renameat(ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>, flags: u32) -> SysResult {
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
        ctx.fs().rename(from, to)?;
        Ok(0)
    }
}

handler! {
    /// `fsync(fd)`, `fdatasync(fd)`: files are in RAM, so there is nothing
    /// to flush; checks only that `fd` is open.
    pub fn fsync(ctx, fd: FdNum) -> SysResult {
        ctx.fs().get(fd.raw())?;
        Ok(0)
    }
}

handler! {
    /// `fchown(fd, owner, group)` and `fchmod(fd, mode)`: checks `fd` and does
    /// nothing. Shortcut: every file is owned by root with mode 0644.
    pub fn fchown_fchmod_ignore(ctx, fd: FdNum) -> SysResult {
        ctx.fs().get(fd.raw())?;
        Ok(0)
    }
}

handler! {
    /// `fchownat(dirfd, path, ...)` and `fchmodat(dirfd, path, ...)`: checks
    /// that the file exists and does nothing. Shortcut: every file is owned by
    /// root with mode 0644.
    pub fn fchownat_fchmodat_ignore(ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
        lookup(ctx, dirfd, path)?;
        Ok(0)
    }
}
