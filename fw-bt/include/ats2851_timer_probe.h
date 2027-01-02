#ifndef ATS2851_TIMER_PROBE_H
#define ATS2851_TIMER_PROBE_H

#include <stdint.h>

enum ats2851_timer_status {
    ATS2851_TIMER_OK = 0,
    ATS2851_TIMER_INVALID_ARGUMENTS = 1,
    ATS2851_TIMER_NOT_CONFIGURED = 2,
    ATS2851_TIMER_REFERENCE_WINDOW = 3,
    ATS2851_TIMER_DELTA = 4,
};

struct ats2851_timer_sample {
    uint64_t now_ms;
    uint32_t counter;
};

struct ats2851_timer_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    /* Timer1 must be clocked and configured before initialization. */
    int32_t (*init)(void *state, uint32_t ticks_per_second, uint64_t now_ms);
    /* Sample initialized, exclusive state into a separate output record.
     * Loss of the gate or configuration requires a new initialization. */
    int32_t (*sample)(void *state, struct ats2851_timer_sample *result);
};

const struct ats2851_timer_v1 *ats2851_probe_timer_api(void);

/* The loader owns the clocks and configuration, supplies the Timer1
 * frequency and serializes access. Use the same counter and frequency and
 * sample at intervals shorter than one wrap. A configuration failure
 * leaves the output unchanged. Reinitialize from an established time
 * baseline before supplying timestamps again. */
struct ats2851_reference_timer1_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    int32_t (*init)(void *state, void *context, uint32_t (*read)(void *, uint32_t),
                    uint32_t ticks_per_second, uint64_t now_ms);
    int32_t (*sample)(void *state, void *context, uint32_t (*read)(void *, uint32_t),
                      struct ats2851_timer_sample *result);
};

const struct ats2851_reference_timer1_v1 *ats2851_reference_timer1_api(void);

struct ats2851_timer_rate_snapshot {
    uint32_t before;
    uint32_t timer1;
    uint32_t after;
};

struct ats2851_timer_rate_bounds {
    uint32_t version;
    uint32_t timer_ticks;
    uint32_t reference_min_ticks;
    uint32_t reference_max_ticks;
    uint64_t min_hz, max_hz;
};

/* Sample a live up-counting reference before and after the checked Timer1
 * down-counter read. Provide synchronous callbacks and separate output. */
int32_t ats2851_probe_timer_rate_sample(void *context, uint32_t (*read)(void *, uint32_t),
                                        uint32_t (*reference)(void *),
                                        struct ats2851_timer_rate_snapshot *out);

/* Keep steady clock rates and take the snapshots less than half a wrap
 * apart on both clocks. Provide the verified reference frequency in Hz.
 * The interval accounts for read skew, integer ticks and outward rounding.
 * Both functions publish out on success. */
int32_t ats2851_probe_timer_rate_estimate(const struct ats2851_timer_rate_snapshot *start,
                                          const struct ats2851_timer_rate_snapshot *end,
                                          uint32_t reference_hz,
                                          struct ats2851_timer_rate_bounds *out);

/* Optional reference callback. Call from privileged MIPS32r2 code. */
uint32_t ats2851_probe_cp0_count(void *context);

#endif
