//! Interrupts, exceptions and syscalls: the descriptor tables, trap
//! frames, entering user mode, and fault reports.
//!
//! Every entry builds the same [`TrapFrame`] at the top of the core's
//! kernel stack: an interrupt or exception from a program (the CPU
//! switches to the stack in the core's TSS, `rsp0`), or a `syscall`
//! (the entry switches to it itself, through the core's [`PerCore`]).
//! Entries from a program swap GS (`swapgs`) to the kernel's, whose base
//! is the core's [`PerCore`]. The kernel runs with interrupts off; one
//! taken while it waits ([`super::wait_for_interrupt`]) is only noted
//! ([`kernel_interrupt`]). An exception in the kernel is fatal; a double
//! fault (a kernel stack overflow) runs on the core's emergency stack
//! (the TSS's IST 1).

use core::arch::{asm, global_asm};
use core::fmt;

use super::{PER_CORE, PerCore, cpuid, rdmsr, wrmsr};
use crate::cores::{self, MAX_CORES};
use crate::line::Line;
use crate::process::{Addr, Label};
use crate::simd::{self, FpState};
use crate::{domain, exit, irq, klog, kstack, mmu, process, syscall, thread};

/// The signals a program's fault kills it with, as Linux's.
const SIGTRAP: u32 = 5;
const SIGILL: u32 = 4;
const SIGBUS: u32 = 7;
const SIGFPE: u32 = 8;
const SIGSEGV: u32 = 11;

/// The frame's "vector" for a syscall (`syscall`, not an interrupt).
const SYSCALL: u64 = 256;
const PAGE_FAULT: u64 = 14;
const DOUBLE_FAULT: u64 = 8;
/// The local APIC's spurious interrupt (`irq`): no end of interrupt.
pub(crate) const SPURIOUS: u64 = 0xff;

const KERNEL_CS: u64 = 0x08;
const KERNEL_DS: u64 = 0x10;
const USER_DS: u64 = 0x18 | 3;
const USER_CS: u64 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;

/// Registers saved on every trap. Layout is shared with the assembly
/// below: the general registers it pushes, the vector and error code,
/// and what the CPU pushes (or the `syscall` entry, as it would).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TrapFrame {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    /// The interrupt or exception vector, or [`SYSCALL`].
    pub vector: u64,
    /// The exception's error code (0 where it has none).
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

pub(crate) const FRAME_SIZE: usize = size_of::<TrapFrame>();
const _: () = assert!(FRAME_SIZE == 176);

impl TrapFrame {
    /// Every register zero (a frame not yet in use).
    // SAFETY: all fields are integers, for which zero is valid.
    pub const ZERO: TrapFrame = unsafe { core::mem::zeroed() };
}

/// What the rest of the kernel reads and writes of a frame: Linux's
/// x86_64 syscall convention (`syscall`, the number in rax, arguments in
/// rdi, rsi, rdx, r10, r8, r9, the result in rax).
impl TrapFrame {
    /// A program's registers at its start: all zero (rdx = 0: no rtld
    /// fini) but `pc` and `sp`, in user mode with interrupts on.
    pub fn entry(pc: u64, sp: u64) -> TrapFrame {
        TrapFrame {
            rip: pc,
            rsp: sp,
            cs: USER_CS,
            ss: USER_DS,
            rflags: 0x202,
            vector: SYSCALL,
            ..TrapFrame::default()
        }
    }

    pub fn sp(&self) -> u64 {
        self.rsp
    }

    pub fn set_sp(&mut self, sp: u64) {
        self.rsp = sp;
    }

    /// The syscall's number.
    pub fn syscall_nr(&self) -> usize {
        self.rax as usize
    }

    /// The syscall's six arguments.
    pub fn syscall_args(&self) -> [u64; 6] {
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9]
    }

    /// The syscall's result, as the program sees it.
    pub fn result(&self) -> u64 {
        self.rax
    }

    pub fn set_result(&mut self, v: u64) {
        self.rax = v;
    }

    /// What the result overwrites (rax, the syscall's number): kept by a
    /// thread blocked in the syscall, for [`restart_syscall`](Self::restart_syscall).
    pub fn syscall_clobbered(&self) -> u64 {
        self.rax
    }

    /// Makes the syscall happen again when the program resumes: its
    /// number back in rax, and rip back at the `syscall` (2 bytes).
    pub fn restart_syscall(&mut self, clobbered: u64) {
        self.rax = clobbered;
        self.rip -= 2;
    }

    /// Where the syscall's instruction is (rip points after it).
    pub fn syscall_pc(&self) -> u64 {
        self.rip - 2
    }

    /// Where the trap happened, for reports: `pc <function+offset>`.
    pub fn at_syscall(&self) -> At {
        At(self.syscall_pc())
    }
}

