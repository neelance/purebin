/* One read-only, executable segment from the ELF header on, with every
   address equal to its file offset, as Linux's vDSO: musl and Go find the
   dynamic table at the ELF header plus its file offset. */
SECTIONS {
    . = SIZEOF_HEADERS;
    .hash : { *(.hash) } :text
    .gnu.hash : { *(.gnu.hash) }
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .gnu.version : { *(.gnu.version) }
    .gnu.version_d : { *(.gnu.version_d) }
    .dynamic : { *(.dynamic) } :text :dynamic
    .rodata : { *(.rodata*) } :text
    .text : { *(.text*) }
    .eh_frame_hdr : { *(.eh_frame_hdr) } :text :eh_frame_hdr
    .eh_frame : { KEEP(*(.eh_frame)) } :text
    /DISCARD/ : { *(.data .data.* .bss .bss.* .got .got.* .comment) }
}

PHDRS {
    text PT_LOAD FLAGS(5) FILEHDR PHDRS; /* PF_R | PF_X */
    dynamic PT_DYNAMIC FLAGS(4);
    eh_frame_hdr PT_GNU_EH_FRAME;
}
