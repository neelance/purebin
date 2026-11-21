//! Output to stdout and stderr.
//!
//! Shortcut: there are no files yet. fd 1 goes to the UART (QEMU stdout),
//! fd 2 to the host's stderr; any other fd is `EBADF`.

use crate::syscall::{Ctx, Errno, SysResult};

/// Writes program output for `fd`.
pub fn write_fd(fd: u64, bytes: &[u8]) -> Result<(), Errno> {
    match fd {
        1 => crate::uart::write_bytes(bytes),
        2 => crate::semihosting::write_stderr(bytes),
        _ => return Err(Errno::EBADF),
    }
    Ok(())
}

/// `write(fd, buf, count)`
pub fn write(ctx: &mut Ctx, [fd, buf, count, ..]: [u64; 6]) -> SysResult {
    let bytes = ctx.user_bytes(buf, count)?;
    write_fd(fd, bytes)?;
    Ok(count)
}

#[derive(Clone, Copy)]
#[repr(C)]
struct IoVec {
    base: u64,
    len: u64,
}

/// `writev(fd, iov, iovcnt)`
pub fn writev(ctx: &mut Ctx, [fd, iov, iovcnt, ..]: [u64; 6]) -> SysResult {
    if iovcnt > 1024 {
        return Err(Errno::EINVAL);
    }
    let mut total = 0;
    for i in 0..iovcnt {
        let v: IoVec = ctx.read_user(iov + i * 16)?;
        write_fd(fd, ctx.user_bytes(v.base, v.len)?)?;
        total += v.len;
    }
    Ok(total)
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