/// [`TrapFrame::at_syscall`]: the pc (x86_64 has no link register).
pub struct At(pub u64);

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pc {}", Addr(self.0))
    }
}

global_asm!(
    r#"
.section .text.vectors, "ax"
// One stub per vector, 16 bytes apart (`init` fills the IDT from that):
// an error code of 0 where the CPU pushes none, then the vector.
.balign 16
.global __purebin_isr_base
__purebin_isr_base:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255
.balign 16
.if \n == 8 || \n == 10 || \n == 11 || \n == 12 || \n == 13 || \n == 14 || \n == 17 || \n == 21 || \n == 29 || \n == 30
.else
    pushq   $0
.endif
    pushq   $\n
    jmp     __purebin_trap_entry
.endr

// A program's `syscall`: rcx holds its rip, r11 its rflags, interrupts
// are off (FMASK). Onto the core's kernel stack, with the frame the CPU
// would have pushed for an interrupt.
.balign 16
.global __purebin_syscall
__purebin_syscall:
    swapgs
    movq    %rsp, %gs:16
    movq    %gs:8, %rsp
    pushq   ${user_ds}
    pushq   %gs:16
    pushq   %r11
    pushq   ${user_cs}
    pushq   %rcx
    pushq   $0
    pushq   ${syscall}
    jmp     __purebin_trap_saved

__purebin_trap_entry:
    testb   $3, 24(%rsp)            // the interrupted cs: from a program?
    jz      __purebin_trap_saved
    swapgs
__purebin_trap_saved:
    pushq   %r15
    pushq   %r14
    pushq   %r13
    pushq   %r12
    pushq   %r11
    pushq   %r10
    pushq   %r9
    pushq   %r8
    pushq   %rbp
    pushq   %rdi
    pushq   %rsi
    pushq   %rdx
    pushq   %rcx
    pushq   %rbx
    pushq   %rax
    movq    %rsp, %rdi
    cld
    call    __purebin_trap

// Back to what the frame at the stack pointer says.
.global __purebin_restore
__purebin_restore:
    popq    %rax
    popq    %rbx
    popq    %rcx
    popq    %rdx
    popq    %rsi
    popq    %rdi
    popq    %rbp
    popq    %r8
    popq    %r9
    popq    %r10
    popq    %r11
    popq    %r12
    popq    %r13
    popq    %r14
    popq    %r15
    addq    $16, %rsp               // vector and error code
    testb   $3, 8(%rsp)             // to a program?
    jz      1f
    swapgs
1:  iretq
"#,
    user_ds = const USER_DS,
    user_cs = const USER_CS,
    syscall = const SYSCALL,
    options(att_syntax)
);

/// An interrupt gate: the handler's address, the kernel's code segment,
/// an IST index (0: none), the privilege a program needs to `int` it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_lo: u16,
    selector: u16,
    ist: u8,
    attr: u8,
    offset_mid: u16,
    offset_hi: u32,
    zero: u32,
}

static mut IDT: [Gate; 256] = [Gate {
    offset_lo: 0,
    selector: 0,
    ist: 0,
    attr: 0,
    offset_mid: 0,
    offset_hi: 0,
    zero: 0,
}; 256];

/// A core's task state segment: its kernel stack (`rsp0`) and its
/// emergency stack (IST 1).
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Tss {
    _reserved0: u32,
    rsp: [u64; 3],
    _reserved1: u64,
    ist: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    iomap: u16,
}

const _: () = assert!(size_of::<Tss>() == 104);

static mut TSS: [Tss; MAX_CORES] = [Tss {
    _reserved0: 0,
    rsp: [0; 3],
    _reserved1: 0,
    ist: [0; 7],
    _reserved2: 0,
    _reserved3: 0,
    iomap: 104, // no I/O bitmap: a program's `in`/`out` faults
}; MAX_CORES];

/// Each core's GDT: null, kernel code and data, user data and code (in
/// the order `sysret` needs), and the core's TSS (two entries).
static mut GDT: [[u64; 7]; MAX_CORES] = [[0; 7]; MAX_CORES];

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u64,
}

