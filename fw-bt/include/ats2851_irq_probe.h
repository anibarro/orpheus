#ifndef ATS2851_IRQ_PROBE_H
#define ATS2851_IRQ_PROBE_H

#include <stdint.h>

enum ats2851_irq_probe_status {
    ATS2851_IRQ_INVALID = -1,
    ATS2851_IRQ_BUSY = -2,
    ATS2851_IRQ_CLOCK_DISABLED = -3,
    ATS2851_IRQ_WRITE_TIMEOUT = -4,
};

struct ats2851_irq_io {
    void *context;
    uint32_t (*read)(void *context, uint32_t address);
    void (*write)(void *context, uint32_t address, uint32_t value);
};

struct ats2851_irq_snapshot {
    uint32_t pending[2];
    uint32_t enabled[2];
};

struct ats2851_irq_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    int32_t (*init)(void *state);
    int32_t (*snapshot)(const struct ats2851_irq_io *io, struct ats2851_irq_snapshot *out);
    int32_t (*set_dma_route)(const struct ats2851_irq_io *io, uint32_t channel, uint32_t enabled);
    int32_t (*arm_timer0)(void *state, const struct ats2851_irq_io *io,
                          uint32_t ticks, uint32_t attempts);
    /* One once an expiry has been cleared and the IRQ route is masked.
     * Zero for idle or an alarm awaiting expiry. Retry after a write
     * timeout. BUSY means the owned alarm requires cancellation after
     * an incomplete operation. */
    int32_t (*take_timer0)(void *state, const struct ats2851_irq_io *io);
    int32_t (*cancel_timer0)(void *state, const struct ats2851_irq_io *io);
};

const struct ats2851_irq_v1 *ats2851_probe_irq_api(void);

struct ats2851_irq_routing_report {
    uint32_t version;
    uint32_t cp0_status;
    uint32_t cp0_cause_before;
    uint32_t cp0_cause_after;
    struct ats2851_irq_snapshot banks;
    /* Bank order is sources 0–31, 32–63. Within each bank, bit 0 plane first. */
    uint32_t selectors[2][3];
};

/* Call in privileged MIPS32r2 context. Only the read callback is required. */
int32_t ats2851_probe_irq_routing(void *context, uint32_t (*read)(void *, uint32_t),
                                 struct ats2851_irq_routing_report *out);

#endif
