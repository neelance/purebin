//! Reading and writing file descriptors (see [`fs`](crate::fs) for what they
//! refer to): stdin, stdout, stderr and in-memory files.

use crate::args::{FdNum, UserPtr};
use crate::fs::Fd;
use crate::handler;
use crate::syscall::{Ctx, Errno, SysResult};

/// `struct iovec`
#[derive(Clone, Copy)]
#[repr(C)]
pub struct IoVec {
    pub base: u64,
    pub len: u64,
}

const IOV_MAX: usize = 1024;

/// Turns a file system error into the handler's error, reporting it as
/// UNSUPPORTED when it came from a kernel limit (file table full, out of RAM).
pub fn fs_error(ctx: &mut Ctx, e: Errno) -> Errno {
    match ctx.fs().take_limit() {
        Some(why) => ctx.unsupported(e, format_args!("{why}")),
        None => e,
    }
}

// Like Linux, the descriptor is checked before the buffer: a bad fd is
// EBADF even if the buffer is bad too.

handler! {
    /// `write(fd, buf, count)`: fd 1 → stdout, fd 2 → stderr, or a file
    /// opened for writing.
    pub fn write(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
        ctx.fs().get(fd.raw())?;
        let bytes = buf.bytes(ctx, count)?;
        Ok(ctx.fs().write(fd.raw(), bytes).map_err(|e| fs_error(ctx, e))? as u64)
    }
}

/// Checks the iovec array before any I/O, like Linux: too many entries or a
/// negative length is `EINVAL`, an unreadable array `EFAULT`. (The buffers
/// themselves are only checked as they are used.)
fn check_iovecs(ctx: &mut Ctx, iov: UserPtr<IoVec>, iovcnt: usize) -> Result<(), Errno> {
    if iovcnt > IOV_MAX {
        return Err(Errno::EINVAL);
    }
    for i in 0..iovcnt {
        if (iov.add(i).read(ctx)?.len as i64) < 0 {
            return Err(Errno::EINVAL);
        }
    }
    Ok(())
}

/// An error after some bytes were transferred becomes a short count, as on
/// Linux (a program that retries must not repeat the bytes already done).
fn partial(total: u64, e: Errno) -> SysResult {
    if total > 0 { Ok(total) } else { Err(e) }
}

handler! {
    /// `writev(fd, iov, iovcnt)`: writes the buffers in order. If one is
    /// bad (or the write fails) after others were written, returns the bytes
    /// written so far.
    pub fn writev(ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
        ctx.fs().get(fd.raw())?;
        let mut total = 0;
        check_iovecs(ctx, iov, iovcnt)?;
        for i in 0..iovcnt {
            let v = iov.add(i).read(ctx)?;
            let bytes = match UserPtr::<u8>::new(v.base).bytes(ctx, v.len as usize) {
                Ok(b) => b,
                Err(e) => return partial(total, e),
            };
            match ctx.fs().write(fd.raw(), bytes) {
                Ok(n) => total += n as u64,
                Err(e) => {
                    let e = fs_error(ctx, e);
                    return partial(total, e);
                }
            }
        }
        Ok(total)
    }
}

handler! {
    /// `read(fd, buf, count)`: from stdin (`k.stdin`) or an open file.
    pub fn read(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
        ctx.fs().get(fd.raw())?;
        let out = buf.bytes_mut(ctx, count)?;
        Ok(ctx.fs().read(fd.raw(), out)? as u64)
    }
}

handler! {
    /// `readv(fd, iov, iovcnt)`: fills buffers in order until the data runs
    /// out. If a buffer is bad after others were filled, returns the bytes
    /// read so far.
    pub fn readv(ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
        ctx.fs().get(fd.raw())?;
        let mut total = 0;
        check_iovecs(ctx, iov, iovcnt)?;
        for i in 0..iovcnt {
            let v = iov.add(i).read(ctx)?;
            let out = match UserPtr::<u8>::new(v.base).bytes_mut(ctx, v.len as usize) {
                Ok(b) => b,
                Err(e) => return partial(total, e),
            };
            let n = match ctx.fs().read(fd.raw(), out) {
                Ok(n) => n,
                Err(e) => return partial(total, e),
            };
            total += n as u64;
            if n < out.len() {
                break;
            }
        }
        Ok(total)
    }
}

handler! {
    /// `pread64(fd, buf, count, offset)`: reads a file at `offset` without
    /// moving the file offset. A negative offset is `EINVAL`.
    pub fn pread64(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
        ctx.fs().get(fd.raw())?;
        if offset < 0 {
            return Err(Errno::EINVAL);
        }
        let out = buf.bytes_mut(ctx, count)?;
        Ok(ctx.fs().pread(fd.raw(), out, offset as usize)? as u64)
    }
}

handler! {
    /// `pwrite64(fd, buf, count, offset)`: writes a file at `offset` without
    /// moving the file offset. A negative offset is `EINVAL`. On an
    /// `O_APPEND` descriptor the data goes to the end, as on Linux.
    pub fn pwrite64(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
        ctx.fs().get(fd.raw())?;
        if offset < 0 {
            return Err(Errno::EINVAL);
        }
        let bytes = buf.bytes(ctx, count)?;
        Ok(ctx.fs().pwrite(fd.raw(), bytes, offset as usize).map_err(|e| fs_error(ctx, e))? as u64)
    }
}

