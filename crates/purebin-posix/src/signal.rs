//! Signals. Shortcut: no signal is ever delivered (no timers, no other
//! processes, faults end the kernel), so handlers and masks are accepted and
//! ignored. Old values read back as "default / empty / disabled".

use purebin_machine::args::UserPtr;
use purebin_machine::handler;

/// `struct sigaction` on AArch64: handler, flags, restorer, mask.
pub type SigAction = [u64; 4];

/// `stack_t`: `void *ss_sp; int ss_flags; size_t ss_size;` (24 bytes).
pub type StackT = [u64; 3];

handler! {
    /// `rt_sigaction(sig, act, oldact, sigsetsize)`: ignores `act`; `oldact`
    /// reads back as `SIG_DFL` with no flags.
    pub fn rt_sigaction_ignore(ctx, _sig: i32, _act: UserPtr<SigAction>, oldact: UserPtr<SigAction>) -> SysResult {
        if !oldact.is_null() {
            oldact.write(ctx, [0; 4])?;
        }
        Ok(0)
    }
}

handler! {
    /// `rt_sigprocmask(how, set, oldset, sigsetsize)`: ignores `set`; `oldset`
    /// reads back as empty.
    pub fn rt_sigprocmask_ignore(ctx, _how: i32, _set: UserPtr<u64>, oldset: UserPtr<u64>) -> SysResult {
        if !oldset.is_null() {
            oldset.write(ctx, 0)?;
        }
        Ok(0)
    }
}

handler! {
    /// `sigaltstack(ss, old_ss)`: ignores `ss`; `old_ss` reads back as disabled.
    pub fn sigaltstack_ignore(ctx, _ss: UserPtr<StackT>, old_ss: UserPtr<StackT>) -> SysResult {
        const SS_DISABLE: u64 = 2;
        if !old_ss.is_null() {
            old_ss.write(ctx, [0, SS_DISABLE, 0])?;
        }
        Ok(0)
    }
}
