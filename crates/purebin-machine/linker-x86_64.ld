/* QEMU microvm, PVH boot: the 32-bit entry and its page tables below
   4 GiB (where the firmware enters it, paging off), the kernel in the RAM
   from 4 GiB (`arch::RAM_START`). */
ENTRY(_start32)

SECTIONS
{
    . = 0x100000;
    .boot32 : { KEEP(*(.boot32)) }
    .note.Xen : { KEEP(*(.note.Xen)) }

    . = 0x100200000;
    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }
    .rodata : ALIGN(16) { *(.rodata .rodata.*) }
    .data   : ALIGN(16) { *(.data .data.*) }
    /* Records xtask reads: as in linker-aarch64.ld. */
    .purebin_host_cache : { *(.purebin_host_cache .purebin_host_cache.*) }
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

    /* Physical frames for page tables and the program are allocated from here. */
    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
