#ifndef ATS2851_MODULE_H
#define ATS2851_MODULE_H

#include <stdint.h>

enum ats2851_module_error {
    ATS2851_INVALID_ARGUMENTS = -1,
    ATS2851_UART_ERROR = -2,
    ATS2851_HCI_ERROR = -3,
    ATS2851_RESET_REQUIRED = -4,
    ATS2851_STALE_CAPTURE = -5,
};

enum ats2851_hci_kind {
    ATS2851_HCI_COMMAND = 1,
    ATS2851_HCI_ACL = 2,
    ATS2851_HCI_EVENT = 4,
};

struct ats2851_rtp_seed {
    uint16_t sequence;
    uint32_t timestamp;
    uint32_t ssrc;
};

struct ats2851_module_outputs {
    void *context;
    int32_t (*uart)(void *context, const uint8_t *bytes, uint32_t count);
    /* Positive accepts the whole packet, zero defers it, and a negative
     * result requires controller reset before another send. */
    int32_t (*hci)(void *context, uint32_t kind, const uint8_t *bytes, uint32_t count);
};

struct ats2851_capture_info {
    uint32_t generation;
    uint32_t sample_rate;
    uint32_t channels;
};

struct ats2851_module_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    int32_t (*init)(void *state, uint32_t sample_rate, const struct ats2851_rtp_seed *seed);
    int32_t (*poll)(void *state, uint64_t now_ms, const struct ats2851_module_outputs *out);
    int32_t (*uart)(void *state, uint64_t now_ms, const uint8_t *data, uint32_t count,
                    const struct ats2851_module_outputs *out);
    int32_t (*hci)(void *state, uint64_t now_ms, uint32_t kind, const uint8_t *data, uint32_t count);
    int32_t (*capture)(void *state, struct ats2851_capture_info *info);
    int32_t (*pcm)(void *state, uint32_t generation, const int16_t *samples, uint32_t count);
    int32_t (*gap)(void *state, uint32_t generation, uint32_t missing_frames);
    int32_t (*restart)(void *state, uint64_t now_ms, const struct ats2851_rtp_seed *seed);
};

const struct ats2851_module_v1 *ats2851_module_api(void);

struct ats2851_module_uart_io {
    void *context;
    uint32_t (*read)(void *context, uint32_t address);
    void (*write)(void *context, uint32_t address, uint32_t value);
    uint32_t (*host_busy)(void *context); /* Return 1 for busy, or 0 if TX can proceed. */
    /* Same status contract as ats2851_module_outputs.hci. */
    int32_t (*hci)(void *context, uint32_t kind, const uint8_t *bytes, uint32_t count);
};

struct ats2851_module_uart_counts {
    uint32_t received;
    uint32_t sent;
    uint32_t wire_errors;
};

struct ats2851_module_uart_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    int32_t (*init)(void *state, uint32_t uart_index);
    /* Service UART and runtime work once. Write counts on a zero return. */
    int32_t (*poll)(void *state, void *module, uint64_t now_ms,
                    const struct ats2851_module_uart_io *io,
                    struct ats2851_module_uart_counts *counts);
    /* A fresh frame boundary allows both queues and a wire fault to be
     * cleared. Preserving the old boundary with a latched wire fault
     * returns ATS2851_UART_ERROR. */
    int32_t (*prepare_restart)(void *state, uint32_t fresh_boundary);
};

const struct ats2851_module_uart_v1 *ats2851_module_uart_api(void);

enum ats2851_hci_rx_status {
    ATS2851_HCI_RX_INVALID = -1,
    ATS2851_HCI_RX_UNSUPPORTED = -2,
    ATS2851_HCI_RX_MALFORMED = -3,
    ATS2851_HCI_RX_RESET_REQUIRED = -4,
    ATS2851_HCI_RX_OVERFLOW = -5,
    ATS2851_HCI_RX_CONCURRENT = -6,
    ATS2851_HCI_RX_REJECTED = -7,
};

struct ats2851_hci_rx_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    uint32_t packet_slots;
    uint32_t max_packet_bytes;
    int32_t (*init)(void *state);
    /* Copy a complete event or ACL packet without a transport indicator.
     * An HCI Hardware Error latches RESET_REQUIRED even when the packet
     * slots are full. The first report is accepted, and subsequent
     * input returns RESET_REQUIRED until the inbox is reset. */
    int32_t (*enqueue)(const void *state, const uint8_t *data, uint32_t count, uint32_t kind);
    /* Return 1 for a delivered packet or 0 when empty or waiting for
     * profile queue space. Poll the module to make room for deferred ACL
     * input. A Number Of Completed Packets event can pass deferred ACL
     * to restore transmit credits in controller event order.
     * A successful Disconnection Complete for the active link lets the
     * foreground drain events through the disconnect in controller order.
     * A latched Hardware Error requires controller reset on the next drain.
     * REJECTED reports the first rejected packet and puts
     * the module into the controller reset-required state. */
    int32_t (*drain_one)(const void *state, void *module, uint64_t now_ms);
    /* Call only after the callback and foreground consumer have quiesced. */
    int32_t (*reset)(void *state);
};

const struct ats2851_hci_rx_v1 *ats2851_module_hci_rx_api(void);

/* Sample an initialized inbox. Returns 1 for a queued packet or latched
 * fault, 0 when idle, or -1 for an invalid pointer. A controller callback
 * can enqueue concurrently. Serialize with initialization and reset. */
int32_t ats2851_module_hci_rx_pending(const void *state);

/* Sample whether the inbox holds a deliverable packet or fault. Call
 * from the foreground with live, disjoint inbox and module states.
 * Returns 1 when service can proceed, 0 when empty or blocked, or -1
 * for invalid arguments. The producer can enqueue concurrently. */