/// Fills the IDT (once, on the boot core), paints the boot core's stack,
/// and sets up the boot core ([`init_core`]). After `kstack::alloc_stacks`.
pub fn init() {
    unsafe extern "C" {
        static __purebin_isr_base: u8;
    }
    let base = &raw const __purebin_isr_base as u64;
    // SAFETY: boot, one core: no other reference to IDT.
    let idt = unsafe { &mut *core::ptr::addr_of_mut!(IDT) };
    for (n, gate) in idt.iter_mut().enumerate() {
        let handler = base + 16 * n as u64;
        // A program may `int3` (breakpoint) and `into` (overflow): DPL 3.
        let dpl: u8 = if n == 3 || n == 4 { 3 } else { 0 };
        *gate = Gate {
            offset_lo: handler as u16,
            selector: KERNEL_CS as u16,
            ist: if n as u64 == DOUBLE_FAULT { 1 } else { 0 },
            attr: 0x8e | dpl << 5, // present, 64-bit interrupt gate
            offset_mid: (handler >> 16) as u16,
            offset_hi: (handler >> 32) as u32,
            zero: 0,
        };
    }
    let sp: usize;
    // SAFETY: reading the stack pointer has no effect.
    unsafe { asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack)) };
    kstack::paint_boot(sp);
    init_core();
}

/// Sets up the calling core: its GDT and TSS (kernel stack, emergency
/// stack), the IDT, `syscall`'s entry, its GS base ([`PerCore`]), and the
/// FP/SIMD state programs use (x87, SSE, AVX if the CPU has it, saved
/// with `xsave`).
pub(crate) fn init_core() {
    unsafe extern "C" {
        fn __purebin_syscall();
    }
    let core = cores::index();
    let top = kstack::stack_top(core) as u64;
    // SAFETY: the calling core's own entries, written before it loads
    // them; nothing else touches them.
    let (tss, gdt, per) = unsafe {
        (
            &mut (*core::ptr::addr_of_mut!(TSS))[core],
            &mut (*core::ptr::addr_of_mut!(GDT))[core],
            &mut (*core::ptr::addr_of_mut!(PER_CORE))[core],
        )
    };
    tss.rsp[0] = top;
    tss.ist[0] = kstack::emergency_top(core) as u64;
    per.index = core as u64;
    per.kernel_sp = top;
    let tss_base = &raw const *tss as u64;
    *gdt = [
        0,
        0x00af_9a00_0000_ffff, // kernel code, 64-bit
        0x00cf_9200_0000_ffff, // kernel data
        0x00cf_f200_0000_ffff, // user data (DPL 3)
        0x00af_fa00_0000_ffff, // user code, 64-bit (DPL 3)
        103 | (tss_base & 0xff_ffff) << 16 | 0x89 << 40 | (tss_base >> 24 & 0xff) << 56,
        tss_base >> 32,
    ];
    let gdtr = Pointer {
        limit: (size_of::<[u64; 7]>() - 1) as u16,
        base: gdt.as_ptr() as u64,
    };
    let idtr = Pointer {
        limit: (size_of::<[Gate; 256]>() - 1) as u16,
        base: core::ptr::addr_of!(IDT) as u64,
    };
    // SAFETY: the tables just written, valid for this core for good; the
    // segment registers reloaded from them (cs by a far return); GS's
    // selector before its base (loading a selector clears the base).
    unsafe {
        asm!(
            "lgdt [{gdtr}]",
            "lidt [{idtr}]",
            "push {cs}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ss, {ds:x}",
            "mov ds, {ds:x}",
            "mov es, {ds:x}",
            "xor {tmp:e}, {tmp:e}",
            "mov fs, {tmp:x}",
            "mov gs, {tmp:x}",
            "ltr {tss:x}",
            gdtr = in(reg) &gdtr,
            idtr = in(reg) &idtr,
            cs = in(reg) KERNEL_CS,
            ds = in(reg) KERNEL_DS,
            tss = in(reg) TSS_SELECTOR,
            tmp = out(reg) _,
        );
    }
    const EFER: u32 = 0xC000_0080;
    const STAR: u32 = 0xC000_0081;
    const LSTAR: u32 = 0xC000_0082;
    const FMASK: u32 = 0xC000_0084;
    const GS_BASE: u32 = 0xC000_0101;
    const KERNEL_GS_BASE: u32 = 0xC000_0102;
    wrmsr(GS_BASE, per as *mut PerCore as u64);
    wrmsr(KERNEL_GS_BASE, 0); // the program's, until it sets one
    wrmsr(EFER, rdmsr(EFER) | 1); // SCE: `syscall`
    // `syscall`: cs = 0x08, ss = 0x10; `sysret` (unused) would take 0x18 + 16 and + 8.
    wrmsr(STAR, KERNEL_CS << 32 | (KERNEL_DS) << 48);
    wrmsr(LSTAR, __purebin_syscall as *const () as u64);
    wrmsr(FMASK, 0x4_7700); // IF, TF, DF, AC, NT off in the kernel
    // FP/SIMD for programs: CR0.MP and NE, not EM or TS; CR0.WP (the
    // kernel can't write read-only pages either); CR4.OSFXSR,
    // OSXMMEXCPT, OSXSAVE; XCR0 = x87 | SSE (| AVX).
    let avx = cpuid(1, 0).2 & (1 << 28) != 0;
    let xcr0: u64 = if avx { 0b111 } else { 0b11 };
    // SAFETY: control register bits for the FP state programs use and
    // write protection; nothing in the kernel depends on the old ones.
    unsafe {
        asm!(
            "mov {t}, cr0",
            "and {t}, ~0xc",
            "or {t}, 0x10022",
            "mov cr0, {t}",
            "mov {t}, cr4",
            "or {t}, 0x40600",
            "mov cr4, {t}",
            "xor ecx, ecx",
            "xsetbv",
            t = out(reg) _,
            out("ecx") _,
            in("eax") xcr0 as u32,
            in("edx") 0u32,
            options(nostack),
        );
    }
}

