//! Entry: QEMU's PVH boot. The firmware enters `_start32` (named by the
//! ELF note `XEN_ELFNOTE_PHYS32_ENTRY`) in 32-bit protected mode, paging
//! off, at its physical address below 4 GiB. It maps the first 64 GiB
//! one to one with 1 GiB pages, turns on long mode and jumps to
//! `_start64`, in the kernel image above 4 GiB, which zeroes `.bss`,
//! takes the boot core's stack and runs [`__purebin_kmain`].
//!
//! The other cores start in real mode, at a page below 1 MiB
//! ([`AP_BASE`]): the boot core copies a trampoline there and sends them
//! INIT and start-up interrupts ([`start_cores`]). The trampoline takes
//! them through protected mode to long mode on boot's table, as
//! `_start32` does, to `__purebin_ap_long`, which takes the kernel's
//! table, the core's index (in the order they come), its stack and its
//! [`PerCore`](super::PerCore), and runs [`__purebin_secondary_main`].

use core::arch::global_asm;
use core::sync::atomic::AtomicU64;

use super::PerCore;
use crate::cores::MAX_CORES;
use crate::{Kernel, cores, domain, exit_code, goals, irq, kernel, kstack, mmu, thread, trap};

/// Where the other cores start (real mode: a page below 1 MiB, free RAM
/// after boot), as the start-up interrupt's vector names it.
const AP_BASE: usize = 0x8000;
/// The next core's index, as the cores come.
static NEXT_AP: AtomicU64 = AtomicU64::new(1);
/// Each core's stack pointer at start (0: no such core), by index.
static mut AP_STACKS: [u64; MAX_CORES] = [0; MAX_CORES];

global_asm!(
    r#"
.section .note.Xen, "a", @note
.p2align 2
.long 4
.long 4
.long 18                            // XEN_ELFNOTE_PHYS32_ENTRY
.asciz "Xen"
.long _start32

.section .boot32, "awx"
.code32
.global _start32
_start32:
    cli
    // PDPT[i] maps GiB i (1 GiB pages, present, writable), i < 64.
    movl    $__purebin_boot_pdpt, %edi
    xorl    %ecx, %ecx
1:  movl    %ecx, %eax
    andl    $3, %eax
    shll    $30, %eax
    orl     $0x83, %eax
    movl    %eax, (%edi,%ecx,8)
    movl    %ecx, %eax
    shrl    $2, %eax
    movl    %eax, 4(%edi,%ecx,8)
    incl    %ecx
    cmpl    $64, %ecx
    jb      1b
    movl    $__purebin_boot_pdpt + 3, %eax
    movl    %eax, __purebin_boot_pml4
    movl    $__purebin_boot_pml4, %eax
    movl    %eax, %cr3
    movl    %cr4, %eax
    orl     $0x20, %eax             // PAE
    movl    %eax, %cr4
    movl    $0xC0000080, %ecx       // EFER: long mode, no-execute
    rdmsr
    orl     $0x900, %eax
    wrmsr
    movl    %cr0, %eax
    orl     $0x80010001, %eax       // paging, write protect, protected mode
    movl    %eax, %cr0
    lgdt    __purebin_boot_gdtr
    ljmp    $0x08, $2f
.code64
2:  movabsq $_start64, %rax
    jmp     *%rax

.balign 8
__purebin_boot_gdt:
    .quad 0
    .quad 0x00af9a000000ffff        // 64-bit code
    .quad 0x00cf92000000ffff        // data
__purebin_boot_gdtr:
    .word 23
    .long __purebin_boot_gdt
.balign 4096
__purebin_boot_pml4:
    .fill 4096, 1, 0
__purebin_boot_pdpt:
    .fill 4096, 1, 0

.section .text.boot, "ax"
.code64
_start64:
    movl    $0x10, %eax
    movl    %eax, %ds
    movl    %eax, %es
    movl    %eax, %ss
    // Zero .bss (the boot core's stack is in it, unused yet).
    leaq    __bss_start(%rip), %rdi
    leaq    __bss_end(%rip), %rcx
    subq    %rdi, %rcx
    xorl    %eax, %eax
    cld
    rep stosb
    // The boot core's stack, below the frame `enter_user` writes at its top.
    leaq    {stack}(%rip), %rsp
    addq    ${top}, %rsp
    // GS: core 0's `PerCore` (`core_index`).
    leaq    {per_core}(%rip), %rax
    movq    %rax, %rdx
    shrq    $32, %rdx
    movl    $0xC0000101, %ecx
    wrmsr
    call    __purebin_kmain
3:  cli
    hlt
    jmp     3b

// Another core, its long mode on (the trampoline below): the kernel's
// table, its index, stack and `PerCore` (GS base), then Rust.
__purebin_ap_long:
    movl    $0x10, %eax
    movl    %eax, %ds
    movl    %eax, %es
    movl    %eax, %ss
    movq    BOOT_ROOT(%rip), %rax
    movq    %rax, %cr3
    movl    $1, %eax
    lock xaddq %rax, {next}(%rip)
    cmpq    ${max}, %rax
    jae     4f
    leaq    {stacks}(%rip), %rcx
    movq    (%rcx,%rax,8), %rsp
    testq   %rsp, %rsp
    jz      4f
    movq    %rax, %rdi
    imulq   ${per_size}, %rax, %rax
    leaq    {per_core}(%rip), %rdx
    addq    %rdx, %rax
    movq    %rax, %rdx
    shrq    $32, %rdx
    movl    $0xC0000101, %ecx
    wrmsr
    call    __purebin_secondary_main
4:  cli
    hlt
    jmp     4b

// The other cores' first code, copied to AP_BASE (`start_cores`), entered
// in real mode with cs = AP_BASE / 16: its addresses are its offsets
// from AP_BASE. Data, as it's only copied (and isn't 64-bit code).
.section .rodata.ap_trampoline, "a"
.global __purebin_ap_start
.global __purebin_ap_end
.code16
__purebin_ap_start:
    cli
    movw    %cs, %ax
    movw    %ax, %ds
    lgdtl   __purebin_ap_gdtr - __purebin_ap_start
    movl    %cr0, %eax
    orl     $1, %eax
    movl    %eax, %cr0
    ljmpl   $0x08, ${ap_base} + __purebin_ap_32 - __purebin_ap_start
.code32
__purebin_ap_32:
    movl    $0x10, %eax
    movl    %eax, %ds
    movl    %eax, %es
    movl    %eax, %ss
    movl    $__purebin_boot_pml4, %eax
    movl    %eax, %cr3
    movl    %cr4, %eax
    orl     $0x20, %eax             // PAE
    movl    %eax, %cr4
    movl    $0xC0000080, %ecx       // EFER: long mode, no-execute
    rdmsr
    orl     $0x900, %eax
    wrmsr
    movl    %cr0, %eax
    orl     $0x80010001, %eax       // paging, write protect, protected mode
    movl    %eax, %cr0
    ljmpl   $0x18, ${ap_base} + __purebin_ap_64 - __purebin_ap_start
.code64
__purebin_ap_64:
    movabsq $__purebin_ap_long, %rax
    jmp     *%rax
.balign 8
__purebin_ap_gdt:
    .quad 0
    .quad 0x00cf9a000000ffff        // 32-bit code
    .quad 0x00cf92000000ffff        // data
    .quad 0x00af9a000000ffff        // 64-bit code
__purebin_ap_gdtr:
    .word 31
    .long {ap_base} + __purebin_ap_gdt - __purebin_ap_start
__purebin_ap_end:
"#,
    stack = sym kstack::TRAP_STACK,
    top = const kstack::BOOT_SP_OFFSET,
    per_core = sym super::PER_CORE,
    per_size = const size_of::<PerCore>(),
    next = sym NEXT_AP,
    stacks = sym AP_STACKS,
    max = const MAX_CORES,
    ap_base = const AP_BASE,
    options(att_syntax)
);

