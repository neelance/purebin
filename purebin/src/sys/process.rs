//! Process lifetime.

use crate::syscall::{Ctx, Errno, SysResult};

/// Process and thread id. Shortcut: there is exactly one, and it is 1.
pub const PID: u64 = 1;

/// `exit(status)` and `exit_group(status)`: ends the kernel with the status.
/// Shortcut: single-threaded, so `exit` also ends the whole program.
pub fn exit(_ctx: &mut Ctx, [status, ..]: [u64; 6]) -> SysResult {
    let code = (status & 0xff) as u32;
    crate::klog!("program exited with code {code}");
    crate::exit(code)
}

/// `set_tid_address(tidptr)`: returns the thread id. Shortcut: the address is
/// ignored (it only matters when a thread exits and others wait on it).
pub fn set_tid_address(_ctx: &mut Ctx, _args: [u64; 6]) -> SysResult {
    Ok(PID)
}

/// `sched_getaffinity(pid, len, mask)`: the program may run on CPU 0 only.
/// Returns the number of mask bytes written, like the raw Linux syscall.
pub fn sched_getaffinity_one_cpu(ctx: &mut Ctx, [_pid, len, mask, ..]: [u64; 6]) -> SysResult {
    if len < 8 {
        return Err(Errno::EINVAL);
    }
    ctx.write_user::<u64>(mask, 1)?;
    Ok(8)
}

/// `getpid()`, `gettid()`: always [`PID`].
pub fn getpid(_ctx: &mut Ctx, _args: [u64; 6]) -> SysResult {
    Ok(PID)
}

/// `getuid()`, `geteuid()`, `getgid()`, `getegid()`: always 0. Shortcut: the
/// program runs as root.
pub fn getuid_root(_ctx: &mut Ctx, _args: [u64; 6]) -> SysResult {
    Ok(0)
}

/// `uname(buf)`: `Linux purebin 6.1.0-purebin #1 aarch64`, domain `(none)`.
/// Shortcut: fixed strings; `release` is plausible for glibc/musl version checks.
pub fn uname(ctx: &mut Ctx, [buf, ..]: [u64; 6]) -> SysResult {
    // struct utsname: six char[65] fields.
    const FIELDS: [&[u8]; 6] = [b"Linux", b"purebin", b"6.1.0-purebin", b"#1", b"aarch64", b"(none)"];
    let out = ctx.user_bytes_mut(buf, 6 * 65)?;
    out.fill(0);
    for (i, f) in FIELDS.iter().enumerate() {
        out[i * 65..i * 65 + f.len()].copy_from_slice(f);
    }
    Ok(0)
}