/// Starts executing the program with the given registers on the calling
/// core, without the kernel lock. Never returns: from here on the kernel
/// only runs inside traps.
pub fn enter_user(frame: TrapFrame) -> ! {
    // SAFETY: the frame goes at the top of the core's kernel stack, where
    // `__purebin_restore` expects it; the kernel's current stack is
    // abandoned (never returns), and from here every trap starts on the
    // kernel stack.
    unsafe {
        let top = kstack::stack_top(cores::index());
        let slot = (top - FRAME_SIZE) as *mut TrapFrame;
        slot.write(frame);
        asm!("mov rsp, {}", "jmp __purebin_restore", in(reg) slot, options(noreturn));
    }
}

/// Every trap: a program's goes on to [`program_trap`]; an interrupt
/// taken in the kernel is noted ([`kernel_interrupt`]); anything else in
/// the kernel is fatal ([`fatal_trap`]).
#[unsafe(no_mangle)]
extern "C" fn __purebin_trap(frame: &mut TrapFrame) {
    let v = frame.vector;
    if frame.cs & 3 == 0 {
        if (32..256).contains(&v) {
            return kernel_interrupt(v);
        }
        fatal_trap(frame);
    }
    if v == SPURIOUS {
        return;
    }
    if (32..256).contains(&v) {
        irq::eoi();
    }
    if simd::EVERY_TRAP {
        // SAFETY: the calling core's area, which nothing else uses.
        simd::save_program(unsafe { &mut (*core::ptr::addr_of_mut!(TRAP_FP))[cores::index()] });
    }
    program_trap(frame);
    if simd::EVERY_TRAP {
        // SAFETY: as above.
        simd::load_program(unsafe { &(*core::ptr::addr_of!(TRAP_FP))[cores::index()] });
    }
}

/// With `fp_every_trap`: where a trap keeps the program's FP/SIMD
/// registers (`simd` sees them in its own area, which this mirrors).
static mut TRAP_FP: [FpState; MAX_CORES] = [FpState::ZERO; MAX_CORES];

/// An interrupt taken while the kernel waited
/// ([`super::wait_for_interrupt`]): ended and noted for [`irq::drain`].
fn kernel_interrupt(v: u64) {
    if v != SPURIOUS {
        irq::eoi();
        irq::note(v);
    }
}

/// An exception taken in the kernel: reported, then the kernel exits. It
/// takes no lock: the core may hold any (a fault in kernel code), and
/// waiting for one it holds would hang instead of reporting.
fn fatal_trap(frame: &TrapFrame) -> ! {
    report_fault("KERNEL FAULT", frame);
    exit(crate::KERNEL_PANIC_EXIT_CODE)
}

