//! The x86_64 signal frame (`crate::signal`): as Linux lays it out.
//!
//! From the handler's stack pointer up:
//! - the return address, where the handler's `ret` goes: the restorer
//!   the program gave (`SA_RESTORER`, as every libc does) or, with none,
//!   a trampoline in the frame;
//! - the `ucontext`: flags, link, stack, the `sigcontext` (r8..r15, rdi,
//!   rsi, rbp, rbx, rdx, rax, rcx, rsp, rip, rflags, segments, error,
//!   trap number, old mask, cr2, a pointer to the FP state, reserved), and
//!   the blocked signals;
//! - `siginfo` (128 bytes), then the trampoline;
//! - above, 64-byte aligned, the FP state as `xsave` writes it, marked
//!   with `fpx_sw_bytes` as Linux marks it, and below the old stack
//!   pointer's red zone (128 bytes).

use crate::process::Label;
use crate::signal::{copy_in, copy_out};
use crate::simd::{self, FpState};
use crate::syscall::{Ctx, Errno, SysResult};
use crate::thread;
use crate::trap::TrapFrame;

const UC: usize = 8;
const SC: usize = UC + 40;
const UC_SIGMASK: usize = UC + 296;
const INFO: usize = UC + 304;
const TRAMPOLINE: usize = INFO + 128;
const FRAME_SIZE: usize = TRAMPOLINE + 16;
/// `mov eax, 15` (`rt_sigreturn`); `syscall`.
const TRAMPOLINE_CODE: [u8; 7] = [0xb8, 0x0f, 0, 0, 0, 0x0f, 0x05];

/// The `sigcontext`'s registers, in its order, by offset from [`SC`].
const R8: usize = 0;
const RDI: usize = 64;
const RSI: usize = 72;
const RBP: usize = 80;
const RBX: usize = 88;
const RDX: usize = 96;
const RAX: usize = 104;
const RCX: usize = 112;
const RSP: usize = 120;
const RIP: usize = 128;
const RFLAGS: usize = 136;
const SEGMENTS: usize = 144;
const TRAPNO: usize = 160;
const OLDMASK: usize = 168;
const FPSTATE: usize = 184;

/// The FP state: `xsave`'s area, then `FP_XSTATE_MAGIC2`.
const FP_SIZE: usize = size_of::<FpState>();
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;
const FP_XSTATE_MAGIC2: u32 = 0x4650_5845;
/// `uc_flags`: `UC_FP_XSTATE`, `UC_SIGCONTEXT_SS`.
const UC_FLAGS: u64 = 0x3;
/// The flags a frame may give back (Linux's `FIX_EFLAGS`): arithmetic,
/// direction, trap, resume and alignment check, not interrupts or I/O
/// privilege.
const FIX_EFLAGS: u64 = 0x5_0dd5;

