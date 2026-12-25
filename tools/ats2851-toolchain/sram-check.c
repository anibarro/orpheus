#include "ats2851_sram_probe.h"

__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "lui $sp, 0x8030\n"
    "jal sram_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

static unsigned verify(void)
{
    enum { WORDS = 19, BYTES = WORDS * sizeof(uint32_t) };
    const uint32_t base = 0xa0500004;
    volatile uint32_t *const memory = (volatile uint32_t *)(uintptr_t)(base - 4);
    for (unsigned i = 0; i < WORDS + 2; ++i) memory[i] = 0x18c00000u + i;

    struct {
        uint32_t before;
        struct ats2851_sram_report report;
        uint32_t after;
    } reply;
    reply.before = 0x35;
    reply.report.version = 99;
    reply.after = 0x9a;
    struct ats2851_sram_report *const alias = (void *)(uintptr_t)(base - 0x20000000);
    if (ats2851_probe_sram(base, BYTES, alias) != ATS2851_SRAM_INVALID ||
        ats2851_probe_sram(base - 0x20000000, BYTES, &reply.report) != ATS2851_SRAM_INVALID ||
        ats2851_probe_sram(base, BYTES - 1, &reply.report) != ATS2851_SRAM_INVALID ||
        ats2851_probe_sram(base, BYTES, 0) != ATS2851_SRAM_INVALID || reply.report.version != 99)
        return 1;
    if (ats2851_probe_sram(base, BYTES, &reply.report) != ATS2851_SRAM_OK ||
        reply.report.version != 1 || reply.report.sampled_words != 7 ||
        reply.report.test.phase || reply.report.restore.phase || reply.before != 0x35 || reply.after != 0x9a)
        return 2;
    if (ats2851_probe_sram(base, 4, &reply.report) != ATS2851_SRAM_OK ||
        reply.report.sampled_words != 1 || reply.report.test.phase || reply.report.restore.phase)
        return 3;
    for (unsigned i = 0; i < WORDS + 2; ++i) {
        if (memory[i] != 0x18c00000u + i) return 4;
    }
    return 0;
}

static void emit(uint8_t byte)
{
    volatile uint8_t *const uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

void sram_check(void)
{
    const unsigned result = verify();
    emit(result ? 'F' : 'P');
    emit((uint8_t)('0' + result));
    emit('\n');
}
