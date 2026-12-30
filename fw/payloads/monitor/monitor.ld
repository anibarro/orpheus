/*
 * The RAM monitor (`orpheus_proto::monitor`): image, data and stack in
 * 0x118000..0x11C000, below the payloads it runs. The stack grows down from
 * the hook words at 0x11BFE0; the payloads run on it.
 */
ENTRY(payload_entry)

MEMORY
{
    PAYLOAD (rwx) : ORIGIN = 0x00118000, LENGTH = 0x1000
    SCRATCH (rw)  : ORIGIN = 0x00119000, LENGTH = 0x1400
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

    /DISCARD/ :
    {
        *(.ARM.exidx .ARM.exidx.*)
    }
}
