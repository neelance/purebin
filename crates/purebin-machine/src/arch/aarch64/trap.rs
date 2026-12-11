//! Exception vectors, trap frames, entering user mode, and fault reports.

use core::arch::{asm, global_asm};
use core::fmt;

use crate::cores;
use crate::process::{Addr, Label};
use crate::simd::FpState;
use crate::line::Line;
use crate::{domain, exit, irq, klog, kstack, mmu, process, simd, syscall, thread};

/// The signals a program's fault kills it with, as Linux's.
const SIGILL: u32 = 4;
const SIGTRAP: u32 = 5;
const SIGBUS: u32 = 7;
const SIGSEGV: u32 = 11;

/// Registers saved on every exception. Layout is shared with the assembly below.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TrapFrame {
    /// x0..x30
    pub x: [u64; 31],
    /// The program's stack pointer (SP_EL0).
    pub sp: u64,
    /// Where execution resumes (ELR_EL1).
    pub pc: u64,
    /// Saved processor state (SPSR_EL1).
    pub pstate: u64,
}

const FRAME_SIZE: usize = size_of::<TrapFrame>();
const _: () = assert!(FRAME_SIZE == 272);

impl TrapFrame {
    /// Every register zero (a frame not yet in use).
    pub const ZERO: TrapFrame = TrapFrame {
        x: [0; 31],
        sp: 0,
        pc: 0,
        pstate: 0,
    };
}

/// What the rest of the kernel reads and writes of a frame: Linux's
/// AArch64 syscall convention (`svc #0`, the number in x8, arguments in
/// x0..x5, the result in x0).
impl TrapFrame {
    /// A program's registers at its start: all zero (x0 = 0: no rtld
    /// fini) but `pc` and `sp`.
    pub fn entry(pc: u64, sp: u64) -> TrapFrame {
        TrapFrame {
            sp,
            pc,
            ..TrapFrame::default()
        }
    }

    pub fn sp(&self) -> u64 {
        self.sp
    }

    pub fn set_sp(&mut self, sp: u64) {
        self.sp = sp;
    }

    /// The syscall's number.
    pub fn syscall_nr(&self) -> usize {
        self.x[8] as usize
    }

    /// The syscall's six arguments.
    pub fn syscall_args(&self) -> [u64; 6] {
        [self.x[0], self.x[1], self.x[2], self.x[3], self.x[4], self.x[5]]
    }

    /// The syscall's result, as the program sees it.
    pub fn result(&self) -> u64 {
        self.x[0]
    }

    pub fn set_result(&mut self, v: u64) {
        self.x[0] = v;
    }

    /// What the result overwrites (x0, the first argument): kept by a
    /// thread blocked in the syscall, for [`restart_syscall`](Self::restart_syscall).
    pub fn syscall_clobbered(&self) -> u64 {
        self.x[0]
    }

    /// Makes the syscall happen again when the program resumes:
    /// `clobbered` back in x0, and the pc back at the `svc`.
    pub fn restart_syscall(&mut self, clobbered: u64) {
        self.x[0] = clobbered;
        self.pc -= 4;
    }

    /// Where the syscall's instruction is (ELR points after it).
    pub fn syscall_pc(&self) -> u64 {
        self.pc - 4
    }

    /// Where the trap happened and who called it, for reports:
    /// `pc <function+offset>, lr(x30) <...>`.
    pub fn at_syscall(&self) -> At {
        At(self.syscall_pc(), self.x[30])
    }
}

/// [`TrapFrame::at_syscall`]: the pc, and the link register (usually
/// the libc wrapper's caller: why the program makes this call).
pub struct At(pub u64, pub u64);

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pc {}, lr(x30) {}", Addr(self.0), Addr(self.1))
    }
}

