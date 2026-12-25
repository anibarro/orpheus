#include "ats2851_loader.h"
#include "ats2851_module.h"

__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "lui $sp, 0x8030\n"
    "jal xip_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

static _Alignas(16) uint8_t state[24000];

static unsigned verify(void)
{
    volatile uint8_t *ram = (volatile uint8_t *)(uintptr_t)RAM_BASE;
    const volatile uint8_t *source = (const volatile uint8_t *)(uintptr_t)COPY_SOURCE;
    for (unsigned i = 0; i < RAM_BYTES; ++i) ram[i] = 0xa5;
    ram[-1] = 0x3e;
    ram[RAM_BYTES] = 0x71;

    const struct ats2851_module_v1 *module = ats2851_xip_start();
    for (unsigned i = 0; i < COPY_BYTES; ++i) {
        if (ram[i] != source[i]) return 1;
    }
    for (unsigned i = COPY_BYTES; i < RAM_BYTES; ++i) {
        if (ram[i] != 0) return 2;
    }
    if (ram[-1] != 0x3e || ram[RAM_BYTES] != 0x71) return 3;
    if (!module || module != ats2851_module_api() || module->version != 1 ||
        module->state_bytes > sizeof state || !module->state_align ||
        (uintptr_t)state % module->state_align) return 4;

    const struct ats2851_rtp_seed seed = {17, 1, 0x12345678};
    if (module->init(state, 44100, &seed)) return 5;
    struct ats2851_capture_info capture;
    if (module->capture(state, &capture) != 0) return 6;
    if (module->init(state, 48000, &seed) || module->capture(state, &capture) != 0) return 7;
    return 0;
}

static void emit(uint8_t byte)
{
    volatile uint8_t *uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

void xip_check(void)
{
    const unsigned result = verify();
    emit(result ? 'F' : 'P');
    emit((uint8_t)('0' + result));
    emit('\n');
}
