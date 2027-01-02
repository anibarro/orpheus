#ifndef ATS2851_RADIO_CLOCK_PROBE_H
#define ATS2851_RADIO_CLOCK_PROBE_H

#include <stdint.h>

enum ats2851_radio_clock_status {
    ATS2851_RADIO_CLOCK_OK = 0,
    ATS2851_RADIO_CLOCK_INVALID = -1,
    ATS2851_RADIO_CLOCK_WRITE_FAILED = -2,
    ATS2851_RADIO_CLOCK_SETTLE_FAILED = -3,
    ATS2851_RADIO_CLOCK_RESTORE_FAILED = -4,
};

struct ats2851_radio_clock_snapshot {
    uint32_t reset;
    uint32_t source;
    uint32_t gates;
    uint32_t control;
};

struct ats2851_radio_clock_v1 {
    uint32_t version;
    int32_t (*snapshot)(struct ats2851_radio_clock_snapshot *out);
    /* The board verifies the map, quiesces the controller, masks its IRQs
     * and owns the clock and reset fields. Return one from settle after
     * at least us microseconds, or zero if the wait fails. The callback
     * leaves clock settings alone. previous is populated on success. */
    int32_t (*start)(void *context, uint32_t (*settle)(void *, uint32_t us),
                     struct ats2851_radio_clock_snapshot *previous);
    /* Pass a snapshot from this board and quiesce the controller first. */
    int32_t (*restore)(const struct ats2851_radio_clock_snapshot *previous);
};

const struct ats2851_radio_clock_v1 *ats2851_probe_radio_clock_api(void);

#endif
