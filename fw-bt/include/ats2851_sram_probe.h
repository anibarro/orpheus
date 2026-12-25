#ifndef ATS2851_SRAM_PROBE_H
#define ATS2851_SRAM_PROBE_H

#include <stdint.h>

enum ats2851_sram_status {
    ATS2851_SRAM_OK = 0,
    ATS2851_SRAM_INVALID = 1,
    ATS2851_SRAM_MISMATCH = 2,
    ATS2851_SRAM_RESTORE_FAILED = 3,
};

enum ats2851_sram_phase {
    ATS2851_SRAM_NONE = 0,
    ATS2851_SRAM_DATA = 1,
    ATS2851_SRAM_ADDRESS = 2,
    ATS2851_SRAM_RESTORE = 3,
};

struct ats2851_sram_mismatch {
    uint32_t phase;
    uint32_t offset; /* Byte offset from the supplied base. */
    uint32_t expected;
    uint32_t observed;
};

struct ats2851_sram_report {
    uint32_t version;
    uint32_t sampled_words;
    struct ats2851_sram_mismatch test;
    struct ats2851_sram_mismatch restore;
};

/* Test a verified kseg1 scratch range with a word-aligned base and size.
 * Keep the probe, stack and report physically disjoint. Quiesce other
 * users and clear dirty cached aliases first. The test restores the
 * sampled words and checks their contents before publishing the report.
 * A failed restore takes priority over a data or address mismatch.
 * Invalid arguments return without publishing a report. */
int32_t ats2851_probe_sram(uint32_t base, uint32_t bytes, struct ats2851_sram_report *out);

#endif