global_asm!(
    r#"
.section .text.vectors, "ax"
.balign 0x800
.global __purebin_vectors
__purebin_vectors:
.irp kind, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
.balign 0x80
.if \kind >= 4 && \kind < 8
    // Taken in the kernel (always fatal): onto the core's emergency
    // stack, in case this is a stack overflow into the guard page. The
    // kernel's sp is kept for the report; x0 and x1 go through two
    // registers of the program's (TPIDRRO_EL0 and SP_EL0), as this never
    // returns to it. TPIDR_EL1 holds the core's index (cores.rs).
    msr     tpidrro_el0, x0
    msr     sp_el0, x1
    mrs     x0, tpidr_el1
    adrp    x1, __purebin_fault_sp
    add     x1, x1, :lo12:__purebin_fault_sp
    add     x1, x1, x0, lsl #3
    mov     x0, sp
    str     x0, [x1]
    mrs     x0, tpidr_el1
    adrp    x1, __purebin_emergency_stack
    add     x1, x1, :lo12:__purebin_emergency_stack
    add     x0, x1, x0, lsl #14
    add     x0, x0, #0x4000
    mov     sp, x0
    mrs     x0, tpidrro_el0
    mrs     x1, sp_el0
.endif
    sub     sp, sp, #272
    stp     x0, x1, [sp, #0]
    mov     x0, #\kind
    b       __purebin_trap_entry
.endr

__purebin_trap_entry:
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    str     x30, [sp, #240]
    mrs     x10, sp_el0
    mrs     x11, elr_el1
    mrs     x12, spsr_el1
    str     x10, [sp, #248]
    str     x11, [sp, #256]
    str     x12, [sp, #264]
.if {every_trap}
    // fp_every_trap: the program's FP/SIMD registers too, in the core's
    // area (simd.rs).
    mov     x20, x0
    mrs     x1, tpidr_el1
    mov     x2, #{fp_size}
    adrp    x0, {trap_fp}
    add     x0, x0, :lo12:{trap_fp}
    madd    x0, x1, x2, x0
    bl      __purebin_fp_save
    mov     x0, x20
.endif
    mov     x1, sp
    bl      __purebin_trap

// Expects sp to point at a TrapFrame; restores it and returns from the exception.
.global __purebin_restore
__purebin_restore:
.if {every_trap}
    mrs     x1, tpidr_el1
    mov     x2, #{fp_size}
    adrp    x0, {trap_fp}
    add     x0, x0, :lo12:{trap_fp}
    madd    x0, x1, x2, x0
    bl      __purebin_fp_load
.endif
    ldr     x10, [sp, #248]
    ldr     x11, [sp, #256]
    ldr     x12, [sp, #264]
    msr     sp_el0, x10
    msr     elr_el1, x11
    msr     spsr_el1, x12
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    ldr     x30, [sp, #240]
    ldp     x0, x1, [sp, #0]
    add     sp, sp, #272
    eret
"#,
    every_trap = const simd::EVERY_TRAP as u8,
    trap_fp = sym simd::__purebin_trap_fp,
    fp_size = const size_of::<FpState>(),
);

/// What a core starting with PSCI `CPU_ON` gets in x0 (`boot`): its
/// stack's start below the frame [`enter_user`] writes, and its index in
/// the low 12 bits.
pub(crate) fn start_context(core: usize) -> u64 {
    ((kstack::stack_top(core) - 4096) | core) as u64
}

/// Installs the exception vectors on the boot core, and paints its stack.
pub fn init() {
    let sp: usize;
    // SAFETY: reading the stack pointer has no effect.
    unsafe { asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    kstack::paint_boot(sp);
    init_core();
}

/// Installs the exception vectors on the calling core.
pub(crate) fn init_core() {
    unsafe extern "C" {
        static __purebin_vectors: u8;
    }
    // SAFETY: `__purebin_vectors` is the vector table (2 KiB-aligned, in
    // the assembly above), its handlers expecting this kernel's trap stack.
    unsafe {
        asm!("msr vbar_el1, {}", "isb", in(reg) &raw const __purebin_vectors, options(nostack))
    };
}

/// Starts executing the program with the given registers on the calling
/// core, without the kernel lock. Never returns: from here on the kernel
/// only runs inside traps.
pub fn enter_user(frame: TrapFrame) -> ! {
    // SAFETY: the frame goes at the top of the core's trap stack, where
    // `__purebin_restore` expects it; the kernel's current stack is
    // abandoned (never returns), and from here every trap starts on the
    // trap stack.
    unsafe {
        let top = kstack::stack_top(cores::index());
        let slot = (top - FRAME_SIZE) as *mut TrapFrame;
        slot.write(frame);
        asm!("mov sp, {}", "b __purebin_restore", in(reg) slot, options(noreturn));
    }
}

const KIND_NAMES: [&str; 16] = [
    "sync (EL1, SP0)",
    "IRQ (EL1, SP0)",
    "FIQ (EL1, SP0)",
    "SError (EL1, SP0)",
    "sync (kernel)",
    "IRQ (kernel)",
    "FIQ (kernel)",
    "SError (kernel)",
    "sync (program)",
    "IRQ (program)",
    "FIQ (program)",
    "SError (program)",
    "sync (AArch32)",
    "IRQ (AArch32)",
    "FIQ (AArch32)",
    "SError (AArch32)",
];

const EC_SVC64: u64 = 0x15;

/// Every exception: a program's synchronous exception or interrupt goes on
/// to [`program_trap`], anything else is fatal ([`fatal_trap`]).
#[unsafe(no_mangle)]
extern "C" fn __purebin_trap(kind: u64, frame: &mut TrapFrame) {
    let esr: u64;
    let far: u64;
    // SAFETY: reading the syndrome and fault address registers has no
    // effect.
    unsafe {
        asm!("mrs {}, esr_el1", out(reg) esr, options(nomem, nostack));
        asm!("mrs {}, far_el1", out(reg) far, options(nomem, nostack));
    }
    match kind {
        8 | 9 => program_trap(kind, esr, far, frame),
        _ => fatal_trap(kind, esr, far, frame),
    }
}

/// An exception taken in the kernel, or one a program can't cause but
/// did (FIQ, SError, AArch32): reported, then the kernel exits. It takes
/// no lock: the core may hold any (a fault in kernel code), and waiting
/// for one it holds would hang instead of reporting.
fn fatal_trap(kind: u64, esr: u64, far: u64, frame: &mut TrapFrame) -> ! {
    if kind == 4 {
        // The frame's sp is the program's (SP_EL0): report the kernel's.
        let mut f = *frame;
        // SAFETY: the vectors' kernel-fault path stored the kernel's sp
        // in `__purebin_fault_sp` before calling here.
        f.sp = unsafe { (&raw const kstack::__purebin_fault_sp[cores::index()]).read_volatile() };
        report_fault("KERNEL FAULT", esr, far, &f);
    } else {
        klog!(
            "unexpected exception: {} (esr {esr:#x})",
            KIND_NAMES[kind as usize & 15]
        );
    }
    exit(crate::KERNEL_PANIC_EXIT_CODE)
}

/// A program's synchronous exception (8: a syscall, a fault) or interrupt
/// (9), under its domain's lock: the kernel lock for the default domain.
/// A handler that needs the kernel lock as well takes it
/// (`syscall::dispatch`).
fn program_trap(kind: u64, esr: u64, far: u64, frame: &mut TrapFrame) {
    domain::enter(thread::current_domain());
    match kind {
        // Its process ended meanwhile, by another core: on to another
        // thread.
        8 if thread::current_gone() => thread::schedule_if_needed(frame),
        8 if (esr >> 26) & 0x3f == EC_SVC64 => syscall::dispatch(frame),
        // First touch of a demand-zero page (anonymous mmap): map it and retry.
        8 if is_translation_fault(esr) && mmu::fault_in(far as usize) => {}
        // First write to a shared page (embedded code or data): copy it and retry.
        8 if is_permission_fault(esr) && mmu::copy_on_write(far as usize) => {}
        // A fault: its process is killed by the signal Linux would send
        // (its handlers aren't run). That ends the process only: the
        // kernel's exit code comes from its jobs, which may be that
        // process's status, a graph's run that failed, or neither.
        8 => {
            let signal = report_fault("program crashed", esr, far, frame);
            // Ending a process needs the kernel lock; while this waited
            // for it, another core may have ended the process already.
            if domain::upgrade() || !thread::current_gone() {
                process::current_process().kill(signal);
            }
            thread::schedule_if_needed(frame);
        }
        // An interrupt while a program ran (the kernel runs with them masked).
        _ => irq::handle(frame),
    }
    // The timer is armed for the slice's end or this core's earliest
    // deadline. Only a switch starts a slice or adds a deadline (a thread
    // blocks on its own core, which then switches), and it arms the timer
    // itself. Anything else that touched the timer (its interrupt, a wait
    // for a lock, `irq::drain`) leaves it unkept: armed again here. A
    // timer that goes off early (a deadline gone, a slice renewed) is armed
    // again then.
    if !irq::timer_kept() {
        thread::arm_timer();
    }
    domain::leave();
}

/// Instruction or data abort from EL0 because the page isn't mapped.
fn is_translation_fault(esr: u64) -> bool {
    let ec = (esr >> 26) & 0x3f;
    matches!(ec, 0x20 | 0x24) && (esr & 0x3f) >> 2 == 0b0001
}

/// Data abort from EL0 because the page is read-only.
fn is_permission_fault(esr: u64) -> bool {
    let ec = (esr >> 26) & 0x3f;
    ec == 0x24 && (esr & 0x3f) >> 2 == 0b0011
}

/// Logs a decoded fault and returns the signal Linux would send for it.
fn report_fault(what: &str, esr: u64, far: u64, f: &TrapFrame) -> u32 {
    let ec = (esr >> 26) & 0x3f;
    let iss = esr & 0x1ff_ffff;
    // A program's fault is the current program's. A kernel fault may be in
    // an idle hook or the exit path: name the last program that ran.
    let in_kernel = what == "KERNEL FAULT";
    if in_kernel {
        klog!("{what}: {}", Esr(esr));
        klog!(
            "  (last program to run: {})",
            process::try_current_process().map_or("none", |p| p.name())
        );
    } else {
        klog!("{}{what}: {}", Label, Esr(esr));
    }
    let is_abort = matches!(ec, 0x20 | 0x21 | 0x24 | 0x25);
    if is_abort {
        klog!("  fault address {far:#x}");
        if mmu::is_stack_guard(far as usize) {
            klog!("  KERNEL STACK OVERFLOW: that's a guard page below a kernel stack");
        }
    }
    let sp = if in_kernel { "kernel sp" } else { "sp" };
    klog!(
        "  pc {}  {sp} {:#x}  lr(x30) {}",
        Addr(f.pc),
        f.sp,
        Addr(f.x[30])
    );
    for row in 0..8 {
        let r = row * 4;
        let regs = &f.x[r..(r + 4).min(31)];
        let mut line = Line::new();
        for (i, v) in regs.iter().enumerate() {
            let sep = if i == 0 { "" } else { "  " };
            let _ =
                fmt::Write::write_fmt(&mut line, format_args!("{sep}x{:<2} {:#018x}", r + i, v));
        }
        klog!("  {}", line.as_str());
    }
    match ec {
        0x00 | 0x0e | 0x18 => SIGILL,
        0x22 | 0x26 => SIGBUS,
        0x24 | 0x25 if iss & 0x3f == 0x21 => SIGBUS,
        0x3c => SIGTRAP,
        _ => SIGSEGV,
    }
}

/// Human-readable ESR_EL1 decoding.
pub struct Esr(pub u64);

impl fmt::Display for Esr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ec = (self.0 >> 26) & 0x3f;
        let iss = self.0 & 0x1ff_ffff;
        let name = match ec {
            0x00 => "undefined instruction",
            0x01 => "WFI/WFE trapped",
            0x07 => "FP/SIMD access trapped",
            0x0e => "illegal execution state",
            0x15 => "syscall (SVC)",
            0x18 => "system register access trapped (MRS/MSR)",
            0x20 | 0x21 => "instruction abort",
            0x22 => "PC alignment fault",
            0x24 | 0x25 => "data abort",
            0x26 => "SP alignment fault",
            0x2c => "floating-point exception",
            0x30..=0x35 => "debug exception",
            0x3c => "BRK instruction",
            _ => "unrecognized exception",
        };
        write!(f, "{name}")?;
        if matches!(ec, 0x24 | 0x25) {
            let write = iss & (1 << 6) != 0;
            write!(f, " ({})", if write { "write" } else { "read" })?;
        }
        if matches!(ec, 0x20 | 0x21 | 0x24 | 0x25) {
            let fsc = iss & 0x3f;
            let level = fsc & 3;
            match fsc >> 2 {
                0b0000 => write!(f, ", address size fault at level {level}")?,
                0b0001 => write!(
                    f,
                    ", translation fault at level {level} (address not mapped)"
                )?,
                0b0010 => write!(f, ", access flag fault at level {level}")?,
                0b0011 => write!(f, ", permission fault at level {level}")?,
                _ if fsc == 0x21 => write!(f, ", alignment fault")?,
                _ if fsc == 0x10 => write!(f, ", synchronous external abort")?,
                _ => write!(f, ", fault status {fsc:#x}")?,
            }
        }
        if ec == 0x18 {
            // ISS: Op0 [21:20], Op2 [19:17], Op1 [16:14], CRn [13:10], Rt [9:5], CRm [4:1], dir [0]
            let (op0, op2, op1) = ((iss >> 20) & 3, (iss >> 17) & 7, (iss >> 14) & 7);
            let (crn, crm, rt) = ((iss >> 10) & 0xf, (iss >> 1) & 0xf, (iss >> 5) & 0x1f);
            let dir = if iss & 1 != 0 {
                "mrs (read)"
            } else {
                "msr (write)"
            };
            write!(f, ": {dir} S{op0}_{op1}_C{crn}_C{crm}_{op2} via x{rt}")?;
        }
        write!(f, " [esr {:#x}]", self.0)
    }
}
