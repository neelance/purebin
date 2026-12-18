//! Entry points. QEMU jumps to `_start` at EL1 on the boot core; the
//! boot core starts the others at `__purebin_secondary` with PSCI
//! `CPU_ON` ([`crate::cores`]).

use core::arch::global_asm;

use crate::{cores, irq, kstack, mmu, trap};

global_asm!(
    r#"
.section .text.boot, "ax"
.global _start
_start:
    // Park every core except core 0.
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, 9f
    msr     tpidr_el1, xzr          // core 0 (cores.rs)

    // Core 0's stack (trap.rs; the others' come from RAM), below the
    // frame `enter_user` writes at its top. Zeroing .bss below doesn't
    // touch it.
    adrp    x1, {stack}
    add     x1, x1, :lo12:{stack}
    ldr     x2, ={top}
    add     x1, x1, x2
    mov     sp, x1

    // Zero .bss.
    ldr     x1, =__bss_start
    ldr     x2, =__bss_end
1:  cmp     x1, x2
    b.hs    2f
    str     xzr, [x1], #8
    b       1b

    // CPACR_EL1.FPEN = 0b11: FP/SIMD doesn't trap at EL0 or EL1. Programs
    // use it; the kernel only inside `simd::with`.
2:  mrs     x1, cpacr_el1
    orr     x1, x1, #(3 << 20)
    msr     cpacr_el1, x1
    isb

    bl      __purebin_kmain

9:  wfe
    b       9b

// Another core, started by the boot core. x0: its stack (4 KiB below the
// top, where `enter_user` writes its frame) and, in the low 12 bits, its
// index.
.global __purebin_secondary
__purebin_secondary:
    and     x19, x0, #0xfff
    and     x20, x0, #~0xfff
    msr     tpidr_el1, x19
    mov     sp, x20
    // The MMU as the boot core set it up (mmu.rs, BOOT_REGS).
    adrp    x1, {regs}
    add     x1, x1, :lo12:{regs}
    ldp     x2, x3, [x1]
    ldp     x4, x5, [x1, #16]
    msr     mair_el1, x2
    msr     tcr_el1, x3
    msr     ttbr0_el1, x4
    isb
    tlbi    vmalle1
    ic      iallu
    dsb     ish
    isb
    msr     sctlr_el1, x5
    isb
    mov     x1, #3                  // EL0 may read the counters
    msr     cntkctl_el1, x1
    mrs     x1, cpacr_el1
    orr     x1, x1, #(3 << 20)
    msr     cpacr_el1, x1
    isb
    mov     x0, x19
    bl      __purebin_secondary_main
    b       9b
"#,
    stack = sym kstack::TRAP_STACK,
    top = const kstack::BOOT_SP_OFFSET,
    regs = sym super::BOOT_REGS,
);

#[unsafe(no_mangle)]
extern "C" fn __purebin_kmain() -> ! {
    trap::init();
    let n = irq::probe();
    kstack::alloc_stacks(n);
    mmu::init();
    irq::init();
    crate::boot::main()
}

/// Starts the other cores with PSCI `CPU_ON`, each with its stack and
/// index. They wait for the kernel lock.
pub(crate) fn start_cores() {
    unsafe extern "C" {
        fn __purebin_secondary();
    }
    kstack::paint_stacks();
    for core in 1..cores::count() {
        let entry = __purebin_secondary as *const () as u64;
        // SAFETY: PSCI CPU_ON (SMC64): the core starts at
        // `__purebin_secondary` (identity-mapped, so its physical address)
        // with its context in x0.
        let ret = unsafe {
            super::psci(0xC400_0003, [irq::mpidr(core), entry, trap::start_context(core)])
        };
        assert!(ret == 0, "PSCI CPU_ON of core {core}: {ret}");
    }
}
