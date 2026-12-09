//! Signals delivered to a program's handlers, as Linux does on AArch64.
//! The handler runs on the thread's stack, below an `rt_sigframe` holding
//! the registers it interrupted (general and FP/SIMD). It returns through
//! its restorer to `rt_sigreturn`, which puts them back.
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
use crate::simd::FpState;
use crate::syscall::{Ctx, Errno, SysResult};
use crate::trap::TrapFrame;
use crate::{mmu, process, simd, syscall, thread};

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

// The frame, as Linux lays it out:
// - `siginfo` (128 bytes);
// - the `ucontext`: flags, link, stack, mask, padding, and the
//   `sigcontext` (fault address, x0..x30, sp, pc, pstate, then 4096
//   reserved bytes holding an `fpsimd_context` and an empty record ending
//   them);
// - a frame record (x29, x30) for unwinders, where the vDSO's
//   `__kernel_rt_sigreturn` says they are;
// - the return trampoline, for a process without the vDSO.
const UC: usize = 128;
const UC_SIGMASK: usize = UC + 40;
const SC: usize = UC + 176;
const SC_REGS: usize = SC + 8;
const SC_SP: usize = SC + 256;
const SC_PC: usize = SC + 264;
const SC_PSTATE: usize = SC + 272;
const FPSIMD: usize = SC + 288;
const FPSIMD_MAGIC: u32 = 0x4650_8001;
const FPSIMD_SIZE: usize = 528;
const FRAME_RECORD: usize = SC + 288 + 4096;
const TRAMPOLINE: usize = FRAME_RECORD + 16;
const FRAME_SIZE: usize = TRAMPOLINE + 16;
/// `mov x8, #139` (`rt_sigreturn`); `svc #0`.
const TRAMPOLINE_CODE: [u32; 2] = [0xd280_1168, 0xd400_0001];

