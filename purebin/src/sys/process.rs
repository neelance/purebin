//! Process lifetime.

use crate::nr;
use crate::syscall::{Ctx, SysResult, Syscall};

/// `exit(status)`. Shortcut: single-threaded, so this ends the whole program.
pub const EXIT: Syscall = Syscall { nr: nr::EXIT, handler: exit };

/// `exit_group(status)`
pub const EXIT_GROUP: Syscall = Syscall { nr: nr::EXIT_GROUP, handler: exit };

fn exit(_ctx: &mut Ctx, [status, ..]: [u64; 6]) -> SysResult {
    let code = (status & 0xff) as u32;
    crate::klog!("program exited with code {code}");
    crate::exit(code)
}

/// Process and thread id. Shortcut: there is exactly one, and it is 1.
pub const PID: u64 = 1;

/// `set_tid_address(tidptr)`. Shortcut: the address is ignored (it only matters
/// when a thread exits and others wait on it); returns the thread id.
pub const SET_TID_ADDRESS: Syscall = Syscall { nr: nr::SET_TID_ADDRESS, handler: |_, _| Ok(PID) };

/// `sched_getaffinity(pid, len, mask)`: the program may run on CPU 0 only.
/// Returns the number of mask bytes written, like the raw Linux syscall.
pub const SCHED_GETAFFINITY: Syscall = Syscall { nr: nr::SCHED_GETAFFINITY, handler: sched_getaffinity };

fn sched_getaffinity(ctx: &mut Ctx, [_pid, len, mask, ..]: [u64; 6]) -> SysResult {
    if len < 8 {
        return Err(crate::Errno::EINVAL);
    }
    ctx.write_user::<u64>(mask, 1)?;
    Ok(8)
}
