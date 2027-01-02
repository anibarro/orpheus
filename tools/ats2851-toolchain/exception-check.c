#include "ats2851_exception_probe.h"

/* Keep calls indirect so the test can load the image through either alias. */
static int32_t (*volatile probe)(struct ats2851_exception_reply *) = ats2851_probe_exception;

__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "lui $sp, 0x8030\n"
    "jal exception_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

#define CP0_READ(name, reg, select) \
    static uint32_t name(void) { \
        uint32_t value; \
        __asm__ volatile("mfc0 %0, " #reg ", " #select : "=r"(value)); \
        return value; \
    }

CP0_READ(status, $12, 0)
CP0_READ(srsctl, $12, 2)
CP0_READ(cause, $13, 0)
CP0_READ(epc, $14, 0)
CP0_READ(ebase, $15, 1)

static void set_status(uint32_t value)
{
    __asm__ volatile("mtc0 %0, $12, 0\n ehb" :: "r"(value) : "memory");
}

static void set_srsctl(uint32_t value)
{
    __asm__ volatile("mtc0 %0, $12, 2\n ehb" :: "r"(value) : "memory");
}

static void emit(uint8_t byte)
{
    volatile uint8_t *const uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

static int verify(void)
{
    struct guarded {
        uint32_t left;
        struct ats2851_exception_reply reply;
        uint32_t right;
    } storage;
    storage.left = 0xa5a5a5a5;
    storage.right = 0x12345678;
    storage.reply.version = 0x76543210;

    const uint32_t previous_base = 0x80080000;
    const uint32_t previous_epc = 0xa0304100;
    const uint32_t pending = 0x100;
    set_status(0x10400000);
    __asm__ volatile(
        "mtc0 %0, $15, 1\n mtc0 %1, $14, 0\n mtc0 %2, $13, 0\n ehb"
        :: "r"(previous_base), "r"(previous_epc), "r"(pending) : "memory");
    set_status(0x10000001); /* IE on, interrupt sources masked by Status.IM. */
    const uint32_t previous_status = status();
    const uint32_t previous_cause = cause();
    const uint32_t previous_srsctl = srsctl();

    if ((ebase() & 0xfffff000) != previous_base || epc() != previous_epc ||
        (previous_cause & 0x100) != pending || (previous_status & 1) != 1) return 1;
    if (probe(0) != ATS2851_EXCEPTION_INVALID_REPLY ||
        probe((void *)((uintptr_t)&storage.reply + 1)) != ATS2851_EXCEPTION_INVALID_REPLY ||
        status() != previous_status || cause() != previous_cause || storage.reply.version != 0x76543210) return 2;

    for (uint32_t mode = 2; mode <= 4; mode += 2) {
        set_status(previous_status | mode);
        if (probe(&storage.reply) != ATS2851_EXCEPTION_UNSUPPORTED_CONTEXT ||
            status() != (previous_status | mode) || cause() != previous_cause ||
            storage.reply.version != 0x76543210) return 3;
    }
    set_status(previous_status);
    if ((previous_srsctl >> 26) & 15) {
        set_srsctl(previous_srsctl | (1 << 12));
        if ((srsctl() & (1 << 12)) == 0 ||
            probe(&storage.reply) != ATS2851_EXCEPTION_UNSUPPORTED_CONTEXT ||
            storage.reply.version != 0x76543210) return 4;
        set_srsctl(previous_srsctl);
    }

    const uint32_t entry = (uintptr_t)ats2851_probe_exception;
    if (probe(&storage.reply) != ATS2851_EXCEPTION_OK ||
        storage.reply.version != 1 || (storage.reply.cause & 0x8000007c) != (9 << 2) ||
        (storage.reply.cause & pending) != pending || storage.reply.epc != storage.reply.trap_address ||
        storage.reply.epc <= entry || storage.reply.vector_base != (entry & 0xfffff000) ||
        storage.left != 0xa5a5a5a5 || storage.right != 0x12345678) return 5;
    if ((ebase() & 0xfffff000) != previous_base || epc() != previous_epc ||
        status() != previous_status || srsctl() != previous_srsctl ||
        (cause() & pending) != pending) return 6;

    set_status(previous_status | 0x00400000);
    if (probe(&storage.reply) != ATS2851_EXCEPTION_OK ||
        status() != (previous_status | 0x00400000) ||
        (ebase() & 0xfffff000) != previous_base || epc() != previous_epc) return 7;
    return 0;
}

void exception_check(void)
{
    const int result = verify();
    emit(result == 0 ? 'P' : 'F');
    emit((uint8_t)('0' + result));
    emit('\n');
}
