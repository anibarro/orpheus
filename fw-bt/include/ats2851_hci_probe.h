#ifndef ATS2851_HCI_PROBE_H
#define ATS2851_HCI_PROBE_H

#include <stdint.h>

enum ats2851_hci_probe_status {
    ATS2851_HCI_PROBE_OK = 0,
    ATS2851_HCI_PROBE_INVALID = -1,
    ATS2851_HCI_PROBE_TRANSPORT = -2,
    ATS2851_HCI_PROBE_BAD_EVENT = -3,
    ATS2851_HCI_PROBE_REJECTED = -4,
    ATS2851_HCI_PROBE_NO_CREDITS = -5,
};

struct ats2851_hci_probe_report {
    uint32_t version;
    uint32_t completed;
    uint16_t failed_opcode;
    uint8_t hci_status;
    uint8_t command_credits;
    /* Successful return parameters after Status, in HCI byte order. */
    uint8_t local_version[8];
    uint8_t local_features[8];
    uint8_t buffer_size[7];
    uint8_t address[6];
    uint8_t reserved[3];
};

/* Send one complete command. Return its reply byte count or a negative
 * transport error within wait_ms. Packets start at the HCI header. */
typedef int32_t (*ats2851_hci_exchange)(void *context, const uint8_t *command,
                                        uint32_t command_bytes, uint8_t *event,
                                        uint32_t event_capacity, uint32_t wait_ms);

/* Call with exclusive HCI command access and an initial command credit. */
int32_t ats2851_probe_hci(void *context, ats2851_hci_exchange exchange,
                         uint32_t wait_ms, struct ats2851_hci_probe_report *out);

#endif
