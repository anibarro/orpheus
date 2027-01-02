#ifndef ATS2851_WATCHDOG_PROBE_H
#define ATS2851_WATCHDOG_PROBE_H

#include <stdint.h>

enum ats2851_watchdog_status {
    ATS2851_WATCHDOG_OK = 0,
    ATS2851_WATCHDOG_INVALID_ARGUMENTS = 1,
    ATS2851_WATCHDOG_DISABLED = 2,
};

enum ats2851_watchdog_control {
    ATS2851_WATCHDOG_CLOCK_SELECT_MASK = 0x0e,
    ATS2851_WATCHDOG_ENABLED = 0x10,
    ATS2851_WATCHDOG_IRQ_MODE = 0x20,
    ATS2851_WATCHDOG_IRQ_PENDING = 0x40,
};

struct ats2851_watchdog_v1 {
    uint32_t version;
    /* The board must guarantee access to the watchdog register. */
    int32_t (*snapshot)(uint32_t *control);
    /* Serialize feeding with other writes to watchdog control. */
    int32_t (*feed)(void);
};

const struct ats2851_watchdog_v1 *ats2851_probe_watchdog_api(void);

#endif
