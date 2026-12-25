#include "ats2851_loader.h"

extern uint8_t image_base[], image_size[];
extern uint32_t runtime_stack_used;
extern int runtime_check(void);
extern int runtime_nor_serial(const uint8_t *flash,
                              int32_t (*write)(void *, const uint8_t *, uint32_t));

__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    /* Set Config.K0 to cacheable, noncoherent before using KSEG0. */
    "mfc0 $t0, $16, 0\n"
    "li $t1, 3\n"
    "ins $t0, $t1, 0, 3\n"
    "mtc0 $t0, $16, 0\n"
    "ehb\n"
    "lui $sp, 0x8030\n"
    "jal nor_handoff_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

static void emit(uint8_t byte)
{
    volatile uint8_t *const uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

static int32_t emit_bytes(void *context, const uint8_t *data, uint32_t bytes)
{
    (void)context;
    for (uint32_t i = 0; i < bytes; ++i) emit(data[i]);
    return (int32_t)bytes;
}

void nor_handoff_check(void)
{
    /* QEMU loads the flat image at physical 0x01300000. */
    const uint8_t *const staged = (const uint8_t *)(uintptr_t)0x81300000;
    const uintptr_t bytes = (uintptr_t)image_size;
    for (uintptr_t i = 0; i < bytes; ++i) image_base[i] = staged[i];

    int status = ats2851_loader_sync_code(image_base, bytes);
    status = status ? 100 + status : runtime_check();
    if (!status) {
        /* The modeled NOR contents are staged at physical 0x02000000. */
        status = runtime_nor_serial((const uint8_t *)(uintptr_t)0x82000000, emit_bytes);
    }
    const uint32_t detail = status ? (uint32_t)status : runtime_stack_used;
    if (status) emit('\n');
    emit(status ? 'F' : 'P');
    for (int shift = 12; shift >= 0; shift -= 4)
        emit((uint8_t)"0123456789abcdef"[(detail >> shift) & 15]);
    emit('\n');
}
