//! Entry point. QEMU jumps to `_start` at EL1.

use core::arch::global_asm;

use crate::{Kernel, goals, irq, kernel, mmu, thread, trap};

global_asm!(
    r#"
.section .text.boot, "ax"
.global _start
_start:
    // Park every core except core 0.
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, 9f

    // The kernel's one stack (trap.rs), below the frame `enter_user`
    // writes at its top. Zeroing .bss below doesn't touch it.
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

    // Allow FP/SIMD at EL1 (the compiler may emit NEON instructions).
2:  mrs     x1, cpacr_el1
    orr     x1, x1, #(3 << 20)
    msr     cpacr_el1, x1
    isb

    bl      __purebin_kmain

9:  wfe
    b       9b
"#,
    stack = sym trap::TRAP_STACK,
    top = const trap::BOOT_SP_OFFSET,
);

unsafe extern "Rust" {
    /// Defined by the program crate via `purebin_machine::entry!`.
    fn __purebin_setup(k: &mut Kernel);
}

#[unsafe(no_mangle)]
extern "C" fn __purebin_kmain() -> ! {
    trap::init();
    mmu::init();
    irq::init();
    let k = kernel::get();
    // SAFETY: `__purebin_setup` is the harness's `setup`, defined by
    // `entry!` with this signature; it runs once, here.
    unsafe { __purebin_setup(k) };
    kernel::freeze();
    // Without programs of its own, a kernel may still run processes its
    // subsystems make (Program::spawn, e.g. purebin_map).
    if k.processes.get(0).is_none() && k.subsystems.get(0).is_none() {
        crate::exit(0);
    }
    goals::check_goals();
    // What the harness named begins: its processes start, its graphs'
    // nodes become goals (their evaluator starts what they need).
    goals::begin();
    trap::enter_user(thread::first_runnable())
}