/// A program's exception, syscall or interrupt, under its domain's lock:
/// the kernel lock for the default domain. A handler that needs the
/// kernel lock as well takes it (`syscall::dispatch`).
fn program_trap(frame: &mut TrapFrame) {
    domain::enter(thread::current_domain());
    let v = frame.vector;
    let error = frame.error;
    match v {
        // Its process ended meanwhile, by another core: on to another
        // thread.
        _ if (v < 32 || v == SYSCALL) && thread::current_gone() => {
            thread::schedule_if_needed(frame)
        }
        SYSCALL => syscall::dispatch(frame),
        // First touch of a demand-zero page (anonymous mmap): map it and
        // retry. First write to a shared page (embedded code or data):
        // copy it and retry.
        PAGE_FAULT if error & 1 == 0 && mmu::fault_in(cr2() as usize) => {}
        PAGE_FAULT if error & 3 == 3 && mmu::copy_on_write(cr2() as usize) => {}
        // A fault: its process is killed by the signal Linux would send
        // (its handlers aren't run). That ends the process only: the
        // kernel's exit code comes from its jobs.
        0..32 => {
            let signal = report_fault("program crashed", frame);
            // Ending a process needs the kernel lock; while this waited
            // for it, another core may have ended the process already.
            if domain::upgrade() || !thread::current_gone() {
                process::current_process().kill(signal);
            }
            thread::schedule_if_needed(frame);
        }
        // An interrupt while a program ran (the kernel runs with them off).
        _ => irq::handle(frame),
    }
    // As on AArch64: the timer is armed again unless only the scheduler
    // touched it since it armed it.
    if !irq::timer_kept() {
        thread::arm_timer();
    }
    domain::leave();
}

fn cr2() -> u64 {
    let v: u64;
    // SAFETY: reading CR2 has no effect.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack)) };
    v
}

const NAMES: [&str; 32] = [
    "divide error",
    "debug exception",
    "NMI",
    "breakpoint (int3)",
    "overflow (into)",
    "bound range exceeded",
    "invalid opcode",
    "device not available (FP)",
    "double fault",
    "coprocessor segment overrun",
    "invalid TSS",
    "segment not present",
    "stack-segment fault",
    "general protection fault",
    "page fault",
    "reserved (15)",
    "x87 floating-point exception",
    "alignment check",
    "machine check",
    "SIMD floating-point exception",
    "virtualization exception",
    "control protection exception",
    "reserved (22)",
    "reserved (23)",
    "reserved (24)",
    "reserved (25)",
    "reserved (26)",
    "reserved (27)",
    "hypervisor injection",
    "VMM communication",
    "security exception",
    "reserved (31)",
];

/// Logs a decoded fault and returns the signal Linux would send for it.
fn report_fault(what: &str, f: &TrapFrame) -> u32 {
    let v = f.vector;
    let name = NAMES.get(v as usize).copied().unwrap_or("interrupt");
    let in_kernel = what == "KERNEL FAULT";
    if in_kernel {
        klog!("{what}: {name} (vector {v}, error {:#x})", f.error);
        klog!(
            "  (last program to run: {})",
            process::try_current_process().map_or("none", |p| p.name())
        );
    } else {
        klog!("{}{what}: {name} (vector {v}, error {:#x})", Label, f.error);
    }
    if v == PAGE_FAULT || v == DOUBLE_FAULT {
        let addr = cr2();
        if v == PAGE_FAULT {
            let e = f.error;
            klog!(
                "  fault address {addr:#x}: {} {} ({})",
                if e & 0x10 != 0 { "instruction fetch" } else if e & 2 != 0 { "write" } else { "read" },
                if e & 1 != 0 { "to a page it may not" } else { "of an unmapped page" },
                if e & 4 != 0 { "from the program" } else { "from the kernel" },
            );
        } else {
            klog!("  the last page fault's address: {addr:#x}");
        }
        if mmu::is_stack_guard(addr as usize) {
            klog!("  KERNEL STACK OVERFLOW: that's a guard page below a kernel stack");
        }
    }
    let sp = if in_kernel { "kernel rsp" } else { "rsp" };
    klog!("  pc {}  {sp} {:#x}  rflags {:#x}", Addr(f.rip), f.rsp, f.rflags);
    let regs = [
        ("rax", f.rax),
        ("rbx", f.rbx),
        ("rcx", f.rcx),
        ("rdx", f.rdx),
        ("rsi", f.rsi),
        ("rdi", f.rdi),
        ("rbp", f.rbp),
        ("r8", f.r8),
        ("r9", f.r9),
        ("r10", f.r10),
        ("r11", f.r11),
        ("r12", f.r12),
        ("r13", f.r13),
        ("r14", f.r14),
        ("r15", f.r15),
    ];
    for row in regs.chunks(4) {
        let mut line = Line::new();
        for (i, (name, v)) in row.iter().enumerate() {
            let sep = if i == 0 { "" } else { "  " };
            let _ = fmt::Write::write_fmt(&mut line, format_args!("{sep}{name:<3} {v:#018x}"));
        }
        klog!("  {}", line.as_str());
    }
    match v {
        0 | 16 | 19 => SIGFPE,
        1 | 3 => SIGTRAP,
        6 => SIGILL,
        12 | 17 => SIGBUS,
        _ => SIGSEGV,
    }
}
