#ifndef ATS2851_REFERENCE_HCI_H
#define ATS2851_REFERENCE_HCI_H

#include <stdint.h>
#include "ats2851_hci_probe.h"
#include "ats2851_irq_probe.h"
#include "ats2851_module.h"

struct ats2851_reference_hci_binding {
    /* Controller dispatcher for this build. Returns 0 for acceptance
     * and -1 when it declines the packet. Borrow bytes during the call. */
    int32_t (*dispatch)(uint32_t kind, const uint8_t *bytes);
};

struct ats2851_reference_hci_v1 {
    uint32_t version;
    /* context points to a binding. Use complete command or ACL packets
     * beginning at their HCI header. Returns 1 for acceptance, 0 to retain
     * the packet, -1 for invalid input or -2 for an unexpected status. */
    int32_t (*send)(void *context, uint32_t kind, const uint8_t *bytes, uint32_t count);
    /* Copy an event or ACL packet into an initialized module HCI inbox.
     * Pass the verified readable extent of the borrowed packet. Returns
     * the inbox's enqueue status from ats2851_module.h. */
    int32_t (*receive)(const void *inbox, uint32_t kind, const uint8_t *bytes, uint32_t available);
};

const struct ats2851_reference_hci_v1 *ats2851_reference_hci_api(void);

enum ats2851_reference_probe_transport_status {
    ATS2851_REFERENCE_PROBE_BUDGET = -1,
    ATS2851_REFERENCE_PROBE_PENDING_INPUT = -2,
    ATS2851_REFERENCE_PROBE_INBOX_FAULT = -3,
    ATS2851_REFERENCE_PROBE_DISPATCH_FAULT = -4,
    ATS2851_REFERENCE_PROBE_WORKER_FAULT = -5,
};

struct ats2851_reference_hci_probe_report {
    struct ats2851_hci_probe_report hci;
    uint32_t worker_steps;
    uint32_t dispatch_attempts;
    uint32_t reply_pending;
    int32_t transport_status;
};

/* Run the read-only HCI probe on an initialized reference controller
 * with an initial command credit, an empty inbox, and exclusive HCI
 * ownership. The worker returns 0 for empty or 1 for pending work. Keep
 * radio IRQ delivery active. The positive budget counts worker calls
 * per command. The return uses ats2851_hci_probe_status. A nonzero
 * reply_pending requires the caller to settle any accepted command
 * before handing HCI back or retrying. An unrelated or oversized head
 * packet ends the probe and stays in the inbox. A consumed matching
 * terminal reply clears reply_pending even if its return data is invalid.
 * Confirm an available HCI command credit before running the probe again. */
int32_t ats2851_reference_hci_probe(const struct ats2851_reference_hci_binding *binding,
                                    const void *inbox, int32_t (*worker)(void),
                                    uint32_t worker_budget_per_command,
                                    struct ats2851_reference_hci_probe_report *out);

/* Transfer command credits from a successful probe of the same live
 * controller. Call once on a newly initialized module, before polling
 * or draining newer events. Keep the inbox and let those events update
 * the credits in order. With zero credits, the runtime waits for a grant
 * or its normal startup timeout. Returns 0 on success, -1 for invalid
 * arguments or report, or -2 if the module no longer accepts an initial
 * command credit count. */
int32_t ats2851_reference_hci_handoff(void *module,
                                     const struct ats2851_reference_hci_probe_report *report);

enum ats2851_hci_host_binding_mode {
    ATS2851_HCI_HOST_DETACH = 0,
    ATS2851_HCI_HOST_ATTACH = 1,
    ATS2851_HCI_HOST_ATTACH_SINGLE_CALLBACK = 2,
};

/* Quiesce controller callbacks and foreground inbox users before changing
 * the binding. Attach an initialized inbox or detach that same inbox.
 * SINGLE_CALLBACK allows the worker to use a free slot during ACL backpressure.
 * Use it when all receive callbacks run through the worker and each step
 * delivers at most one. Returns 0 for the requested binding, 1 when a
 * different inbox is bound, or -1 for invalid arguments. Keep the inbox
 * live until all callbacks have quiesced and it is detached. */
