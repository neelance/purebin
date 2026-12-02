//! The console without a file descriptor table: fd 1 is stdout (the UART,
//! QEMU stdout) and fd 2 is stderr (the second UART, QEMU stderr), known by
//! number; every other fd is `EBADF`. For programs that only print. A
//! program that opens files, reads stdin, or redirects fd 1 (`dup2`) needs
//! [`purebin_posix::fd`](crate::fd) instead, whose handlers also write to the
//! console.
//!
//! Also here: stubs that don't need a table (`ioctl`, `ppoll`).

use core::cell::Cell;

use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::handler;
use purebin_machine::syscall::{Ctx, Errno, SysResult};

/// Where a process's console writes also go, once something keeps them
/// (`run::Tool`: its executions' terminal output). A pointer, so that a
/// kernel without tools doesn't link them.
struct Listener(Cell<Option<fn(&[u8])>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Listener {}

static LISTENER: Listener = Listener(Cell::new(None));

/// `wrote` hears every process's console writes from now on.
pub(crate) fn listen(wrote: fn(&[u8])) {
    LISTENER.0.set(Some(wrote));
}

/// The calling process wrote `bytes` to the console (fd 1 or 2): for the
/// listener. Not for the kernel's own log.
pub(crate) fn wrote(bytes: &[u8]) {
    if let Some(wrote) = LISTENER.0.get() {
        wrote(bytes);
    }
}

/// Writes `bytes` to the console stream for `fd` (1 or 2); `EBADF` for others.
fn console_write(fd: FdNum, bytes: &[u8]) -> Result<usize, Errno> {
    match fd.0 {
        1 => purebin_machine::uart::write_bytes(bytes),
        2 => purebin_machine::console::write_stderr(bytes),
        _ => return Err(Errno::EBADF),
    }
    wrote(bytes);
    Ok(bytes.len())
}

handler! {
    /// `write(fd, buf, count)`: fd 1 → stdout, fd 2 → stderr, others `EBADF`.
    pub fn write(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
        console_write(fd, &[])?;
        let bytes = buf.bytes(ctx, count)?;
        Ok(console_write(fd, bytes)? as u64)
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
            match UserPtr::<u8>::new(v.base).bytes(ctx, v.len as usize) {
                Ok(b) => total += console_write(fd, b)? as u64,
                Err(e) => return partial(total, e),
            }
        }
        Ok(total)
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

/// `struct iovec`
#[derive(Clone, Copy)]
#[repr(C)]
pub struct IoVec {
    pub base: u64,
    pub len: u64,
}

const IOV_MAX: usize = 1024;

/// Checks an iovec array before any I/O, like Linux: too many entries or a
/// negative length is `EINVAL`, an unreadable array `EFAULT`. (The buffers
/// themselves are only checked as they are used.)
pub fn check_iovecs(ctx: &mut Ctx, iov: UserPtr<IoVec>, iovcnt: usize) -> Result<(), Errno> {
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
pub fn partial(total: u64, e: Errno) -> SysResult {
    if total > 0 { Ok(total) } else { Err(e) }
}
