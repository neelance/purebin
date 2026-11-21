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