int32_t ats2851_reference_hci_bind_host(void *inbox, uint32_t attach);

/* Upper callback for a verified stock receive driver with the
 * (packet, exact count, HCI kind) ABI. Install after binding the inbox.
 * The packet stays readable until return. The A2DP runtime ignores
 * SCO. Malformed event or ACL input latches an inbox transport fault. */
void ats2851_reference_hci_host_received(const uint8_t *packet, uint32_t count, uint32_t kind);

struct ats2851_reference_hci_progress {
    uint32_t worker_steps;
    uint32_t inbound_packets;
    int32_t last_worker_status;
};

/* Run the verified nonblocking worker with a positive step budget. The
 * worker returns 1 for more work and 0 for an empty worker queue. Run in
 * the foreground with initialized, disjoint states and an exclusive output
 * report. The worker may enqueue into the inbox without reentering service
 * or accessing the module. The report counts calls and delivered packets,
 * and records the last worker return, or zero before any call.
 * The service yields when a drain fills the L2CAP signaling queue. While
 * input is deferred, the single-callback binding permits a worker step
 * if the inbox has space for its callback.
 * Returns 0 when the worker and inbox have no immediate work, 1 to request
 * another foreground pass, -1 for invalid arguments, -2 for a worker fault,
 * or a drain error from ats2851_module.h. Worker faults mark the module as
 * requiring a controller reset. The work hint is a snapshot. Invalid
 * arguments leave the report untouched. */
int32_t ats2851_reference_hci_service(const void *inbox, void *module, uint64_t now_ms,
                                      uint32_t budget, int32_t (*worker)(void),
                                      struct ats2851_reference_hci_progress *out);

struct ats2851_reference_runtime_binding {
    void *module;
    const void *inbox;
    int32_t (*worker)(void);
    void *uart;
    const struct ats2851_module_uart_io *uart_io;
    void *adc;
    const struct ats2851_module_adc_io *adc_io;
    int32_t (*adc_copy)(void *, uint32_t, int16_t *, uint32_t);
};

enum {
    ATS2851_REFERENCE_RUNTIME_SKIPPED = 5,
    ATS2851_REFERENCE_ADC_ARM_WAIT = 6,
    ATS2851_REFERENCE_ADC_ARMED = 7,
};

struct ats2851_reference_runtime_report {
    int32_t controller_status;
    int32_t uart_status;
    int32_t adc_status;
    struct ats2851_reference_hci_progress controller;
    struct ats2851_module_uart_counts uart;
    struct ats2851_module_adc_counts adc;
};

/* Use initialized disjoint states, a monotonic clock, and a positive
 * worker budget. Set adc, adc_io and adc_copy to null to omit ADC.
 * Calls the controller worker and drains HCI, polls UART and the
 * module, drains callbacks produced by that poll, then services ADC.
 * A controller fault skips a UART poll that has yet to start. ADC
 * still runs so it can stop an active DMA ring. Check each stage's
 * status in the report. SKIPPED means that stage was not called.
 * The controller's pending status is a sampled work hint. An accepted
 * HCI send during UART polling, a packet delivered afterward, PCM
 * accepted from the ADC, or UART work that can proceed requests another
 * tick. The first observation of a DMA completion awaiting counter reload
 * requests an immediate retry. Schedule further checks with the wakeup
 * helper. A full UART receive slice can leave more data in the hardware
 * FIFO. Completing a restart Ready frame requests a follow-up for the
 * player's response. A stalled UART still needs its usual wakeup or poll.
 * During ADC shutdown, continue polling through STOPPED with DMA IRQs masked.
 * Returns 0 with a report or -1 for invalid arguments. */
int32_t ats2851_reference_runtime_tick(const struct ats2851_reference_runtime_binding *binding,
                                       uint64_t now_ms, uint32_t worker_budget,
                                       struct ats2851_reference_runtime_report *out);

