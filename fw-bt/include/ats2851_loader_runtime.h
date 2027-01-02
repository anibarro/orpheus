#ifndef ATS2851_LOADER_RUNTIME_H
#define ATS2851_LOADER_RUNTIME_H

#include "ats2851_loader_bond_nor.h"
#include "ats2851_reference_hci.h"
#include "ats2851_timer_probe.h"

struct ats2851_loader_runtime {
    const struct ats2851_reference_runtime_binding *binding;
    const struct ats2851_reference_capture_plan *capture; /* Null for an unmanaged ring. */
    void *clock_state;
    void *clock_context;
    uint32_t (*clock_read)(void *, uint32_t);
    void *alarm_state;
    const struct ats2851_irq_io *alarm_io;
    uint32_t alarm_hz;
    uint32_t alarm_attempts;
    uint32_t adc_poll_ms; /* A nonzero value also schedules managed ARM_WAIT retries. */
    uint32_t worker_budget;
    uint32_t service_poll_ms; /* Zero leaves foreground polling to normal wakes. */
    const struct ats2851_bonds_v2 *bond_api; /* Table selected at startup. */
};

struct ats2851_loader_adc {
    const struct ats2851_module_adc_io *io;
    uint32_t channel;
    /* Borrow the CPU region for this call. Translate the entire ring
     * using io->context. Return zero and write its contiguous DMA bus
     * base on success. */
    int32_t (*map_ring)(void *, const struct ats2851_reference_ram_region *, uint32_t *);
    int32_t (*copy_half)(void *, uint32_t, int16_t *, uint32_t);
    uint32_t (*arm_allowed)(void *);
};

struct ats2851_loader_startup {
    struct ats2851_reference_layout_request layout;
    const struct ats2851_reference_ram_region *reserved;
    uint32_t reservation_count;
    const struct ats2851_rtp_seed *seed;
    uint64_t now_ms;
    uint32_t sample_rate, uart_index;
    int32_t (*worker)(void);
    const struct ats2851_module_uart_io *uart_io;
    const struct ats2851_loader_adc *adc;
    void *clock_context;
    uint32_t (*clock_read)(void *, uint32_t);
    uint32_t clock_hz;
    const struct ats2851_irq_io *alarm_io;
    uint32_t alarm_hz, alarm_attempts, adc_poll_ms, worker_budget;
    uint32_t service_poll_ms;
    const struct ats2851_bond_flash *bond_flash; /* Optional startup read callback. */
    const struct ats2851_bonds_v2 *bond_api; /* Optional matching RAM journal companion. */
    uint32_t flush_bonds_on_shutdown; /* Opt-in for a board that services saves. */
    struct ats2851_reference_ram_region bond_image; /* Full companion extent, or zero. */
};

struct ats2851_loader_instance {
    struct ats2851_reference_timed_layout layout;
    struct ats2851_reference_runtime_binding binding;
    struct ats2851_reference_capture_plan capture;
    struct ats2851_loader_runtime runtime;
    uint32_t bonds_restored; /* 1 when startup loaded a committed journal record. */
};

enum ats2851_loader_start_status {
    ATS2851_LOADER_START_INVALID = -1,
    ATS2851_LOADER_START_ARENA_SMALL = -2,
    ATS2851_LOADER_START_IMAGE_OVERLAP = -3,
    ATS2851_LOADER_START_RESERVED = -4,
    ATS2851_LOADER_START_ABI = -5,
    ATS2851_LOADER_START_DMA_ADDRESS = -6,
    ATS2851_LOADER_START_CLOCK = -7,
    ATS2851_LOADER_START_STATE = -8,
    ATS2851_LOADER_START_BONDS = -9,
    ATS2851_LOADER_START_CODE_SYNC = -10,
    ATS2851_LOADER_START_OK = 0,
};

/* After loading the main image, check its RAM plan and the proposed
 * companion extent before loading the companion. Reads only the layout,
 * bond_image and reservation fields from config. XIP builds reserve the
 * linked flash bytes automatically. Publishes out on success. Supply
 * board-verified ranges and put the companion in bond_image and other
 * regions in reserved. */
int32_t ats2851_loader_runtime_plan(const struct ats2851_loader_startup *config,
                                     struct ats2851_reference_timed_layout *out);

/* After initializing the main image, use a trusted flat companion built
 * for config->bond_image.base. Supply the full blob and its reported entry
 * offset. The source must be disjoint from the destination through all
 * aliases. Keep the loader, configuration, callbacks, output and active
 * stack outside the destination and quiesce its old users. sync_code
 * publishes CPU stores through the executable alias and returns zero on
 * success. Pass ats2851_loader_sync_code when the board uses the primary
 * cache routine in loader/cache.S. On success use the returned table as
 * config->bond_api. Reload the slot after a synchronization or ABI failure. */
