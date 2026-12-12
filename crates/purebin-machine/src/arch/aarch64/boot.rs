//! Entry points. QEMU jumps to `_start` at EL1 on the boot core; the
//! boot core starts the others at `__purebin_secondary` with PSCI
//! `CPU_ON` ([`crate::cores`]).

use core::arch::{asm, global_asm};

use crate::{Kernel, cores, domain, exit_code, goals, irq, kernel, kstack, mmu, thread, trap};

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

unsafe extern "Rust" {
    /// Defined by the program crate with `purebin_machine::entry!`.
    fn __purebin_setup(k: &'static mut Kernel);
}

#[unsafe(no_mangle)]
extern "C" fn __purebin_kmain() -> ! {
    trap::init();
    let n = irq::probe();
    kstack::alloc_stacks(n);
    mmu::init();
    irq::init();
    // From here on (atomics need the MMU), the kernel runs under its lock.
    cores::lock();
    crate::random::init();
    crate::clock::init();
    // SAFETY: `__purebin_setup` is the harness's `setup`, defined by
    // `entry!` with this signature; it runs once, here.
    unsafe { __purebin_setup(kernel::handle()) };
    let k = kernel::get();
    kernel::freeze();
    // Without programs of its own, a kernel may still run processes its
    // subsystems make (Program::spawn, e.g. purebin_map).
    if k.processes.get(0).is_none()
        && k.subsystems.get(0).is_none()
        && let Some(code) = exit_code::code()
    {
        crate::exit(code);
    }
    // The harness's goals begin: its processes start, and its waits make
    // their nodes goals, which the evaluator steps toward in the idle loop.
    goals::begin();
    start_cores();
    cores::unlock();
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}

/// Starts the other cores with PSCI `CPU_ON`, each with its stack and
/// index. They wait for the kernel lock.
fn start_cores() {
    unsafe extern "C" {
        fn __purebin_secondary();
    }
    kstack::paint_stacks();
    for core in 1..cores::count() {
        let ret: i64;
        // SAFETY: PSCI CPU_ON (SMC64 calling convention, QEMU's conduit is
        // HVC): the core starts at `__purebin_secondary` (identity-mapped,
        // so its physical address) with its context in x0.
        unsafe {
            asm!(
                "hvc #0",
                inout("x0") 0xC400_0003u64 => ret,
                in("x1") irq::mpidr(core),
                in("x2") __purebin_secondary as *const () as u64,
                in("x3") trap::start_context(core),
                options(nomem, nostack),
            )
        };
        assert!(ret == 0, "PSCI CPU_ON of core {core}: {ret}");
    }
}

/// A core other than the boot core, its MMU on: it sets up its traps and
/// interrupts, then runs threads like the boot core.
#[unsafe(no_mangle)]
extern "C" fn __purebin_secondary_main(_core: usize) -> ! {
    trap::init_core();
    mmu::init_core();
    irq::init_core();
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}