/* Query the initialized module after a tick. Returns 1 and writes an
 * absolute protocol timeout in the tick's monotonic clock, 0 if none is
 * armed, or -1 on invalid arguments. The result is unchanged on 0 or -1.
 * Serialize the query with the foreground poll. Requery after activity and
 * service any earlier IRQ or immediate-work hint. A due timeout needs a
 * foreground pass. Worker, UART and DMA polling needs remain board-owned. */
int32_t ats2851_reference_runtime_next_deadline(const void *module, uint64_t *deadline_ms);

enum ats2851_reference_wake_status {
    ATS2851_REFERENCE_WAKE_CLOCK_UNAVAILABLE = -5,
    ATS2851_REFERENCE_WAKE_IDLE = 0,
    ATS2851_REFERENCE_WAKE_ARMED = 1,
    ATS2851_REFERENCE_WAKE_DUE = 2,
};

/* Replace the protocol alarm using Timer0. Initialize timer_state through
 * ats2851_probe_irq_api and keep it separate from the module. Supply a fresh
 * sample of the runtime's clock and the measured Timer0 frequency. A long
 * wait arms at most 0xffffff ticks. On the IRQ, take_timer0 acknowledges
 * it and the foreground can tick and schedule again. DUE requests an
 * immediate tick. IDLE leaves no protocol alarm. Profile deadlines wait
 * for UART service if their reply queue lacks room. Controller deadlines
 * still arm. Service other device wakeups and immediate work independently.
 * Serialize this call with the foreground, Timer0 IRQ, and IRQ mask-bank
 * updates. The board owns the clock, IRQ routing and exclusive use of
 * Timer0. Negative values are IRQ
 * errors. Keep the state for cancellation or retry after a setup error. */
int32_t ats2851_reference_runtime_arm_timer0(const void *module, void *timer_state,
                                            const struct ats2851_irq_io *io, uint64_t now_ms,
                                            uint32_t ticks_per_second, uint32_t attempts);

/* Use the same alarm and Timer0 ownership as arm_timer0. Include pending
 * ADC shutdown and reload checks from the tick binding, even after an
 * HCI fault or an ADC error. adc_poll_ms is the board's delay for another
 * foreground poll when no earlier protocol deadline applies. A reload
 * retry is capped below one DMA half-buffer period. Zero asks for DUE.
 * Inspect the tick report separately for faults and immediate work.
 * Keep the ring reserved through STOPPED and until device writes quiesce. */
int32_t ats2851_reference_runtime_arm_wakeup(const struct ats2851_reference_runtime_binding *binding,
                                             void *timer_state, const struct ats2851_irq_io *io,
                                             uint64_t now_ms, uint32_t timer_hz, uint32_t attempts,
                                             uint32_t adc_poll_ms);

/* Use a fresh Timer1 sample instead of a caller-supplied timestamp and
 * schedule clock maintenance within half the Timer1 counter's wrap
 * period. The clock state is initialized and separate from the alarm
 * and binding. Sample Timer1 after each wake and before rearming. A lost
 * clock returns CLOCK_UNAVAILABLE. The loader handles that error and
 * continues servicing earlier interrupts and immediate work. */
int32_t ats2851_reference_runtime_arm_clocked_wakeup(
    const struct ats2851_reference_runtime_binding *binding, const void *clock_state,
    void *timer_state, const struct ats2851_irq_io *io, uint32_t timer_hz,
    uint32_t attempts, uint32_t adc_poll_ms);

/* Include a foreground poll service_poll_ms after the latest Timer1
 * sample. Earlier runtime or clock maintenance deadlines take priority.
 * Pass zero to use the regular clocked wakeup policy. */
int32_t ats2851_reference_runtime_arm_clocked_wakeup_bounded(
    const struct ats2851_reference_runtime_binding *binding, const void *clock_state,
    void *timer_state, const struct ats2851_irq_io *io, uint32_t timer_hz,
    uint32_t attempts, uint32_t adc_poll_ms, uint32_t service_poll_ms);

