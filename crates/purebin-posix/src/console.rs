//! The console without a file descriptor table, for programs that only
//! print. fd 1 is stdout (the UART, QEMU stdout) and fd 2 is stderr (the
//! second UART, QEMU stderr), known by number; every other fd is `EBADF`.
//! A program that opens files, reads stdin or redirects fd 1 (`dup2`)
//! needs [`purebin_posix::fd`](crate::fd) instead, whose handlers also
//! write to the console.
//!
//! Also here: stubs that don't need a table (`ioctl`, `ppoll`).

use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::syscall::{Ctx, Errno, SysResult};
use purebin_machine::{console, handler, uart};

fn console_write(fd: FdNum, bytes: &[u8]) -> Result<usize, Errno> {
    match fd.0 {
        1 => uart::write_bytes(bytes),
        2 => console::write_stderr(bytes),
        _ => return Err(Errno::EBADF),
    }
    Ok(bytes.len())
}

handler! {
    /// `write(fd, buf, count)`: fd 1 → stdout, fd 2 → stderr, others `EBADF`.
    pub fn write(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
        console_write(fd, &[])?;
        Ok(buf.drain_to(ctx, count, |_, bytes| console_write(fd, bytes))? as u64)
    }
}

handler! {
    /// `writev(fd, iov, iovcnt)`: like [`write`], buffer by buffer. If one is
    /// bad after others were written, returns the bytes written so far.
    pub fn writev(ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
        console_write(fd, &[])?;
        check_iovecs(ctx, iov, iovcnt)?;
        let mut total = 0;
        for i in 0..iovcnt {
            let v = iov.add(i).read(ctx)?;
            match UserPtr::<u8>::new(v.base).drain_to(ctx, v.len as usize, |_, b| console_write(fd, b)) {
                Ok(n) => total += n as u64,
                Err(e) => return partial(total, e),
            }
        }
        Ok(total)
    }
}

handler! {
    /// `ioctl(fd, request, arg)`. Shortcut: nothing is a terminal, so every
    /// request fails with `ENOTTY`. libc then treats stdout as a pipe, fully
    /// buffered.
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

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for PollFd {}

handler! {
    /// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: reports every fd as
    /// valid but not ready, and returns 0, as for an expired timeout. Rust's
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

/// `struct iovec`
#[derive(Clone, Copy)]
#[repr(C)]
pub struct IoVec {
    pub base: u64,
    pub len: u64,
}

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for IoVec {}

const IOV_MAX: usize = 1024;

/// Checks an iovec array before any I/O, like Linux: too many entries or a
/// negative length is `EINVAL`, an unreadable array `EFAULT`. The buffers
/// themselves are checked only as they are used.
pub fn check_iovecs(ctx: &mut Ctx<'_>, iov: UserPtr<IoVec>, iovcnt: usize) -> Result<(), Errno> {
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
/// Linux: a program that retries must not repeat the bytes already done.
pub fn partial(total: u64, e: Errno) -> SysResult {
    if total > 0 { Ok(total) } else { Err(e) }
}
