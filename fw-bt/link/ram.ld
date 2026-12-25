/* Fixed-address RAM image. The caller supplies the entry symbol and memory range. */

MEMORY {
    RAM (rwx) : ORIGIN = ATS2851_RAM_BASE, LENGTH = ATS2851_RAM_BYTES
}

/* Keep the ELF headers outside the loadable image even at a non-page-aligned base. */
PHDRS {
    code PT_LOAD FLAGS(5);
    read_only PT_LOAD FLAGS(4);
    writable PT_LOAD FLAGS(6);
    abi_flags 0x70000003 FLAGS(4); /* PT_MIPS_ABIFLAGS */
    reg_info 0x70000000 FLAGS(4);  /* PT_MIPS_REGINFO */
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    .text : { *(.text .text.*) } > RAM :code
    .rodata : { *(.rodata .rodata.* .srodata .srodata.*) } > RAM :read_only
    .ats2851_boot : { *(.ats2851_boot) } > RAM :read_only
    .MIPS.abiflags : { *(.MIPS.abiflags) } > RAM :read_only :abi_flags
    .reginfo : { *(.reginfo) } > RAM :read_only :reg_info
    .data : { *(.data .data.* .sdata .sdata.*) } > RAM :writable
    .got : { *(.got .got.*) } > RAM :writable
    .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.* COMMON) } > RAM :writable
}