int32_t ats2851_module_hci_rx_runnable(const void *state, const void *module);

enum ats2851_module_adc_status {
    ATS2851_ADC_COPY_FAILED = -9,
    ATS2851_ADC_STOP_UNVERIFIED = -8,
    ATS2851_ADC_UNAVAILABLE = -7,
    ATS2851_ADC_CHANNEL_STOPPED = -6,
    ATS2851_ADC_OVERRUN = -5,
    ATS2851_ADC_CAPTURE_GAP = -4,
    ATS2851_ADC_BUSY = -3,
    ATS2851_ADC_INACTIVE = -2,
    ATS2851_ADC_INVALID_ARGUMENTS = -1,
    ATS2851_ADC_PENDING = 0,
    ATS2851_ADC_SUBMITTED = 1,
    ATS2851_ADC_BACKPRESSURE = 2,
    ATS2851_ADC_STOP_PENDING = 3,
    ATS2851_ADC_STOPPED = 4,
};

struct ats2851_module_adc_io {
    void *context;
    uint32_t (*read)(void *context, uint32_t address);
    void (*write)(void *context, uint32_t address, uint32_t value);
    /* Fill the whole CPU staging slice from DMA half 0 or 1. */
    void (*copy_half)(void *context, uint32_t half, int16_t *samples, uint32_t count);
};

struct ats2851_module_adc_counts {
    uint32_t accepted;
    /* Samples retained after BACKPRESSURE. A later terminal DMA fault
     * discards the last reported remainder. */
    uint32_t remaining;
};

/* init, start and request_stop return zero on success. poll returns a status. */
struct ats2851_module_adc_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    uint32_t max_half_samples;
    int32_t (*init)(void *state);
    int32_t (*start)(void *state, const void *module, uint32_t channel, uint32_t destination,
                     uint32_t frames, const struct ats2851_module_adc_io *io);
    int32_t (*poll)(void *state, void *module, const struct ats2851_module_adc_io *io,
                    struct ats2851_module_adc_counts *counts);
    int32_t (*request_stop)(void *state, const struct ats2851_module_adc_io *io);
};

const struct ats2851_module_adc_v1 *ats2851_module_adc_api(void);

/* Use the v1 table to initialize the state and service this ring. Own the
 * ADC, FIFO and DMA channel. Keep the configured ADC and path clocks
 * enabled and start with the FIFO and digital channels disabled. The ADC
 * mask selects converter 1, 2, or both (3) and must match the PCM width.
 * A STOP_PENDING result from start, or STOP_UNVERIFIED from poll, retains
 * the ring. Keep polling until STOPPED and confirm device writes have
 * quiesced before releasing the buffer. */
int32_t ats2851_module_adc_start_managed(void *state, const void *module, uint32_t channel,
                                        uint32_t destination, uint32_t frames, uint32_t adc_mask,
                                        const struct ats2851_module_adc_io *io);

/* Return zero from copy only after filling the full staging slice. The
 * checked entry uses io->context. With managed start the legacy copy_half
 * field may be null. COPY_FAILED discards staging and initiates shutdown.
 * Keep the ring alive until STOPPED and use a fresh capture interval. */
int32_t ats2851_module_adc_poll_checked(void *state, void *module,
                                       const struct ats2851_module_adc_io *io,
                                       struct ats2851_module_adc_counts *counts,
                                       int32_t (*copy)(void *, uint32_t, int16_t *, uint32_t));

enum ats2851_bond_error {
    ATS2851_BOND_FLASH = -6,
    ATS2851_BOND_VERIFY = -7,
    ATS2851_BOND_GENERATIONS = -8,
    ATS2851_BOND_BUSY = -9,
    ATS2851_BOND_EXTERNAL_REQUIRED = -10,
};

enum ats2851_bond_bank {
    ATS2851_BOND_BANK_A = 0,
    ATS2851_BOND_BANK_B = 1,
};

enum ats2851_bond_part {
    ATS2851_BOND_BODY = 0,
    ATS2851_BOND_MARKER = 1,
};

/* Callbacks return zero on completed success. Restore uses only read. */
struct ats2851_bond_flash {
    void *context;
    int32_t (*read)(void *context, uint32_t bank, uint8_t *body, uint32_t body_bytes,
                    uint8_t *marker, uint32_t marker_bytes);
    int32_t (*erase)(void *context, uint32_t bank);
    int32_t (*program)(void *context, uint32_t bank, uint32_t part,
                       const uint8_t *bytes, uint32_t count);
};

#define ATS2851_BONDS_API_VERSION 2

struct ats2851_bonds_v2 {
    uint32_t version;
    uint32_t body_bytes;
    uint32_t marker_bytes;
    int32_t (*restore)(void *state, const struct ats2851_bond_flash *flash);
    int32_t (*save)(void *state, const struct ats2851_bond_flash *flash);
    uint32_t can_persist; /* 1 when save and restore are implemented. */
    uint8_t build_id[16]; /* Zero for builds that cannot use a separate companion. */
};

const struct ats2851_bonds_v2 *ats2851_module_bonds_api(void);

/* Returns 1 for pending changes, 0 for a clean table, or -1 for invalid
 * state. Serialize with foreground calls. A verified save or restoration
 * of a committed record clears the flag. */
int32_t ats2851_module_bonds_pending(void *state);

/* Enable the bounded wait for an orderly bond save before reporting
 * shutdown complete. Call before accepting UART input. */
int32_t ats2851_module_enable_shutdown_bond_flush(void *state);

#endif
