//! Signals delivered to a program's handlers, as Linux does. The handler
//! runs on the thread's stack, below an `rt_sigframe` holding the
//! registers it interrupted (general and FP/SIMD), laid out as on the
//! architecture (`arch::signal`). It returns through its restorer to
//! `rt_sigreturn`, which puts them back.
//!
//! A process gets a signal only for an action it installed
//! ([`Process::set_action`](crate::Process::set_action), from a
//! harness's `rt_sigaction` that keeps them), and only from the kernel
//! ([`Process::raise`](crate::Process::raise): a child's end, `SIGCHLD`).
//! Without a handler a raised signal does nothing. A default action isn't
//! taken: no signal raised today ends a process by default.
//!
//! The signal goes to the process's main thread, or any other if that one
//! ended. A wait it's in ends as a wake. A syscall that would restart on a
//! wake (`epoll_pwait`) runs again after the handler; one that returns a
//! value returns `EINTR`. While the handler runs, its signal and its
//! action's mask are blocked for that thread; `rt_sigprocmask` changes
//! nothing here.
//!
//! The handler returns to the action's restorer (`SA_RESTORER`; musl gives
//! one), else, as on Linux, to the vDSO's `__kernel_rt_sigreturn` (glibc
//! gives none on AArch64), whose unwind table lets a backtrace go on past
//! the handler. A process without the vDSO
//! ([`Process::no_vdso`](crate::Process::no_vdso)) returns through two
//! instructions at the frame's end instead (a program's pages are all
//! executable).
//!
//! Shortcuts: no `sigaltstack` (`SA_ONSTACK` runs on the thread's
//! stack); the `siginfo` holds the signal's number only.

use core::{fmt, ptr};

use crate::process::{Label, Process};
use crate::syscall::Errno;
use crate::trap::TrapFrame;
use crate::{mmu, process, syscall, thread};

/// `SA_RESTORER`: `restorer` is where the handler returns.
pub const SA_RESTORER: u64 = 0x0400_0000;
/// `SA_NODEFER`: the signal isn't blocked while its handler runs.
pub const SA_NODEFER: u64 = 0x4000_0000;
/// `SA_RESETHAND`: the action goes back to the default once taken.
pub const SA_RESETHAND: u64 = 0x8000_0000;
/// `SIG_DFL` and `SIG_IGN`: handlers that aren't functions.
const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

/// An action (`struct sigaction` as the kernel sees it on AArch64).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Action {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    /// Signals blocked while the handler runs (bit `n - 1` for signal `n`).
    pub mask: u64,
}

/// A process's actions for signals 1 to 64, copied by `fork` and reset by
/// `exec`.
#[derive(Clone, Copy)]
pub struct Actions([Action; 64]);

impl Actions {
    pub(crate) const DEFAULT: Actions = Actions(
        [Action {
            handler: 0,
            flags: 0,
            restorer: 0,
            mask: 0,
        }; 64],
    );
}

impl Default for Actions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Debug for Actions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(
                self.0
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.handler != SIG_DFL)
                    .map(|(i, a)| (i + 1, a)),
            )
            .finish()
    }
}

fn bit(sig: u32) -> u64 {
    1 << (sig - 1)
}

impl Process {
    /// Sets the action for signal `sig` (1..=64), returning the old one
    /// (`rt_sigaction`). `SIGKILL` and `SIGSTOP` can't be caught: `EINVAL`.
    pub fn set_action(&self, sig: u32, action: Option<Action>) -> Result<Action, Errno> {
        if !(1..=64).contains(&sig) || (action.is_some() && (sig == 9 || sig == 19)) {
            return Err(Errno::EINVAL);
        }
        let mut s = self.state();
        let slot = &mut s.process.signals.0[sig as usize - 1];
        let old = *slot;
        if let Some(a) = action {
            *slot = a;
        }
        Ok(old)
    }

    /// The kernel sends it signal `sig`. If it installed a handler for it,
    /// the handler runs on one of its threads. Nothing happens otherwise,
    /// or if it isn't running.
    pub fn raise(&'static self, sig: u32) {
        if !(1..=64).contains(&sig) || !self.is_running() {
            return;
        }
        let (index, pid) = (self.index(), self.pid());
        let handler = self.state().process.signals.0[sig as usize - 1].handler;
        if handler != SIG_DFL && handler != SIG_IGN {
            thread::interrupt(index, pid, bit(sig));
        }
    }
}

/// Copies `data` to user memory at `va` in the running process's space
/// (a frame is built in the kernel's memory, then copied: program memory
/// is never a Rust reference, `Ctx::read_user_bytes`). False if it isn't
/// mapped.
pub(crate) fn copy_out(va: u64, data: &[u8]) -> bool {
    if !mmu::user_range(va as usize, data.len(), true) {
        return false;
    }
    // SAFETY: mapped and writable in the current space (made so just
    // above); `data` is the kernel's.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), va as *mut u8, data.len()) };
    true
}

/// Copies user memory at `va` into `out`. False if it isn't mapped.
pub(crate) fn copy_in(va: u64, out: &mut [u8]) -> bool {
    if !mmu::user_range(va as usize, out.len(), false) {
        return false;
    }
    // SAFETY: mapped in the current space (made so just above); `out` is
    // the kernel's.
    unsafe { ptr::copy_nonoverlapping(va as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

/// Runs the handler of signal `sig` on the running thread, whose
/// registers are `frame` and whose blocked signals are `blocked`. It writes
/// the signal frame on the thread's stack and sets `frame` to enter the
/// handler. Returns the signals blocked from now on. `None` if the frame
/// couldn't be written (no stack left); the process was ended then.
pub(crate) fn deliver(frame: &mut TrapFrame, sig: u32, blocked: u64) -> Option<u64> {
    let p = process::current_process();
    let action = {
        let mut s = p.state();
        let slot = &mut s.process.signals.0[sig as usize - 1];
        let a = *slot;
        if a.flags & SA_RESETHAND != 0 {
            *slot = Action::default();
        }
        a
    };
    if action.handler == SIG_DFL || action.handler == SIG_IGN {
        return Some(blocked); // changed since it was raised
    }
    let sigreturn = p.state().process.sigreturn;
    let restorer = if action.flags & SA_RESTORER != 0 {
        Some(action.restorer)
    } else if sigreturn != 0 {
        Some(sigreturn)
    } else {
        None
    };
    let sp = frame.sp();
    if !crate::arch::signal::enter_handler(frame, sig, blocked, action.handler, restorer) {
        crate::klog!(
            "{}signal {sig}: no room on the stack at {:#x} for its frame; ending the process",
            Label,
            sp
        );
        p.kill(11);
        return None;
    }
    if syscall::TRACE {
        crate::klog!(
            "{}[{}] signal {sig}: handler {:#x}",
            Label,
            thread::current_label(),
            action.handler
        );
    }
    let own = if action.flags & SA_NODEFER != 0 {
        0
    } else {
        bit(sig)
    };
    Some(blocked | action.mask | own)
}

pub use crate::arch::signal::rt_sigreturn;
