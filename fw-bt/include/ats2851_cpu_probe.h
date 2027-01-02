#ifndef ATS2851_CPU_PROBE_H
#define ATS2851_CPU_PROBE_H

#include <stdint.h>

struct ats2851_cpu_snapshot {
    uint32_t version;
    uint32_t prid;
    uint32_t status;
    uint32_t cause;
    uint32_t ebase;
    uint32_t config0;
    uint32_t config1; /* Present when config0 bit 31 is set. */
    uint32_t stack_pointer;
};

/* Call in privileged MIPS32r2 mode. Returns zero on success. */
int32_t ats2851_probe_cpu(struct ats2851_cpu_snapshot *out);

#endif
