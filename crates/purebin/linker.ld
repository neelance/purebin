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
    /* Records xtask reads (`outbound!`, `host_dir!`, `kernel_arg!`, ...).
       Each macro gives its record an input section of its own and no
       KEEP: the linker keeps a record exactly when it keeps the code that
       declares it. An unused kind leaves no section (xtask checks). */
    .purebin_host_cache : { *(.purebin_host_cache .purebin_host_cache.*) }
    .purebin_host_entropy : { *(.purebin_host_entropy .purebin_host_entropy.*) }
    .purebin_host_ports : { *(.purebin_host_ports .purebin_host_ports.*) }
    .purebin_outbound : { *(.purebin_outbound .purebin_outbound.*) }
    .purebin_host_dirs : { *(.purebin_host_dirs .purebin_host_dirs.*) }
    .purebin_kernel_args : { *(.purebin_kernel_args .purebin_kernel_args.*) }
    .purebin_nix_prefetch : { *(.purebin_nix_prefetch .purebin_nix_prefetch.*) }
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    /* The kernel's stack is trap.rs's TRAP_STACK (in .bss), from boot on. */

    /* Physical frames for page tables and the program are allocated from here. */
    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
