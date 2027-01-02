#ifndef ATS2851_EXCEPTION_PROBE_H
#define ATS2851_EXCEPTION_PROBE_H

#include <stdint.h>

enum ats2851_exception_status {
    ATS2851_EXCEPTION_OK = 0,
    ATS2851_EXCEPTION_INVALID_REPLY = 1,
    ATS2851_EXCEPTION_UNSUPPORTED_CONTEXT = 2,
    ATS2851_EXCEPTION_VECTOR_REJECTED = 3,
    ATS2851_EXCEPTION_UNEXPECTED = 4,
};

struct ats2851_exception_reply {
    uint32_t version;
    uint32_t cause;
    uint32_t epc;
    uint32_t trap_address;
    uint32_t vector_base;
};

/* Run in a quiescent, privileged MIPS32r2 loader. See the probe contract. */
int32_t ats2851_probe_exception(struct ats2851_exception_reply *out);

#endif