struct ats2851_reference_capture_plan {
    uint32_t channel;
    uint32_t destination;
    uint32_t frames; /* Whole ring, in interleaved frames. */
    uint32_t adc_mask;
    uint32_t (*arm_allowed)(void *adc_io_context);
};

/* Configure the ADC and reserve the ring before using the managed tick.
 * Keep the plan, ADC state and ring live through STOPPED. After STOPPED,
 * confirm that bus writes have quiesced before releasing the ring or
 * allowing a new arm. arm_allowed returns nonzero when the configured
 * ring is safe to arm. The managed tick calls it only while the ADC
 * state owns no ring and the module has an eligible capture interval.
 * The ADC stage reports ARM_WAIT, ARMED or the existing ADC status.
 * ARMED starts capture. DMA polling begins on a subsequent tick.
 * STOPPED requests another tick when the module still has an active
 * capture interval.
 * After a capture fault, the old interval reports CAPTURE_GAP before
 * the board callback. Use a fresh interval before rearming. */
int32_t ats2851_reference_runtime_tick_managed(const struct ats2851_reference_runtime_binding *binding,
                                               const struct ats2851_reference_capture_plan *plan,
                                               uint64_t now_ms, uint32_t worker_budget,
                                               struct ats2851_reference_runtime_report *out);

struct ats2851_reference_ram_region {
    uint32_t base;
    uint32_t bytes;
};

struct ats2851_reference_layout_request {
    struct ats2851_reference_ram_region arena; /* Loader-owned CPU RAM. */
    struct ats2851_reference_ram_region image; /* Linked SRAM extent including BSS. */
    uint32_t stack_bytes;
    uint32_t dma_frames;
    uint32_t adc_mask;
    uint32_t dma_align; /* Alignment of the ring and each half in bytes. */
};

struct ats2851_reference_layout {
    uint32_t bytes_needed;
    struct ats2851_reference_ram_region module, inbox, uart, adc, dma, stack;
    uint32_t stack_top;
};

struct ats2851_reference_timed_layout {
    struct ats2851_reference_layout runtime;
    struct ats2851_reference_ram_region timer0, timer1;
};

/* Plan the runtime's working regions inside the board's contiguous RAM.
 * The function accesses only the request and result. Pass zero for all
 * three DMA fields to omit ADC. The DMA result is a CPU address. The
 * board supplies its bus mapping, cache policy and all other reservations.
 * Returns 0 for a usable plan, -1 for invalid input, -2 if the arena is
 * too small or -3 if the used range intersects the writable image.
 * XIP builds reserve the linked flash bytes and return -4 for a conflict.
 * kseg0 and kseg1 aliases are included in the overlap checks. The report
 * is filled for every status except -1. Use addresses only on success. */
int32_t ats2851_reference_runtime_layout(const struct ats2851_reference_layout_request *request,
                                         struct ats2851_reference_layout *out);

/* Standalone layout probe. Checks the used arena and the entire writable
 * image against each supplied reservation, including cached and uncached
 * aliases. The reservations may overlap each other. Pass count=0 to omit
 * them. Keep the request and reservation array live and immutable for the
 * call and supply a separate writable report. The probe adds status -4
 * for a reservation conflict. The report is filled for every status
 * except -1. The candidate addresses are usable only on status 0 and only
 * in board-verified RAM. */
int32_t ats2851_reference_runtime_layout_checked(const struct ats2851_reference_layout_request *request,
                                                const struct ats2851_reference_ram_region *reserved,
                                                uint32_t count, struct ats2851_reference_layout *out);

/* Plan the same runtime regions plus Timer0 alarm and Timer1 clock state.
 * Apply the same reservation rules and status codes as the checked probe.
 * runtime.bytes_needed includes both timer regions and stack alignment.
 * Initialize each timer state through its respective API before use. */
int32_t ats2851_reference_runtime_layout_timed(const struct ats2851_reference_layout_request *request,
                                              const struct ats2851_reference_ram_region *reserved,
                                              uint32_t count, struct ats2851_reference_timed_layout *out);

#endif
