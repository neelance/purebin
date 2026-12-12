//! The AArch64 signal frame (`crate::signal`): as Linux lays it out.

use crate::process::Label;
use crate::simd::{self, FpState};
use crate::syscall::{Ctx, Errno, SysResult};
use crate::trap::TrapFrame;
use crate::mmu::{self, UserAddr, copy_in, copy_out};
use crate::thread;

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

/// Writes signal `sig`'s frame below the thread's stack pointer (the
/// registers in `frame`, its FP/SIMD registers, the signals `blocked`),
/// and sets `frame` to enter `handler`, returning to `restorer` (or, with
/// none, to a trampoline in the frame). False if the frame couldn't be
/// written (no stack left).
pub(crate) fn enter_handler(
    frame: &mut TrapFrame,
    sig: u32,
    blocked: u64,
    handler: u64,
    restorer: Option<u64>,
) -> bool {
    let base = UserAddr::new(frame.sp).below(FRAME_SIZE).align_down(16);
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
    let restorer = if let Some(r) = restorer {
        r
    } else {
        for (i, insn) in TRAMPOLINE_CODE.iter().enumerate() {
            f[TRAMPOLINE + 4 * i..TRAMPOLINE + 4 * i + 4].copy_from_slice(&insn.to_le_bytes());
        }
        base.above(TRAMPOLINE).get()
    };
    if !copy_out(base, f) {
        return false;
    }
    if restorer == base.above(TRAMPOLINE).get() {
        mmu::sync_icache(restorer as usize, restorer as usize + 8);
    }
    frame.x[0] = sig as u64;
    frame.x[1] = base.get();
    frame.x[2] = base.above(UC).get();
    frame.x[29] = base.above(FRAME_RECORD).get();
    frame.x[30] = restorer;
    frame.sp = base.get();
    frame.pc = handler;
    true
}

/// `rt_sigreturn()`: back from a handler, with its frame at the stack
/// pointer. The registers and blocked signals the frame holds come back.
/// `EFAULT` ends the process (`SIGSEGV`), as Linux would.
pub fn rt_sigreturn(ctx: &mut Ctx<'_>) -> SysResult {
    let base = UserAddr::new(ctx.frame.sp);
    let p = ctx.caller();
    let mut buf = [0u8; FRAME_RECORD];
    if !base.is_aligned(16) || !copy_in(base, &mut buf) {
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
    ctx.frame.pstate = get(f, SC_PSTATE) & user_pstate(); // EL0, nothing masked
    thread::set_blocked(get(f, UC_SIGMASK));
    Ok(ctx.frame.x[0]) // the result written over x0 is its own
}

/// The PSTATE bits a program's frame may set: its flags (NZCV), and DIT
/// and SSBS where `hwcaps` tells programs they have them (the bits are
/// reserved otherwise). Anything else (the exception level, masked
/// interrupts) stays the kernel's.
fn user_pstate() -> u64 {
    const NZCV: u64 = 0xf000_0000;
    const DIT: u64 = 1 << 24;
    const SSBS: u64 = 1 << 12;
    let (hw, _) = super::hwcaps();
    let has = |bit: u32| hw & (1 << bit) != 0;
    NZCV | if has(24) { DIT } else { 0 } | if has(28) { SSBS } else { 0 }
}
