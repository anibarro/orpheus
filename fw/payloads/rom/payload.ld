/*
 * A RAM payload the boot ROM starts (no ymon): loaded at 0x11E000 and
 * jumped to with the ROM's ADFU command 0x20. Arguments and report are at
 * 0x11F800 for the reader, which must end below them (`cargo xtask
 * install-files` checks it), and at 0x121F00 for the longer writers; the
 * data lies in 0x122000..0x137C00 (`orpheus_proto::norread`, `norwrite`).
 * The HAL's start-up code and vector table are not wanted here.
 */
ENTRY(payload_entry)

MEMORY
{
    PAYLOAD (rwx) : ORIGIN = 0x0011E000, LENGTH = 0x3000
    /* Between the image and the argument block: the payload's .bss. */
    SCRATCH (rw)  : ORIGIN = 0x00121000, LENGTH = 0xF00
}

SECTIONS
{
    .text :
    {
        KEEP(*(.entry))
        *(.text .text.*)
    } > PAYLOAD

    .rodata : ALIGN(4)
    {
        *(.rodata .rodata.*)
    } > PAYLOAD

    .data : ALIGN(4)
    {
        *(.data .data.*)
        . = ALIGN(4);
    } > PAYLOAD

    .bss (NOLOAD) : ALIGN(4)
    {
        __bss_start = .;
        *(.bss .bss.*)
        . = ALIGN(4);
        __bss_end = .;
    } > SCRATCH

    /* Pulled in by the HAL's fault shim, which never runs here: not
       loaded, nothing writes it. */
    .uninit (NOLOAD) :
    {
        *(.uninit .uninit.*)
    } > SCRATCH

    /DISCARD/ :
    {
        *(.vectors .vectors.*)
        *(.init .init.*)
        *(.ARM.exidx .ARM.exidx.*)
    }
}

/* Symbols the HAL's start-up/fault code names; unused by the payload. */
__stack_bottom = 0x00120000;
__stack_top = 0x00120000;
__stack_guard = 0x00120000;
__sbss = 0;
__ebss = 0;
__sdata = 0;
__edata = 0;
__sidata = 0;
