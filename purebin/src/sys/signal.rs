//! Signals. Shortcut: no signal is ever delivered (no timers, no other
//! processes, faults end the kernel), so handlers and masks are accepted and
//! ignored. Old values read back as "default / empty / disabled".

use crate::syscall::{Ctx, SysResult};

/// `rt_sigaction(sig, act, oldact, sigsetsize)`: ignores `act`; `oldact` reads
/// back as `SIG_DFL` with no flags.
pub fn rt_sigaction_ignore(ctx: &mut Ctx, [_sig, _act, oldact, ..]: [u64; 6]) -> SysResult {
    if oldact != 0 {
        // struct sigaction { handler, flags, restorer, mask } (4 x u64 on AArch64)
        ctx.write_user(oldact, [0u64; 4])?;
    }
    Ok(0)
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`: ignores `set`; `oldset`
/// reads back as empty.
pub fn rt_sigprocmask_ignore(ctx: &mut Ctx, [_how, _set, oldset, ..]: [u64; 6]) -> SysResult {
    if oldset != 0 {
        ctx.write_user(oldset, 0u64)?;
    }
    Ok(0)
}

/// `sigaltstack(ss, old_ss)`: ignores `ss`; `old_ss` reads back as disabled.
pub fn sigaltstack_ignore(ctx: &mut Ctx, [_ss, old_ss, ..]: [u64; 6]) -> SysResult {
    if old_ss != 0 {
        const SS_DISABLE: u64 = 2;
        // stack_t { void *ss_sp; int ss_flags; size_t ss_size; } = 24 bytes
        ctx.write_user(old_ss, [0u64, SS_DISABLE, 0u64])?;
    }
    Ok(0)
}