fn put(frame: &mut [u8], at: usize, v: u64) {
    frame[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn get(frame: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(frame[at..at + 8].try_into().unwrap())
}

/// Copies `data` to user memory at `va` in the running process's space
/// (a frame is built in the kernel's memory, then copied: program memory
/// is never a Rust reference, `Ctx::read_user_bytes`). False if it isn't
/// mapped.
fn copy_out(va: u64, data: &[u8]) -> bool {
    if !mmu::user_range(va as usize, data.len(), true) {
        return false;
    }
    // SAFETY: mapped and writable in the current space (made so just
    // above); `data` is the kernel's.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), va as *mut u8, data.len()) };
    true
}

/// Copies user memory at `va` into `out`. False if it isn't mapped.
fn copy_in(va: u64, out: &mut [u8]) -> bool {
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
    let base = (frame.sp - FRAME_SIZE as u64) & !15;
    let mut buf = [0u8; FRAME_SIZE];
    let f = &mut buf[..];
    f[0..4].copy_from_slice(&sig.to_le_bytes()); // si_signo
    put(f, UC + 16 + 8, 2); // uc_stack.ss_flags = SS_DISABLE
    put(f, UC_SIGMASK, blocked);
    for (i, x) in frame.x.iter().enumerate() {
        put(f, SC_REGS + 8 * i, *x);
    }
    put(f, SC_SP, frame.sp);
    put(f, SC_PC, frame.pc);
    put(f, SC_PSTATE, frame.pstate);
    let mut fp = FpState::ZERO;
    simd::save_program(&mut fp);
    f[FPSIMD..FPSIMD + 4].copy_from_slice(&FPSIMD_MAGIC.to_le_bytes());
    f[FPSIMD + 4..FPSIMD + 8].copy_from_slice(&(FPSIMD_SIZE as u32).to_le_bytes());
    f[FPSIMD + 8..FPSIMD + 12].copy_from_slice(&(fp.fpsr as u32).to_le_bytes());
    f[FPSIMD + 12..FPSIMD + 16].copy_from_slice(&(fp.fpcr as u32).to_le_bytes());
    for (i, q) in fp.q.iter().enumerate() {
        f[FPSIMD + 16 + 16 * i..FPSIMD + 32 + 16 * i].copy_from_slice(&q.to_le_bytes());
    }
    put(f, FRAME_RECORD, frame.x[29]);
    put(f, FRAME_RECORD + 8, frame.x[30]);
    let sigreturn = p.state().process.sigreturn;
    let restorer = if action.flags & SA_RESTORER != 0 {
        action.restorer
    } else if sigreturn != 0 {
        sigreturn
    } else {
        for (i, insn) in TRAMPOLINE_CODE.iter().enumerate() {
            f[TRAMPOLINE + 4 * i..TRAMPOLINE + 4 * i + 4].copy_from_slice(&insn.to_le_bytes());
        }
        (base as usize + TRAMPOLINE) as u64
    };
    if !copy_out(base, f) {
        crate::klog!(
            "{}signal {sig}: no room on the stack at {:#x} for its frame; ending the process",
            Label,
            frame.sp
        );
        p.kill(11);
        return None;
    }
    if restorer == base + TRAMPOLINE as u64 {
        mmu::sync_icache(restorer as usize, restorer as usize + 8);
    }
    if syscall::TRACE {
        crate::klog!(
            "{}[{}] signal {sig}: handler {:#x}",
            Label,
            thread::current_label(),
            action.handler
        );
    }
    frame.x[0] = sig as u64;
    frame.x[1] = base;
    frame.x[2] = base + UC as u64;
    frame.x[29] = base + FRAME_RECORD as u64;
    frame.x[30] = restorer;
    frame.sp = base;
    frame.pc = action.handler;
    let own = if action.flags & SA_NODEFER != 0 {
        0
    } else {
        bit(sig)
    };
    Some(blocked | action.mask | own)
}

/// `rt_sigreturn()`: back from a handler, with its frame at the stack
/// pointer. The registers and blocked signals the frame holds come back.
/// `EFAULT` ends the process (`SIGSEGV`), as Linux would.
pub fn rt_sigreturn(ctx: &mut Ctx<'_>) -> SysResult {
    let base = ctx.frame.sp;
    let p = ctx.caller();
    let mut buf = [0u8; FRAME_RECORD];
    if base & 15 != 0 || !copy_in(base, &mut buf) {
        crate::klog!(
            "{}rt_sigreturn: no signal frame at sp {:#x}; ending the process",
            Label,
            base
        );
        p.kill(11);
        return Err(Errno::EFAULT);
    }
    let f = &buf[..];
    let magic = u32::from_le_bytes(f[FPSIMD..FPSIMD + 4].try_into().unwrap());
    if magic != FPSIMD_MAGIC {
        crate::klog!(
            "{}rt_sigreturn: the frame at {:#x} has no FP/SIMD record; ending the process",
            Label,
            base
        );
        p.kill(11);
        return Err(Errno::EFAULT);
    }
    let mut fp = FpState::ZERO;
    fp.fpsr = u32::from_le_bytes(f[FPSIMD + 8..FPSIMD + 12].try_into().unwrap()) as u64;
    fp.fpcr = u32::from_le_bytes(f[FPSIMD + 12..FPSIMD + 16].try_into().unwrap()) as u64;
    for (i, q) in fp.q.iter_mut().enumerate() {
        *q = u128::from_le_bytes(
            f[FPSIMD + 16 + 16 * i..FPSIMD + 32 + 16 * i]
                .try_into()
                .unwrap(),
        );
    }
    simd::load_program(&fp);
    for (i, x) in ctx.frame.x.iter_mut().enumerate() {
        *x = get(f, SC_REGS + 8 * i);
    }
    ctx.frame.sp = get(f, SC_SP);
    ctx.frame.pc = get(f, SC_PC);
    ctx.frame.pstate = get(f, SC_PSTATE) & 0xf000_0000; // its flags only: EL0, nothing masked
    thread::set_blocked(get(f, UC_SIGMASK));
    Ok(ctx.frame.x[0]) // the result written over x0 is its own
}
