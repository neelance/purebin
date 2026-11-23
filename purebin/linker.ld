/* QEMU virt: RAM starts at 0x4000_0000. */
ENTRY(_start)

SECTIONS
{
    . = 0x40080000;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }
    .rodata : ALIGN(16) { *(.rodata .rodata.*) }
    .data   : ALIGN(16) { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    /* 256 KiB boot stack (setup, idle hooks before the first program: as much as the trap stack), with an unmapped guard page below it (mmu.rs) */
    . = ALIGN(4096);
    __boot_stack_guard = .;
    . += 0x1000;
    . += 0x40000;
    __stack_top = .;

    /* Physical frames for page tables and the program are allocated from here. */
    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
