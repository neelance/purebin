//! Opening files and file metadata (see [`fs`](crate::fs)).
//!
//! Shortcuts: files are read-only, there are no directories, relative paths
//! resolve against `/`, and every file has the same timestamps (boot time).

use crate::fs::Fd;
use crate::syscall::{Ctx, Errno, SysResult};
use crate::sys::time::BOOT_EPOCH;

const AT_FDCWD: i32 = -100;
const AT_EMPTY_PATH: u64 = 0x1000;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_DIRECTORY: u64 = 0o40000; // AArch64 value
const PATH_MAX: usize = 4096;

/// Resolves `dirfd` + `path` to a file index. Only absolute paths and paths
/// relative to the current directory (`/`) are supported.
fn lookup(ctx: &mut Ctx, dirfd: u64, path: u64) -> Result<usize, Errno> {
    let path = ctx.user_cstr(path, PATH_MAX)?;
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    if !path.starts_with(b"/") && dirfd as i32 != AT_FDCWD {
        return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("paths relative to a directory fd")));
    }
    ctx.fs().lookup(path).ok_or(Errno::ENOENT)
}

/// `openat(dirfd, path, flags, mode)`: opens an in-memory file for reading.
/// Opening for writing or creating fails with `EROFS`.
pub fn openat(ctx: &mut Ctx, [dirfd, path, flags, ..]: [u64; 6]) -> SysResult {
    let found = lookup(ctx, dirfd, path);
    if flags & O_ACCMODE != 0 || (flags & O_CREAT != 0 && found.is_err()) {
        return Err(ctx.unsupported(Errno::EROFS, format_args!("files are read-only (flags {flags:#o})")));
    }
    let file = found?;
    if flags & O_DIRECTORY != 0 {
        return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("there are no directories")));
    }
    ctx.fs().alloc(Fd::File { file, pos: 0 })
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

fn stat_file(index: usize, size: usize) -> Stat {
    Stat {
        dev: 1,
        ino: index as u64 + 10,
        mode: S_IFREG | 0o444,
        nlink: 1,
        size: size as i64,
        blksize: 4096,
        blocks: size.div_ceil(512) as i64,
        atime: BOOT_EPOCH as i64,
        mtime: BOOT_EPOCH as i64,
        ctime: BOOT_EPOCH as i64,
        ..Stat::default()
    }
}

fn stat_fd(ctx: &mut Ctx, fd: u64) -> Result<Stat, Errno> {
    Ok(match *ctx.fs().get(fd)? {
        Fd::File { file, .. } => stat_file(file, ctx.fs().file(file).data.len()),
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
    })
}

/// `fstat(fd, statbuf)`
pub fn fstat(ctx: &mut Ctx, [fd, buf, ..]: [u64; 6]) -> SysResult {
    let st = stat_fd(ctx, fd)?;
    ctx.write_user(buf, st)?;
    Ok(0)
}

/// `newfstatat(dirfd, path, statbuf, flags)`, including `AT_EMPTY_PATH`
/// (stat of `dirfd` itself).
pub fn newfstatat(ctx: &mut Ctx, [dirfd, path, buf, flags, ..]: [u64; 6]) -> SysResult {
    let st = if flags & AT_EMPTY_PATH != 0 && ctx.user_cstr(path, PATH_MAX)?.is_empty() {
        stat_fd(ctx, dirfd)?
    } else {
        let file = lookup(ctx, dirfd, path)?;
        stat_file(file, ctx.fs().file(file).data.len())
    };
    ctx.write_user(buf, st)?;
    Ok(0)
}

/// `getcwd(buf, size)`: the current directory is always `/`. Returns the
/// length including the NUL, like the raw Linux syscall.
pub fn getcwd(ctx: &mut Ctx, [buf, size, ..]: [u64; 6]) -> SysResult {
    if size < 2 {
        return Err(Errno::ERANGE);
    }
    ctx.write_user(buf, *b"/\0")?;
    Ok(2)
}

/// `faccessat(dirfd, path, mode)` and `faccessat2(dirfd, path, mode, flags)`:
/// existing files are readable (`F_OK`, `R_OK` → 0); writing is `EROFS` and
/// executing `EACCES` (files are mode 0444); missing files are `ENOENT`.
pub fn faccessat(ctx: &mut Ctx, [dirfd, path, mode, ..]: [u64; 6]) -> SysResult {
    const X_OK: u64 = 1;
    const W_OK: u64 = 2;
    lookup(ctx, dirfd, path)?;
    if mode & W_OK != 0 {
        Err(Errno::EROFS)
    } else if mode & X_OK != 0 {
        Err(Errno::EACCES)
    } else {
        Ok(0)
    }
}