int32_t ats2851_loader_runtime_load_bond_image(
    const struct ats2851_loader_startup *config, const void *source, uint32_t bytes,
    uint32_t entry_offset, int32_t (*sync_code)(const void *, uint32_t),
    const struct ats2851_bonds_v2 **out);

/* Start after the image is loaded and its linked SRAM is initialized.
 * The board owns the arena, reserves the active loader stack and any
 * other live RAM, configures Timer1 and the UART and holds controller
 * callbacks quiesced. Keep DMA from writing into the arena. Place the
 * configuration, reserved list, seed, callback storage and output outside
 * the writable arena. Keep the instance at this address and keep its I/O
 * tables and contexts live.
 * Supply stereo ADC mask 3 for managed capture or zero all layout DMA
 * fields and omit adc. The board handles cache coherency and DMA IRQs.
 * Optional bond_flash supplies read access to the board's bond banks.
 * Startup borrows it during the call and restores a committed record
 * before foreground or callback delivery starts. A nonnull bond_api
 * comes from the RAM journal built from the same pre-link object as the
 * runtime. Supply its full loaded extent including BSS in bond_image.
 * The table and both operations must live in that extent. Keep the
 * selected table and its image live through runtime saves. A different
 * build ID returns START_ABI before restoring state or reading the banks.
 * With bond_flash and a scheduled save path, set flush_bonds_on_shutdown
 * to 1 to hold the successful UART shutdown reply for a pending save
 * within the protocol deadline.
 * Success initializes the planned states and publishes out. A failure
 * leaves out unchanged. The arena may have been initialized in part.
 * The board binds the controller callback and can pass the planned
 * stack to ats2851_loader_call_on_stack from ats2851_loader.h. */
int32_t ats2851_loader_runtime_start(const struct ats2851_loader_startup *config,
                                     struct ats2851_loader_instance *out);

struct ats2851_loader_observation {
    struct ats2851_reference_runtime_report tick;
    uint64_t now_ms;
    int32_t clock_status;
    int32_t alarm_status;
};

enum ats2851_loader_action {
    ATS2851_LOADER_INVALID = -1,
    ATS2851_LOADER_CLOCK_ERROR = -2,
    ATS2851_LOADER_ALARM_ERROR = -3,
    ATS2851_LOADER_TICK_ERROR = -4,
    ATS2851_LOADER_RECOVERY_ERROR = -5,
    ATS2851_LOADER_WAIT = 0,
    ATS2851_LOADER_AGAIN = 1,
    ATS2851_LOADER_RECOVER_CONTROLLER = 2,
    ATS2851_LOADER_RECOVERY_PENDING = 3,
};

struct ats2851_loader_idle_io {
    void *context;
    uint32_t (*lock)(void *context);
    void (*unlock)(void *context, uint32_t key);
    uint32_t (*pending)(void *context);
    void (*wait)(void *context);
};

/* Link loader/runtime.c on the loader side. Use live, initialized
 * runtime, Timer1 and Timer0 states. The foreground owns Timer0
 * acknowledgment and serializes it with IRQ work when calling this helper.
 * WAIT permits a guarded idle check. AGAIN requests another turn.
 * RECOVER_CONTROLLER reports a stopped or omitted ADC ring and a
 * disarmed Timer0. Confirm device writes have
 * quiesced before reusing the ring. Inspect tick status for UART and ADC
 * handling after a nonnegative result. On clock or alarm errors, inspect
 * the corresponding status and keep the state live for recovery. A
 * later turn retries cleanup of a partially configured Timer0 alarm. */
int32_t ats2851_loader_runtime_turn(const struct ats2851_loader_runtime *runtime,
                                    struct ats2851_loader_observation *observation);

/* Use the observation from a turn that returned WAIT. lock establishes a
 * guard that serializes wake-source handlers with the checks. The loader
 * rechecks deliverable inbox input. pending samples board work, including
 * Timer0, DMA, UART and the worker.
 * wait runs with the guard held. Its idle entry must preserve wake events
 * that become pending after the checks. It returns with the guard held
 * so unlock can restore the saved key.
 * Return AGAIN if work was already pending, WAIT after invoking the
 * board wait hook, or a negative loader error. Run a turn after either
 * nonnegative result. */
int32_t ats2851_loader_runtime_wait(const struct ats2851_loader_runtime *runtime,
                                    const struct ats2851_loader_observation *observation,
                                    const struct ats2851_loader_idle_io *io);