fn put(frame: &mut [u8], at: usize, v: u64) {
    frame[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn get(frame: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(frame[at..at + 8].try_into().unwrap())
}

/// The general registers the `sigcontext` holds, with their offsets.
fn registers(f: &TrapFrame) -> [(usize, u64); 15] {
    [
        (R8, f.r8),
        (R8 + 8, f.r9),
        (R8 + 16, f.r10),
        (R8 + 24, f.r11),
        (R8 + 32, f.r12),
        (R8 + 40, f.r13),
        (R8 + 48, f.r14),
        (R8 + 56, f.r15),
        (RDI, f.rdi),
        (RSI, f.rsi),
        (RBP, f.rbp),
        (RBX, f.rbx),
        (RDX, f.rdx),
        (RAX, f.rax),
        (RCX, f.rcx),
    ]
}

/// Writes signal `sig`'s frame below the thread's stack (the registers in
/// `frame`, its FP/SIMD registers, the signals `blocked`), and sets
/// `frame` to enter `handler`, returning to `restorer` (or, with none, to
/// a trampoline in the frame). False if the frame couldn't be written (no
/// stack left).
pub(crate) fn enter_handler(
    frame: &mut TrapFrame,
    sig: u32,
    blocked: u64,
    handler: u64,
    restorer: Option<u64>,
) -> bool {
    // The program's rsp: wrapping, so one near 0 gives an address no
    // program has, which the copies below refuse.
    let below_red_zone = frame.rsp.wrapping_sub(128);
    let fp_at = below_red_zone.wrapping_sub((FP_SIZE + 4) as u64) & !63;
    // At the handler's entry, rsp + 8 is 16-byte aligned, as after a call.
    let base = (fp_at.wrapping_sub(FRAME_SIZE as u64) & !15).wrapping_sub(8);

    let mut fp = FpState::ZERO;
    simd::save_program(&mut fp);
    let b = &mut fp.bytes;
    b[464..468].copy_from_slice(&FP_XSTATE_MAGIC1.to_le_bytes());
    b[468..472].copy_from_slice(&(FP_SIZE as u32 + 4).to_le_bytes()); // extended_size
    b[472..480].copy_from_slice(&super::xcr0().to_le_bytes()); // xfeatures
    b[480..484].copy_from_slice(&(FP_SIZE as u32).to_le_bytes()); // xstate_size
    let mut fp_area = [0u8; FP_SIZE + 4];
    fp_area[..FP_SIZE].copy_from_slice(b);
    fp_area[FP_SIZE..].copy_from_slice(&FP_XSTATE_MAGIC2.to_le_bytes());

    let mut buf = [0u8; FRAME_SIZE];
    let f = &mut buf[..];
    put(f, UC, UC_FLAGS);
    put(f, UC + 16 + 8, 2); // uc_stack.ss_flags = SS_DISABLE
    for (at, v) in registers(frame) {
        put(f, SC + at, v);
    }
    put(f, SC + RSP, frame.rsp);
    put(f, SC + RIP, frame.rip);
    put(f, SC + RFLAGS, frame.rflags);
    put(f, SC + SEGMENTS, frame.cs | frame.ss << 48); // cs, gs, fs, ss: 16 bits each
    put(f, SC + TRAPNO, if frame.vector < 32 { frame.vector } else { 0 });
    put(f, SC + OLDMASK, blocked);
    put(f, SC + FPSTATE, fp_at);
    put(f, UC_SIGMASK, blocked);
    f[INFO..INFO + 4].copy_from_slice(&sig.to_le_bytes()); // si_signo
    f[TRAMPOLINE..TRAMPOLINE + TRAMPOLINE_CODE.len()].copy_from_slice(&TRAMPOLINE_CODE);
    let restorer = restorer.unwrap_or(base + TRAMPOLINE as u64);
    put(f, 0, restorer);
    if !copy_out(fp_at, &fp_area) || !copy_out(base, f) {
        return false;
    }
    frame.rdi = sig as u64;
    frame.rsi = base + INFO as u64;
    frame.rdx = base + UC as u64;
    frame.rax = 0;
    frame.rsp = base;
    frame.rip = handler;
    frame.rflags &= !(1 << 10 | 1 << 8); // DF and TF off, as Linux
    true
}

/// `rt_sigreturn()`: back from a handler, its `ucontext` at the stack
/// pointer (the handler's `ret` took the return address). The registers,
/// FP state and blocked signals the frame holds come back, the flags only
/// those a program may set. `EFAULT` ends the process (`SIGSEGV`), as
/// Linux would.
pub fn rt_sigreturn(ctx: &mut Ctx<'_>) -> SysResult {
    let base = ctx.frame.rsp.wrapping_sub(8); // as in `enter_handler`
    let p = ctx.caller();
    let mut buf = [0u8; INFO];
    if !copy_in(base, &mut buf) {
        crate::klog!(
            "{}rt_sigreturn: no signal frame at rsp {:#x}; ending the process",
            Label,
            ctx.frame.rsp
        );
        p.kill(11);
        return Err(Errno::EFAULT);
    }
    let f = &buf[..];
    let fp_at = get(f, SC + FPSTATE);
    let mut fp = FpState::ZERO;
    if fp_at != 0 {
        if !copy_in(fp_at, &mut fp.bytes) {
            crate::klog!(
                "{}rt_sigreturn: no FP state at {:#x}; ending the process",
                Label,
                fp_at
            );
            p.kill(11);
            return Err(Errno::EFAULT);
        }
        sanitize(&mut fp);
    }
    simd::load_program(&fp);
    let fr = &mut *ctx.frame;
    let [r8, r9, r10, r11, r12, r13, r14, r15, rdi, rsi, rbp, rbx, rdx, rax, rcx] =
        registers(fr).map(|(at, _)| get(f, SC + at));
    (fr.r8, fr.r9, fr.r10, fr.r11, fr.r12, fr.r13, fr.r14, fr.r15) =
        (r8, r9, r10, r11, r12, r13, r14, r15);
    (fr.rdi, fr.rsi, fr.rbp, fr.rbx, fr.rdx, fr.rax, fr.rcx) = (rdi, rsi, rbp, rbx, rdx, rax, rcx);
    fr.rsp = get(f, SC + RSP);
    fr.rip = get(f, SC + RIP);
    fr.rflags = (fr.rflags & !FIX_EFLAGS) | (get(f, SC + RFLAGS) & FIX_EFLAGS);
    thread::set_blocked(get(f, UC_SIGMASK));
    Ok(fr.rax) // the result written over rax is its own
}

/// Makes an FP state a program gave safe to load: `xrstor` faults (in the
/// kernel) on reserved MXCSR bits, components the kernel didn't enable,
/// the compacted form, or reserved header bytes.
fn sanitize(fp: &mut FpState) {
    let mut mine = FpState::ZERO;
    simd::save_program(&mut mine);
    let mask = match u32::from_le_bytes(mine.bytes[28..32].try_into().unwrap()) {
        0 => 0xffbf,
        m => m,
    };
    let b = &mut fp.bytes;
    let mxcsr = u32::from_le_bytes(b[24..28].try_into().unwrap()) & mask;
    b[24..28].copy_from_slice(&mxcsr.to_le_bytes());
    let bv = u64::from_le_bytes(b[512..520].try_into().unwrap()) & super::xcr0();
    b[512..520].copy_from_slice(&bv.to_le_bytes());
    b[520..576].fill(0); // XCOMP_BV and the reserved bytes
}
