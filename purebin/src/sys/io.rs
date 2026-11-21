//! Reading and writing file descriptors (see [`fs`](crate::fs) for what they
//! refer to): stdin, stdout, stderr and read-only in-memory files.

use crate::fs::{Fd, copy_at};
use crate::syscall::{Ctx, Errno, SysResult};

#[derive(Clone, Copy)]
#[repr(C)]
struct IoVec {
    base: u64,
    len: u64,
}

const IOV_MAX: u64 = 1024;

/// `write(fd, buf, count)`: fd 1 → stdout, fd 2 → stderr; files are read-only.
pub fn write(ctx: &mut Ctx, [fd, buf, count, ..]: [u64; 6]) -> SysResult {
    let bytes = ctx.user_bytes(buf, count)?;
    Ok(ctx.fs().write(fd, bytes)? as u64)
}

/// `writev(fd, iov, iovcnt)`
pub fn writev(ctx: &mut Ctx, [fd, iov, iovcnt, ..]: [u64; 6]) -> SysResult {
    if iovcnt > IOV_MAX {
        return Err(Errno::EINVAL);
    }
    let mut total = 0;
    for i in 0..iovcnt {
        let v: IoVec = ctx.read_user(iov + i * 16)?;
        let bytes = ctx.user_bytes(v.base, v.len)?;
        total += ctx.fs().write(fd, bytes)? as u64;
    }
    Ok(total)
}

/// `read(fd, buf, count)`: from stdin (`k.stdin`) or an open file.
pub fn read(ctx: &mut Ctx, [fd, buf, count, ..]: [u64; 6]) -> SysResult {
    let out = ctx.user_bytes_mut(buf, count)?;
    Ok(ctx.fs().read(fd, out)? as u64)
}

/// `readv(fd, iov, iovcnt)`: fills buffers in order until the data runs out.
pub fn readv(ctx: &mut Ctx, [fd, iov, iovcnt, ..]: [u64; 6]) -> SysResult {
    if iovcnt > IOV_MAX {
        return Err(Errno::EINVAL);
    }
    let mut total = 0;
    for i in 0..iovcnt {
        let v: IoVec = ctx.read_user(iov + i * 16)?;
        let out = ctx.user_bytes_mut(v.base, v.len)?;
        let n = ctx.fs().read(fd, out)?;
        total += n as u64;
        if n < out.len() {
            break;
        }
    }
    Ok(total)
}

/// `pread64(fd, buf, count, offset)`: reads a file at `offset` without moving
/// the file offset.
pub fn pread64(ctx: &mut Ctx, [fd, buf, count, offset, ..]: [u64; 6]) -> SysResult {
    if !matches!(ctx.fs().get(fd)?, Fd::File { .. }) {
        return Err(Errno::ESPIPE);
    }
    let data = ctx.fs().contents(fd)?;
    let out = ctx.user_bytes_mut(buf, count)?;
    Ok(copy_at(data, offset as usize, out) as u64)
}

/// `lseek(fd, offset, whence)` on stdin or a file; stdout/stderr are `ESPIPE`.
pub fn lseek(ctx: &mut Ctx, [fd, offset, whence, ..]: [u64; 6]) -> SysResult {
    let len = ctx.fs().contents(fd).map(|d| d.len()).map_err(|_| Errno::ESPIPE)?;
    let pos = match ctx.fs().get(fd)? {
        Fd::Stdin { pos } | Fd::File { pos, .. } => pos,
        Fd::Stdout | Fd::Stderr => return Err(Errno::ESPIPE),
    };
    let base = match whence {
        0 => 0,           // SEEK_SET
        1 => *pos as i64, // SEEK_CUR
        2 => len as i64,  // SEEK_END
        _ => return Err(Errno::EINVAL),
    };
    let new = base.checked_add(offset as i64).filter(|&p| p >= 0).ok_or(Errno::EINVAL)?;
    *pos = new as usize;
    Ok(new as u64)
}

/// `close(fd)`
pub fn close(ctx: &mut Ctx, [fd, ..]: [u64; 6]) -> SysResult {
    ctx.fs().close(fd)?;
    Ok(0)
}

/// `fcntl(fd, cmd, arg)` for the descriptor-flag commands only: `F_GETFD`
/// returns `FD_CLOEXEC`, `F_SETFD` succeeds and does nothing (there is no
/// `exec`, so close-on-exec never matters). musl's `open` calls
/// `fcntl(fd, F_SETFD, FD_CLOEXEC)` after every `O_CLOEXEC` open (Rust std
/// always uses it). Other commands fail with `EINVAL`; bad fds with `EBADF`.
pub fn fcntl_cloexec(ctx: &mut Ctx, [fd, cmd, ..]: [u64; 6]) -> SysResult {
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const FD_CLOEXEC: u64 = 1;
    ctx.fs().get(fd)?;
    match cmd {
        F_GETFD => Ok(FD_CLOEXEC),
        F_SETFD => Ok(0),
        _ => Err(Errno::EINVAL),
    }
}

/// `ioctl(fd, request, arg)`. Shortcut: nothing is a terminal, so every request
/// fails with `ENOTTY`. libc then treats stdout as a pipe (full buffering).
pub fn ioctl_not_a_tty(_ctx: &mut Ctx, _args: [u64; 6]) -> SysResult {
    Err(Errno::ENOTTY)
}

/// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: reports every fd as valid
/// but not ready, and returns 0 (as for an expired timeout). Rust's runtime
/// uses this at startup to check that fds 0-2 are open. Shortcut: never blocks.
pub fn ppoll_none_ready(ctx: &mut Ctx, [fds, nfds, ..]: [u64; 6]) -> SysResult {
    if nfds > 1024 {
        return Err(Errno::EINVAL);
    }
    // struct pollfd { int fd; short events; short revents; }
    for i in 0..nfds {
        ctx.write_user::<i16>(fds + i * 8 + 6, 0)?;
    }
    Ok(0)
}