handler! {
    /// `lseek(fd, offset, whence)` on stdin or a file; stdout/stderr are `ESPIPE`.
    pub fn lseek(ctx, fd: FdNum, offset: i64, whence: u32) -> SysResult {
        let len = ctx.fs().size(fd.raw())?;
        let pos = match ctx.fs().get(fd.raw())? {
            Fd::Stdin { pos } | Fd::File { pos, .. } => pos,
            _ => return Err(Errno::ESPIPE),
        };
        let base = match whence {
            0 => 0,           // SEEK_SET
            1 => *pos as i64, // SEEK_CUR
            2 => len as i64,  // SEEK_END
            _ => return Err(Errno::EINVAL),
        };
        let new = base.checked_add(offset).filter(|&p| p >= 0).ok_or(Errno::EINVAL)?;
        *pos = new as usize;
        Ok(new as u64)
    }
}

handler! {
    /// `close(fd)`
    pub fn close(ctx, fd: FdNum) -> SysResult {
        ctx.fs().close(fd.raw())?;
        Ok(0)
    }
}

handler! {
    /// `fcntl(fd, cmd, arg)` for a single process:
    /// - `F_GETFD`/`F_SETFD`: close-on-exec reads back as set; setting does
    ///   nothing (there is no `exec`). musl's `open` sets it after every
    ///   `O_CLOEXEC` open, which Rust std always uses.
    /// - `F_GETFL`: the access mode the descriptor was opened with (stdin is
    ///   `O_RDONLY`, stdout/stderr `O_WRONLY`), plus `O_APPEND`.
    /// - `F_SETFL`: turns `O_APPEND` on or off for files; `O_NONBLOCK` is
    ///   accepted and ignored (nothing here blocks on I/O). As on Linux, the
    ///   access mode and creation flags in `arg` are ignored. `O_ASYNC` and
    ///   `O_DIRECT` are UNSUPPORTED.
    /// - Locks (`F_SETLK`, `F_SETLKW`, OFD locks): always granted; `F_GETLK`
    ///   reports the region unlocked. Shortcut: no other process can hold a lock.
    ///
    /// Other commands (e.g. `F_DUPFD`) are reported as unsupported (`EINVAL`).
    pub fn fcntl(ctx, fd: FdNum, cmd: u32, arg: u64) -> SysResult {
        const F_GETFD: u32 = 1;
        const F_SETFD: u32 = 2;
        const F_GETFL: u32 = 3;
        const F_SETFL: u32 = 4;
        const F_GETLK: u32 = 5;
        const F_SETLK: u32 = 6;
        const F_SETLKW: u32 = 7;
        const F_OFD_GETLK: u32 = 36;
        const F_OFD_SETLK: u32 = 37;
        const F_OFD_SETLKW: u32 = 38;
        const FD_CLOEXEC: u64 = 1;
        const F_UNLCK: i16 = 2;
        let kind = *ctx.fs().get(fd.raw())?;
        match cmd {
            F_GETFD => Ok(FD_CLOEXEC),
            F_SETFD | F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW => Ok(0),
            F_SETFL => {
                const O_APPEND: u64 = 0o2000;
                const O_ASYNC: u64 = 0o20000;
                const O_DIRECT: u64 = 0o200000; // AArch64 value
                if arg & (O_ASYNC | O_DIRECT) != 0 {
                    return Err(ctx.unsupported(Errno::EINVAL, format_args!("F_SETFL flags {:#o}", arg & (O_ASYNC | O_DIRECT))));
                }
                if let Fd::File { access, .. } = ctx.fs().get(fd.raw())? {
                    access.append = arg & O_APPEND != 0;
                }
                Ok(0)
            }
            F_GETFL => Ok(match kind {
                Fd::Stdin { .. } => 0,
                Fd::Stdout | Fd::Stderr => 1,
                Fd::File { access, .. } => {
                    const O_APPEND: u64 = 0o2000;
                    let mode = match (access.read, access.write) { (true, false) => 0, (false, true) => 1, _ => 2 };
                    mode | if access.append { O_APPEND } else { 0 }
                }
                Fd::EventFd { .. } => 2 | 0o4000, // O_RDWR | O_NONBLOCK
                Fd::Epoll { .. } => 2,
            }),
            F_GETLK | F_OFD_GETLK => {
                // struct flock starts with `short l_type`; `arg` points at it.
                UserPtr::<i16>::new(arg).write(ctx, F_UNLCK)?;
                Ok(0)
            }
            _ => Err(ctx.unsupported(Errno::EINVAL, format_args!("fcntl command {cmd}"))),
        }
    }
}

handler! {
    /// `ioctl(fd, request, arg)`. Shortcut: nothing is a terminal, so every
    /// request fails with `ENOTTY`. libc then treats stdout as a pipe (full
    /// buffering).
    pub fn ioctl_not_a_tty(_ctx) -> SysResult {
        Err(Errno::ENOTTY)
    }
}

/// `struct pollfd`
#[derive(Clone, Copy)]
#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

handler! {
    /// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: reports every fd as
    /// valid but not ready, and returns 0 (as for an expired timeout). Rust's
    /// runtime uses this at startup to check that fds 0-2 are open.
    /// Shortcut: never blocks.
    pub fn ppoll_none_ready(ctx, fds: UserPtr<PollFd>, nfds: usize) -> SysResult {
        if nfds > 1024 {
            return Err(Errno::EINVAL);
        }
        for i in 0..nfds {
            let mut p = fds.add(i).read(ctx)?;
            p.revents = 0;
            fds.add(i).write(ctx, p)?;
        }
        Ok(0)
    }
}
