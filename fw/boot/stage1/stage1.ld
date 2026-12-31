/* Stage 1: a 512-byte record. The mask ROM loads it to 0x101000 and enters
 * +0x11 (Thumb); it is linked for 0x102000 (`orpheus_proto::bootrec::RUN`),
 * where its first instructions copy it. */
ENTRY(_stage1_start)
SECTIONS
{
    . = 0x102000;
    __stage1_start = .;
    .hdr : { KEEP(*(.st1_header)) }
    .text 0x102010 : {
        KEEP(*(.st1_entry))
        *(.text .text.*)
        *(.rodata .rodata.*)
        . = ALIGN(4);
    }
    .data : { *(.data .data.*) }
    .bss (NOLOAD) : { *(.bss .bss.* COMMON) }
    ASSERT(. <= 0x102200, "stage 1 must fit 512 bytes")
    ASSERT(SIZEOF(.bss) == 0, "stage 1 must not use .bss")
    ASSERT(SIZEOF(.data) == 0, "stage 1 must not use .data")
    /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) *(.comment) }
}
