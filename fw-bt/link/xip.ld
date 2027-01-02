/* Fixed code and constants in mapped flash, writable data initialized into SRAM. */

MEMORY {
    FLASH (rx) : ORIGIN = ATS2851_FLASH_BASE, LENGTH = ATS2851_FLASH_BYTES
    RAM (rw) : ORIGIN = ATS2851_RAM_BASE, LENGTH = ATS2851_RAM_BYTES
}

PHDRS {
    code PT_LOAD FLAGS(5);
    read_only PT_LOAD FLAGS(4);
    writable PT_LOAD FLAGS(6);
    abi_flags 0x70000003 FLAGS(4);
    reg_info 0x70000000 FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    .text : { *(.text .text.*) } > FLASH :code
    .rodata : { *(.rodata .rodata.* .srodata .srodata.*) } > FLASH :read_only
    .MIPS.abiflags : { *(.MIPS.abiflags) } > FLASH :read_only :abi_flags
    .reginfo : { *(.reginfo) } > FLASH :read_only :reg_info
    .data : { *(.data .data.* .sdata .sdata.*) } > RAM AT> FLASH :writable
    .got : { *(.got .got.*) } > RAM AT> FLASH :writable
    .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.* COMMON) } > RAM AT> FLASH :writable

    /* .got is the last file-backed writable section. Account for any
       leading .data and alignment. The image builder checks these
       addresses against the writable program header. */
    __ats2851_xip_ram_base = ORIGIN(RAM);
    __ats2851_xip_copy_end = ADDR(.got) + SIZEOF(.got);
    __ats2851_xip_ram_end = ADDR(.bss) + SIZEOF(.bss);
    __ats2851_xip_copy_source = LOADADDR(.got) - (ADDR(.got) - ORIGIN(RAM));
    __ats2851_xip_flash_end = LOADADDR(.got) + SIZEOF(.got);
}
