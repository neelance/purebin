//! Entry: QEMU's PVH boot. The firmware enters `_start32` (named by the
//! ELF note `XEN_ELFNOTE_PHYS32_ENTRY`) in 32-bit protected mode, paging
//! off, at its physical address below 4 GiB. It maps the first 64 GiB
//! one to one with 1 GiB pages, turns on long mode and jumps to
//! `_start64`, in the kernel image above 4 GiB, which zeroes `.bss`,
//! takes the boot core's stack and runs [`__purebin_kmain`].

use core::arch::global_asm;

use crate::{Kernel, cores, domain, goals, irq, kernel, kstack, mmu, thread, trap};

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
"#,
    stack = sym kstack::TRAP_STACK,
    top = const kstack::BOOT_SP_OFFSET,
    per_core = sym super::PER_CORE,
    options(att_syntax)
);

unsafe extern "Rust" {
    /// Defined by the program crate with `purebin_machine::entry!`.
    fn __purebin_setup(k: &mut Kernel);
}

#[unsafe(no_mangle)]
extern "C" fn __purebin_kmain() -> ! {
    super::measure_tsc();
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
    unsafe { __purebin_setup(&mut Kernel::new()) };
    let k = kernel::get();
    kernel::freeze();
    if k.processes.get(0).is_none() && k.subsystems.get(0).is_none() {
        crate::exit(0);
    }
    goals::check_goals();
    goals::begin();
    assert!(cores::count() == 1, "x86_64: starting other cores isn't written");
    cores::unlock();
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}