unsafe extern "Rust" {
    /// Defined by the program crate with `purebin_machine::entry!`.
    fn __purebin_setup(k: &'static mut Kernel);
}

#[unsafe(no_mangle)]
extern "C" fn __purebin_kmain() -> ! {
    super::measure_tsc();
    copy_trampoline();
    let n = irq::probe();
    kstack::alloc_stacks(n);
    trap::init();
    mmu::init();
    irq::init();
    // From here on, the kernel runs under its lock.
    cores::lock();
    crate::random::init();
    crate::clock::init();
    // SAFETY: `__purebin_setup` is the harness's `setup`, defined by
    // `entry!` with this signature; it runs once, here.
    unsafe { __purebin_setup(kernel::handle()) };
    let k = kernel::get();
    kernel::freeze();
    if k.processes.get(0).is_none()
        && k.subsystems.get(0).is_none()
        && let Some(result) = exit_code::code()
    {
        crate::exit(crate::exit::code(result));
    }
    goals::begin();
    start_cores();
    cores::unlock();
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}

/// Copies the other cores' trampoline to [`AP_BASE`], while boot's table
/// (which maps it) is still the one loaded.
fn copy_trampoline() {
    unsafe extern "C" {
        static __purebin_ap_start: u8;
        static __purebin_ap_end: u8;
    }
    let start = &raw const __purebin_ap_start;
    let len = &raw const __purebin_ap_end as usize - start as usize;
    assert!(len <= 4096, "the cores' trampoline is longer than a page");
    // SAFETY: boot, one core; AP_BASE is free RAM below 1 MiB, mapped by
    // boot's table, which nothing else uses.
    unsafe { core::ptr::copy_nonoverlapping(start, AP_BASE as *mut u8, len) };
}

/// Starts the other cores, each with its stack and index ready for
/// `__purebin_ap_long`. They wait for the kernel lock.
fn start_cores() {
    if cores::count() == 1 {
        return;
    }
    kstack::paint_stacks();
    for core in 1..cores::count() {
        // SAFETY: boot core, before the others start: no other reference.
        unsafe {
            (*core::ptr::addr_of_mut!(AP_STACKS))[core] =
                (kstack::stack_top(core) - trap::FRAME_SIZE) as u64;
            (*core::ptr::addr_of_mut!(super::PER_CORE))[core].index = core as u64;
        }
    }
    irq::start_others((AP_BASE >> 12) as u8);
}

/// A core other than the boot core, on the kernel's table: it sets up its
/// traps and interrupts, then runs threads like the boot core.
#[unsafe(no_mangle)]
extern "C" fn __purebin_secondary_main(_core: usize) -> ! {
    trap::init_core();
    mmu::init_core();
    irq::init_core();
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}
