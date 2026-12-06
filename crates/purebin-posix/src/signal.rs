//! Signals. The `_ignore` handlers accept handlers and masks and keep
//! nothing: for programs that never get a signal (no timers, faults end
//! the kernel). Old values read back as "default / empty / disabled".
//! [`rt_sigaction`] keeps the handlers instead, and [`rt_sigreturn`]
//! returns from them: the kernel delivers what it raises for a process
//! to them (a child's end, `SIGCHLD`: [`purebin_machine::signal`]).

use purebin_machine::args::UserPtr;
use purebin_machine::syscall::Errno;
use purebin_machine::{handler, signal};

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
    /// `rt_sigaction(sig, act, oldact, sigsetsize)`: the process's action
    /// for `sig` becomes `act` (if not null), `oldact` gets the old one.
    /// Signals the kernel raises run the handlers ([`purebin_machine::signal`]).
    pub fn rt_sigaction(ctx, sig: u32, act: UserPtr<SigAction>, oldact: UserPtr<SigAction>) -> SysResult {
        use purebin_machine::signal::Action;
        let new = if act.is_null() { None } else {
            let [handler, flags, restorer, mask] = act.read(ctx)?;
            Some(Action { handler, flags, restorer, mask })
        };
        let old = ctx.caller().set_action(sig, new)?;
        if !oldact.is_null() {
            oldact.write(ctx, [old.handler, old.flags, old.restorer, old.mask])?;
        }
        Ok(0)
    }
}

handler! {
    /// `rt_sigreturn()`: back from a signal's handler ([`rt_sigaction`]).
    pub fn rt_sigreturn(ctx) -> SysResult {
        signal::rt_sigreturn(ctx)
    }
}

handler! {
    /// `rt_sigprocmask(how, set, oldset, sigsetsize)`: ignores `set`; `oldset`
    /// reads back as empty. Checked as Linux does: a `set` that can't be
    /// read is `EFAULT`, then a `how` other than block, unblock or set is
    /// `EINVAL` (abseil asks this way whether an address is readable).
    pub fn rt_sigprocmask_ignore(ctx, how: i32, set: UserPtr<u64>, oldset: UserPtr<u64>) -> SysResult {
        if !set.is_null() {
            set.read(ctx)?;
            if !(0..=2).contains(&how) {
                return Err(Errno::EINVAL);
            }
        }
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
