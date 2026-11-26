//! The console without a file descriptor table: fd 1 is stdout (the UART,
//! QEMU stdout) and fd 2 is stderr (the second UART, QEMU stderr), known by
//! number; every other fd is `EBADF`. For programs that only print. A
//! program that opens files, reads stdin, or redirects fd 1 (`dup2`) needs
//! [`sys::fd`](crate::fd) instead, whose handlers also write to the
//! console.
//!
//! Also here: stubs that don't need a table (`ioctl`, `ppoll`).

use core::sync::atomic::{AtomicPtr, Ordering};

use purebin::Program;
use purebin::args::{FdNum, UserPtr};
use purebin::handler;
use purebin::syscall::{Ctx, Errno, SysResult};

/// Writes `bytes` to the console stream for `fd` (1 or 2); `EBADF` for others.
fn console_write(fd: FdNum, bytes: &[u8]) -> Result<usize, Errno> {
    match fd.0 {
        1 => purebin::uart::write_bytes(bytes),
        2 => purebin::console::write_stderr(bytes),
        _ => return Err(Errno::EBADF),
    }
    tapped(bytes);
    Ok(bytes.len())
}

/// What [`tap`] set (a `fn(&'static Program, &[u8])`), or null.
static TAP: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

/// Calls `f` with every write a program makes to the console (its stdout
/// and stderr, through these handlers or [`sys::fd`](crate::fd)'s), and
/// the program that wrote it: e.g. to show each program's terminal
/// output (the dashboard). One tap per kernel; a later one replaces it.
pub fn tap(f: fn(&'static Program, &[u8])) {
    TAP.store(f as *mut (), Ordering::Relaxed);
}

/// Hands `bytes`, written to the console by the current program, to the tap.
pub(crate) fn tapped(bytes: &[u8]) {
    let f = TAP.load(Ordering::Relaxed);
    if f.is_null() || bytes.is_empty() {
        return;
    }
    // SAFETY: only `tap` stores it, from a `fn(&'static Program, &[u8])`.
    let f: fn(&'static Program, &[u8]) = unsafe { core::mem::transmute(f) };
    if let Some(p) = purebin::kernel::try_current_program() {
        f(p, bytes);
    }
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