/* Rebase after the board restores full-range Timer1 and Timer0 access.
 * Provide the last successful clock reading in observation->now_ms and
 * a baseline in the same time domain at or after that reading. Account
 * for the outage using a board time source if available. The helper
 * cancels the owned alarm and takes a new Timer1 baseline. On AGAIN,
 * resume the existing runtime with another turn. On error, retain the
 * last reading for a retry. Use the same foreground and IRQ
 * serialization as runtime_turn. */
int32_t ats2851_loader_runtime_rebase_clock(const struct ats2851_loader_runtime *runtime,
                                            uint32_t clock_hz, uint64_t baseline_ms,
                                            struct ats2851_loader_observation *observation);

enum ats2851_loader_bond_schedule_status {
    ATS2851_LOADER_BOND_SAVE_CLOCK_ERROR = -3,
    ATS2851_LOADER_BOND_SAVE_DEFERRED = 2,
    ATS2851_LOADER_BOND_SAVE_CLEAN = 3,
};

/* Run a guarded save for dirty bonds using the latest successful turn.
 * Use the table selected during startup. It must match the running
 * image's build ID and support persistence.
 * Check the controller work hint, UART status and ADC state, then query
 * the live capture interval, HCI inbox and protocol deadline.
 * Supply the board's nonzero budget for acquisition, save and return to
 * the foreground. DEFERRED and CLEAN leave the guard free. The acquire hook
 * owns the final board check for asynchronous wake sources and I/O.
 * Once a save owns the guard, call again from RAM to finish it. The
 * ordinary save-step statuses and journal result apply. */
int32_t ats2851_loader_runtime_save_bonds(const struct ats2851_loader_runtime *runtime,
                                         struct ats2851_loader_observation *observation,
                                         uint32_t budget_ms, const struct ats2851_bonds_v2 *bonds,
                                         const struct ats2851_bond_flash *flash,
                                         const struct ats2851_loader_bond_guard *guard,
                                         struct ats2851_loader_bond_save *save);

/* Reinitialize software after the board has stopped DMA, quiesced
 * controller callbacks and reset the hardware. Keep callbacks quiesced
 * during the call. Supply a fresh RTP seed and the current clock time.
 * uart_fresh_boundary is 1 after a wire reset, or 0 to finish an old
 * partial frame. A latched UART fault returns ATS2851_UART_ERROR when
 * uart_fresh_boundary is zero and leaves the inbox intact. Remain
 * quiesced if reinitialization fails. */
int32_t ats2851_loader_runtime_restart(const struct ats2851_reference_runtime_binding *binding,
                                       uint64_t now_ms, const struct ats2851_rtp_seed *seed,
                                       uint32_t uart_fresh_boundary);

enum ats2851_loader_recovery_phase {
    ATS2851_LOADER_QUIESCE = 0,
    ATS2851_LOADER_RESET,
    ATS2851_LOADER_RESTART_RUNTIME,
    ATS2851_LOADER_RESUME,
    ATS2851_LOADER_RECOVERY_COMPLETE,
};

struct ats2851_loader_recovery {
    enum ats2851_loader_recovery_phase phase;
    int32_t status; /* Raw status from the current phase. */
};

struct ats2851_loader_recovery_io {
    void *context;
    /* Confirm device writes have quiesced and stop old callback delivery. */
    int32_t (*quiesce)(void *context);
    /* Reset the controller. Hold host callbacks quiesced through startup. */
    int32_t (*reset)(void *context);
    /* Establish callback delivery for the new session on success. */
    int32_t (*resume)(void *context);
};

/* Start with a zeroed recovery record and the observation from
 * RECOVER_CONTROLLER. Keep the runtime, observation and recovery record
 * live for the operation. Hooks return 0 for completion, positive when
 * pending, and negative on error. After quiesce completes, keep callback
 * delivery disabled until resume succeeds. Poll the current phase on
 * RECOVERY_PENDING. On
 * RECOVERY_ERROR inspect recovery->status and resolve the failed phase
 * before retry. A CLOCK_ERROR during the software restart can use the
 * clock rebase helper. Retry recovery after rebasing. Run foreground turns
 * again once recovery returns AGAIN. */
int32_t ats2851_loader_runtime_recover(const struct ats2851_loader_runtime *runtime,
                                       struct ats2851_loader_observation *observation,
                                       const struct ats2851_loader_recovery_io *io,
                                       const struct ats2851_rtp_seed *seed, uint32_t uart_fresh_boundary,
                                       struct ats2851_loader_recovery *recovery);

#endif
