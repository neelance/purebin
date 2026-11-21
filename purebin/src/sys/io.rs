//! Output to stdout and stderr.
//!
//! Shortcut: there are no files yet. fd 1 goes to the UART (QEMU stdout),
//! fd 2 to the host's stderr; any other fd is `EBADF`.

use crate::nr;
use crate::syscall::{Ctx, Errno, SysResult, Syscall};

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
pub const WRITE: Syscall = Syscall { nr: nr::WRITE, handler: write };

fn write(ctx: &mut Ctx, [fd, buf, count, ..]: [u64; 6]) -> SysResult {
    let bytes = ctx.user_bytes(buf, count)?;
    write_fd(fd, bytes)?;
    Ok(count)
}

/// `writev(fd, iov, iovcnt)`
pub const WRITEV: Syscall = Syscall { nr: nr::WRITEV, handler: writev };

#[derive(Clone, Copy)]
#[repr(C)]
struct IoVec {
    base: u64,
    len: u64,
}

fn writev(ctx: &mut Ctx, [fd, iov, iovcnt, ..]: [u64; 6]) -> SysResult {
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
pub const IOCTL_NOT_A_TTY: Syscall = Syscall { nr: nr::IOCTL, handler: |_, _| Err(Errno::ENOTTY) };
