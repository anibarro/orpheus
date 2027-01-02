#ifndef ATS2851_CONTROLLER_CONFIG_PROBE_H
#define ATS2851_CONTROLLER_CONFIG_PROBE_H

#include <stdint.h>

struct ats2851_controller_config_input {
    uint32_t receive_entry; /* Keep bit 0 set for a MIPS16e entry. */
    uint8_t bd_addr[6];     /* Address bytes in display order. */
    uint8_t acl_pool_slots;
    uint8_t test_mode;      /* 0 for normal operation, or 1 for the reference flag. */
};

struct ats2851_controller_config {
    _Alignas(4) uint8_t bytes[36];
};

/* Prepare the reference record in RAM. Returns -1 for invalid parameters
 * or zero on success. The call only writes out on success. */
int32_t ats2851_probe_controller_config(const struct ats2851_controller_config_input *input,
                                        struct ats2851_controller_config *out);

struct ats2851_reference_controller {
    const volatile uint8_t *ready;
    int32_t (*start)(struct ats2851_controller_config *config);
    int32_t (*stop)(void);
};

enum ats2851_reference_controller_status {
    ATS2851_REFERENCE_CONTROLLER_OK = 0,
    ATS2851_REFERENCE_CONTROLLER_BUSY = 1,
    ATS2851_REFERENCE_CONTROLLER_INVALID = -1,
    ATS2851_REFERENCE_CONTROLLER_WRONG_STATE = -2,
    ATS2851_REFERENCE_CONTROLLER_INCONSISTENT = -3,
};

/* Supply verified entries and the stable address of the reference ready
 * byte. Keep the byte readable from before start through after stop.
 * The board owns the controller, resources, IRQ path and ordering.
 * Start borrows the configuration synchronously and requires ready=0.
 * A successful return observes ready=1. Verify RF health separately. */
int32_t ats2851_reference_controller_start(const struct ats2851_reference_controller *controller,
                                            const struct ats2851_controller_config_input *input);

/* Quiesce dispatch and worker calls before stop. Keep resources and
 * callbacks live across the call. Successful stop observes ready=0.
 * BUSY leaves the controller ready and the caller can resume service
 * before retrying. Recover ownership before reuse on INCONSISTENT. */
int32_t ats2851_reference_controller_stop(const struct ats2851_reference_controller *controller);

struct ats2851_reference_rom_report {
    uint16_t first_index;
    uint16_t patch_slots;
    uint32_t api_address;
    uint32_t copy_bytes;
    uint32_t vector_words[3]; /* Raw ROM words, including each mode bit. */
};

/* Inspect a ROM snapshot beginning with the bytes from 0xbfc80000.
 * Returns 0 for a complete report, -1 for invalid arguments, -2 for
 * an incomplete header, -3 for a mismatched signature, -4 for a copy
 * above 2048 bytes, or -5 if an input range lies outside the capture.
 * On error, the report is untouched. */
int32_t ats2851_reference_controller_rom(const uint8_t *capture, uint32_t count,
                                          struct ats2851_reference_rom_report *out);

#endif
