#include "ats2851_loader.h"

struct hello_reply {
    uint8_t tag[8];
    uint32_t version;
    uint32_t challenge;
};

extern int32_t ats2851_probe_hello(uint32_t challenge, struct hello_reply *reply);
static int32_t (*volatile hello)(uint32_t, struct hello_reply *) = ats2851_probe_hello;

__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "lui $sp, 0x8030\n"
    "jal loader_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

static int verify_dma_sync(void)
{
    uint32_t config1;
    __asm__ volatile ("mfc0 %0, $16, 1" : "=r" (config1));
    const uint32_t encoding = (config1 >> 10) & 7;
    const int32_t line_bytes = ats2851_loader_data_cache_line_bytes();
    const int32_t expected = encoding == 7 ? -1 : encoding == 0 ? 0 : 2 << encoding;
    if (line_bytes != expected) return 8;
    if (ats2851_loader_dma_rx_sync(0, 0) != 0 ||
        ats2851_loader_dma_rx_sync(0, 1) != 1 ||
        ats2851_loader_dma_rx_sync((const void *)(uintptr_t)0xfffffff0, 32) != 1) return 9;

    /* Use MIPSsim RAM through its cached and uncached aliases. */
    volatile uint16_t *const ring = (volatile uint16_t *)(uintptr_t)0x80500000;
    volatile uint16_t *const device = (volatile uint16_t *)(uintptr_t)0xa0500000;
    enum { HALF_SAMPLES = 64 };
    if (line_bytes < 0)
        return ats2851_loader_dma_rx_sync((const void *)ring, 256) == 2 ? 0 : 10;
    if (line_bytes > 1 &&
        (ats2851_loader_dma_rx_sync((const void *)(ring + 1), 128) != 1 ||
         ats2851_loader_dma_rx_sync((const void *)ring, 127) != 1)) return 10;

    for (unsigned i = 0; i < 2 * HALF_SAMPLES; ++i) ring[i] = (uint16_t)(0xa500u + i);
    if (ats2851_loader_dma_rx_sync((const void *)ring, 2 * HALF_SAMPLES * sizeof *ring) != 0) return 11;
    for (unsigned i = 0; i < 2 * HALF_SAMPLES; ++i)
        if (device[i] != 0xa500u + i) return 12;

    for (unsigned pass = 0; pass < 2; ++pass) {
        for (unsigned begin = 0; begin < 2 * HALF_SAMPLES; begin += HALF_SAMPLES) {
            const uint16_t pattern = (uint16_t)(0xc100u + pass * 0x100u + begin);
            for (unsigned i = 0; i < HALF_SAMPLES; ++i) device[begin + i] = (uint16_t)(pattern + i);
            if (ats2851_loader_dma_rx_sync((const void *)(ring + begin), HALF_SAMPLES * sizeof *ring) != 0)
                return 13;
            for (unsigned i = 0; i < HALF_SAMPLES; ++i)
                if (ring[begin + i] != pattern + i) return 14;
        }
    }
    return 0;
}

static int verify(void)
{
    const uintptr_t entry = (uintptr_t)hello;
    if (entry < IMAGE_BASE || entry - IMAGE_BASE > IMAGE_BYTES - 8 || (entry & 3)) return 1;
    if (ats2851_loader_sync_code(0, 0) != 0 ||
        ats2851_loader_sync_code(0, 1) != 1 ||
        ats2851_loader_sync_code((const void *)(uintptr_t)0xfffffff0, 32) != 1) return 2;

    /* Warm the same entry with a callable stub before publishing the image. */
    volatile uint32_t *const stub = (volatile uint32_t *)entry;
    stub[0] = 0x03e00008; /* jr ra */
    stub[1] = 0x24020065; /* addiu v0, zero, 101 */
    struct hello_reply reply = {0};
    if (ats2851_loader_sync_code((const void *)entry, 8) != 0 || hello(0, &reply) != 101) return 3;

    /* MIPSsim places the incoming file in a separate RAM staging range. */
    const uint8_t *const staged = (const uint8_t *)(uintptr_t)0x81300000;
    uint8_t *const image = (uint8_t *)(uintptr_t)IMAGE_BASE;
    for (uint32_t i = 0; i < IMAGE_BYTES; i++) image[i] = staged[i];
    if (ats2851_loader_sync_code(image, IMAGE_BYTES) != 0) return 4;
    if (hello(0x61987efa, &reply) != 0 || reply.version != 1 || reply.challenge != 0x61987efa) return 5;
    static const uint8_t expected_tag[8] = {'A', 'T', 'S', '2', '8', '5', '1', 0};
    for (unsigned i = 0; i < sizeof expected_tag; i++)
        if (reply.tag[i] != expected_tag[i]) return 6;

    stub[0] = 0x03e00008;
    stub[1] = 0x24020050; /* addiu v0, zero, 80 */
    if (ats2851_loader_sync_code((const void *)entry, 8) != 0 || hello(0, &reply) != 80) return 7;
    return verify_dma_sync();
}

static void emit(uint8_t byte)
{
    volatile uint8_t *const uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

void loader_check(void)
{
    const int result = verify();
    emit(result == 0 ? 'P' : 'F');
    emit((uint8_t)"0123456789abcdef"[result]);
    emit('\n');
}
