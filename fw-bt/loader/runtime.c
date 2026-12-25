#include "ats2851_loader_runtime.h"

static int fits(const struct ats2851_reference_ram_region *region, uint32_t bytes, uint32_t align)
{
    return bytes && align && region->base && region->bytes >= bytes && region->base % align == 0;
}

static int contains(const struct ats2851_reference_ram_region *region, uintptr_t address, uint32_t bytes)
{
    return region->base && address >= region->base && bytes <= region->bytes &&
           address - region->base <= region->bytes - bytes;
}

static int bond_entry_inside(const struct ats2851_reference_ram_region *region, uintptr_t entry)
{
    return entry % 4 == 0 && contains(region, entry, 4);
}

int32_t ats2851_loader_runtime_plan(const struct ats2851_loader_startup *config,
                                     struct ats2851_reference_timed_layout *out)
{
    if (!config || !out || (config->bond_image.base == 0) != (config->bond_image.bytes == 0))
        return ATS2851_LOADER_START_INVALID;

    struct ats2851_reference_timed_layout layout;
    int32_t status = ats2851_reference_runtime_layout_timed(
        &config->layout, config->reserved, config->reservation_count, &layout);
    if (status) return status;

    if (config->bond_image.bytes) {
        struct ats2851_reference_layout_request companion = config->layout;
        companion.image = config->bond_image;
        status = ats2851_reference_runtime_layout_timed(&companion, &config->layout.image, 1, &layout);
        if (status) return status;
        if (config->reservation_count) {
            status = ats2851_reference_runtime_layout_timed(
                &companion, config->reserved, config->reservation_count, &layout);
            if (status) return status;
        }
    }

    *out = layout;
    return ATS2851_LOADER_START_OK;
}

static int bond_api_matches(const struct ats2851_bonds_v2 *builtin, const struct ats2851_bonds_v2 *bonds)
{
    if (!builtin || builtin->version != ATS2851_BONDS_API_VERSION ||
        !bonds || bonds->version != ATS2851_BONDS_API_VERSION ||
        bonds->body_bytes != builtin->body_bytes || bonds->marker_bytes != builtin->marker_bytes)
        return 0;
    if (bonds == builtin) return 1;

    uint8_t nonzero = 0;
    for (unsigned i = 0; i < sizeof builtin->build_id; ++i) {
        if (bonds->build_id[i] != builtin->build_id[i]) return 0;
        nonzero |= builtin->build_id[i];
    }
    return nonzero != 0;
}

static int32_t bond_api_status(const struct ats2851_reference_ram_region *region,
                               const struct ats2851_bonds_v2 *builtin, const struct ats2851_bonds_v2 *bonds)
{
    const int external = bonds != builtin;
    uintptr_t table = (uintptr_t)bonds;
    if (external && (table % _Alignof(struct ats2851_bonds_v2) || !contains(region, table, sizeof *bonds)))
        return ATS2851_LOADER_START_ABI;
    if (!bond_api_matches(builtin, bonds) || !bonds->restore || !bonds->save)
        return ATS2851_LOADER_START_ABI;
    if (external && (!bond_entry_inside(region, (uintptr_t)bonds->restore) ||
                      !bond_entry_inside(region, (uintptr_t)bonds->save)))
        return ATS2851_LOADER_START_ABI;
    return bonds->can_persist == 1 ? ATS2851_LOADER_START_OK : ATS2851_LOADER_START_BONDS;
}

static uint32_t direct_alias(uint32_t address)
{
    return address >= 0x80000000u && address < 0xc0000000u ? address & 0x1fffffffu : address;
}

static int disjoint_copy(uintptr_t source, uint32_t destination, uint32_t bytes)
{
    uint32_t base = (uint32_t)source;
    if (source != base) return 0;
    uint32_t last = UINT32_MAX;
    if (base < 0x80000000u) last = 0x7fffffffu;
    else if (base < 0xc0000000u) last = base | 0x1fffffffu;
    if (bytes - 1 > last - base) return 0;
    base = direct_alias(base);
    destination = direct_alias(destination);
    return base < destination ? destination - base >= bytes : base - destination >= bytes;
}

int32_t ats2851_loader_runtime_load_bond_image(
    const struct ats2851_loader_startup *config, const void *source, uint32_t bytes,
    uint32_t entry_offset, int32_t (*sync_code)(const void *, uint32_t),
    const struct ats2851_bonds_v2 **out)
{
    struct ats2851_reference_timed_layout layout;
    if (!config || !source || !sync_code || !out || bytes != config->bond_image.bytes || bytes < 4 ||
        entry_offset > bytes - 4 || (config->bond_image.base | entry_offset) % 4 ||
        !disjoint_copy((uintptr_t)source, config->bond_image.base, bytes))
        return ATS2851_LOADER_START_INVALID;

    int32_t status = ats2851_loader_runtime_plan(config, &layout);
    if (status) return status;

    uint8_t *destination = (void *)(uintptr_t)config->bond_image.base;
    const uint8_t *data = source;
    for (uint32_t i = 0; i < bytes; ++i) destination[i] = data[i];
    if (sync_code(destination, bytes)) return ATS2851_LOADER_START_CODE_SYNC;

    typedef const struct ats2851_bonds_v2 *(*bond_entry)(void);
    bond_entry entry = (bond_entry)(uintptr_t)(destination + entry_offset);
    const struct ats2851_bonds_v2 *bonds = entry();
    const struct ats2851_bonds_v2 *builtin = ats2851_module_bonds_api();
    if (bonds == builtin) return ATS2851_LOADER_START_ABI;
    status = bond_api_status(&config->bond_image, builtin, bonds);
    if (status) return status;
    *out = bonds;
    return ATS2851_LOADER_START_OK;
}

int32_t ats2851_loader_runtime_start(const struct ats2851_loader_startup *config,
                                     struct ats2851_loader_instance *out)
{
    if (!config || !out || !config->seed || !config->worker || !config->uart_io ||
        !config->uart_io->read || !config->uart_io->write || !config->uart_io->host_busy || !config->uart_io->hci ||
        !config->clock_read || !config->clock_hz || !config->alarm_io ||
        !config->alarm_io->read || !config->alarm_io->write || !config->alarm_hz ||
        !config->alarm_attempts || !config->worker_budget || config->uart_index > 1 ||
        (config->bond_flash && !config->bond_flash->read) || config->flush_bonds_on_shutdown > 1 ||
        (config->flush_bonds_on_shutdown && !config->bond_flash) ||
        (config->sample_rate != 44100 && config->sample_rate != 48000))
        return ATS2851_LOADER_START_INVALID;

    const struct ats2851_loader_adc *capture = config->adc;
    const int managed_capture = config->layout.dma_frames != 0;
    if (managed_capture != (capture != 0)) return ATS2851_LOADER_START_INVALID;
    if (capture && (config->layout.adc_mask != 3 || capture->channel >= 8 ||
                    !capture->io || !capture->io->read || !capture->io->write ||
                    !capture->map_ring || !capture->copy_half || !capture->arm_allowed))
        return ATS2851_LOADER_START_INVALID;

    struct ats2851_reference_timed_layout layout;
    int32_t status = ats2851_loader_runtime_plan(config, &layout);
    if (status) return status;

    const struct ats2851_module_v1 *module = ats2851_module_api();
    const struct ats2851_hci_rx_v1 *hci = ats2851_module_hci_rx_api();
    const struct ats2851_module_uart_v1 *uart = ats2851_module_uart_api();
    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    if (!module || module->version != 1 || !fits(&layout.runtime.module, module->state_bytes, module->state_align) ||
        !hci || hci->version != 1 || !fits(&layout.runtime.inbox, hci->state_bytes, hci->state_align) ||
        !uart || uart->version != 1 || !fits(&layout.runtime.uart, uart->state_bytes, uart->state_align) ||
        !clock || clock->version != 1 || !fits(&layout.timer1, clock->state_bytes, clock->state_align) ||
        !irq || irq->version != 1 || !fits(&layout.timer0, irq->state_bytes, irq->state_align))
        return ATS2851_LOADER_START_ABI;

    const struct ats2851_bonds_v2 *builtin = ats2851_module_bonds_api();
    const struct ats2851_bonds_v2 *bonds = config->bond_api ? config->bond_api : builtin;
    if (bonds != builtin || config->bond_flash) {
        status = bond_api_status(&config->bond_image, builtin, bonds);
        if (status) return status;
    }

    const struct ats2851_module_adc_v1 *adc = 0;
    uint32_t destination = 0;
    if (capture) {
        adc = ats2851_module_adc_api();
        if (!adc || adc->version != 1 || !fits(&layout.runtime.adc, adc->state_bytes, adc->state_align) ||
            layout.runtime.dma.bytes / 4 > adc->max_half_samples)
            return ATS2851_LOADER_START_ABI;
        if (capture->map_ring(capture->io->context, &layout.runtime.dma, &destination) ||
            !destination || (destination & 1) || destination > UINT32_MAX - (layout.runtime.dma.bytes - 1))
            return ATS2851_LOADER_START_DMA_ADDRESS;
    }

    void *module_state = (void *)(uintptr_t)layout.runtime.module.base;
    void *inbox_state = (void *)(uintptr_t)layout.runtime.inbox.base;
    void *uart_state = (void *)(uintptr_t)layout.runtime.uart.base;
    void *adc_state = (void *)(uintptr_t)layout.runtime.adc.base;
    void *clock_state = (void *)(uintptr_t)layout.timer1.base;
    void *alarm_state = (void *)(uintptr_t)layout.timer0.base;
    if (clock->init(clock_state, config->clock_context, config->clock_read, config->clock_hz, config->now_ms))
        return ATS2851_LOADER_START_CLOCK;
    if (irq->init(alarm_state) || hci->init(inbox_state) || uart->init(uart_state, config->uart_index) ||
        (adc && adc->init(adc_state)) || module->init(module_state, config->sample_rate, config->seed) ||
        (config->flush_bonds_on_shutdown && ats2851_module_enable_shutdown_bond_flush(module_state)))
        return ATS2851_LOADER_START_STATE;

    int32_t bonds_restored = 0;
    if (config->bond_flash) {
        bonds_restored = bonds->restore(module_state, config->bond_flash);
        if (bonds_restored < 0) return ATS2851_LOADER_START_BONDS;
    }

    out->layout = layout;
    out->binding = (struct ats2851_reference_runtime_binding) {
        .module = module_state, .inbox = inbox_state, .worker = config->worker,
        .uart = uart_state, .uart_io = config->uart_io,
        .adc = adc_state, .adc_io = capture ? capture->io : 0, .adc_copy = capture ? capture->copy_half : 0,
    };
    out->capture = (struct ats2851_reference_capture_plan) {0};
    if (capture) {
        out->capture = (struct ats2851_reference_capture_plan) {
            .channel = capture->channel, .destination = destination,
            .frames = config->layout.dma_frames, .adc_mask = config->layout.adc_mask,
            .arm_allowed = capture->arm_allowed,
        };
    }
    out->runtime = (struct ats2851_loader_runtime) {
        .binding = &out->binding, .capture = capture ? &out->capture : 0,
        .clock_state = clock_state, .clock_context = config->clock_context, .clock_read = config->clock_read,
        .alarm_state = alarm_state, .alarm_io = config->alarm_io, .alarm_hz = config->alarm_hz,
        .alarm_attempts = config->alarm_attempts, .adc_poll_ms = config->adc_poll_ms,
        .worker_budget = config->worker_budget, .service_poll_ms = config->service_poll_ms,
        .bond_api = bonds,
    };
    out->bonds_restored = (uint32_t)bonds_restored;
    return ATS2851_LOADER_START_OK;
}

static int sample_clock(const struct ats2851_loader_runtime *runtime,
                        const struct ats2851_reference_timer1_v1 *clock,
                        struct ats2851_loader_observation *observation)
{
    struct ats2851_timer_sample sample;
    observation->clock_status = clock->sample(runtime->clock_state, runtime->clock_context,
                                               runtime->clock_read, &sample);
    if (observation->clock_status) return ATS2851_LOADER_CLOCK_ERROR;
    observation->now_ms = sample.now_ms;
    return 0;
}

static int32_t inbox_action(const struct ats2851_reference_runtime_binding *binding, int32_t controller_status)
{
    /* A faulted inbox stays latched while Timer0 drives DMA shutdown. */
    if (controller_status < 0) return ATS2851_LOADER_WAIT;
    int32_t pending = ats2851_module_hci_rx_runnable(binding->inbox, binding->module);
    if (pending < 0) return ATS2851_LOADER_TICK_ERROR;
    return pending ? ATS2851_LOADER_AGAIN : ATS2851_LOADER_WAIT;
}

int32_t ats2851_loader_runtime_turn(const struct ats2851_loader_runtime *runtime,
                                    struct ats2851_loader_observation *observation)
{
    if (!runtime || !observation || !runtime->binding || !runtime->clock_state ||
        !runtime->clock_read || !runtime->alarm_state || !runtime->alarm_io ||
        !runtime->alarm_hz || !runtime->alarm_attempts || !runtime->worker_budget)
        return ATS2851_LOADER_INVALID;

    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    if (!clock || clock->version != 1 || !irq || irq->version != 1)
        return ATS2851_LOADER_INVALID;

    observation->alarm_status = irq->take_timer0(runtime->alarm_state, runtime->alarm_io);
    /* BUSY here means this alarm still needs cleanup after a failed setup. */
    if (observation->alarm_status == ATS2851_IRQ_BUSY)
        observation->alarm_status = irq->cancel_timer0(runtime->alarm_state, runtime->alarm_io);
    if (observation->alarm_status < 0) return ATS2851_LOADER_ALARM_ERROR;
    int status = sample_clock(runtime, clock, observation);
    if (status) return status;

    const struct ats2851_reference_runtime_binding *binding = runtime->binding;
    struct ats2851_reference_runtime_report *tick = &observation->tick;
    uint64_t now = observation->now_ms;
    uint32_t budget = runtime->worker_budget;
    status = runtime->capture
        ? ats2851_reference_runtime_tick_managed(binding, runtime->capture, now, budget, tick)
        : ats2851_reference_runtime_tick(binding, now, budget, tick);
    if (status) return ATS2851_LOADER_TICK_ERROR;
    if (tick->controller_status < 0 && (!binding->adc || tick->adc_status == ATS2851_ADC_STOPPED)) {
        observation->alarm_status = irq->cancel_timer0(runtime->alarm_state, runtime->alarm_io);
        return observation->alarm_status ? ATS2851_LOADER_ALARM_ERROR : ATS2851_LOADER_RECOVER_CONTROLLER;
    }
    if (tick->controller_status > 0) return ATS2851_LOADER_AGAIN;

    status = sample_clock(runtime, clock, observation);
    if (status) return status;
    uint32_t poll_ms = runtime->service_poll_ms;
    if (tick->adc_status == ATS2851_REFERENCE_ADC_ARM_WAIT && runtime->adc_poll_ms &&
        (!poll_ms || runtime->adc_poll_ms < poll_ms))
        poll_ms = runtime->adc_poll_ms;
    observation->alarm_status = ats2851_reference_runtime_arm_clocked_wakeup_bounded(
        binding, runtime->clock_state, runtime->alarm_state, runtime->alarm_io,
        runtime->alarm_hz, runtime->alarm_attempts, runtime->adc_poll_ms, poll_ms);
    if (observation->alarm_status < 0) return ATS2851_LOADER_ALARM_ERROR;
    if (observation->alarm_status == ATS2851_REFERENCE_WAKE_DUE) return ATS2851_LOADER_AGAIN;
    return inbox_action(binding, tick->controller_status);
}

int32_t ats2851_loader_runtime_wait(const struct ats2851_loader_runtime *runtime,
                                    const struct ats2851_loader_observation *observation,
                                    const struct ats2851_loader_idle_io *io)
{
    if (!runtime || !runtime->binding || !observation || !io ||
        !io->lock || !io->unlock || !io->pending || !io->wait)
        return ATS2851_LOADER_INVALID;

    uint32_t key = io->lock(io->context);
    int32_t action = inbox_action(runtime->binding, observation->tick.controller_status);
    if (action == ATS2851_LOADER_WAIT) {
        if (io->pending(io->context)) {
            action = ATS2851_LOADER_AGAIN;
        } else {
            io->wait(io->context);
        }
    }
    io->unlock(io->context, key);
    return action;
}

int32_t ats2851_loader_runtime_rebase_clock(const struct ats2851_loader_runtime *runtime,
                                            uint32_t clock_hz, uint64_t baseline_ms,
                                            struct ats2851_loader_observation *observation)
{
    if (!runtime || !observation || !runtime->clock_state || !runtime->clock_read ||
        !runtime->alarm_state || !runtime->alarm_io || !clock_hz || baseline_ms < observation->now_ms)
        return ATS2851_LOADER_INVALID;

    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    if (!clock || clock->version != 1 || !irq || irq->version != 1)
        return ATS2851_LOADER_INVALID;

    observation->alarm_status = irq->cancel_timer0(runtime->alarm_state, runtime->alarm_io);
    if (observation->alarm_status) return ATS2851_LOADER_ALARM_ERROR;
    observation->clock_status = clock->init(runtime->clock_state, runtime->clock_context,
                                            runtime->clock_read, clock_hz, baseline_ms);
    if (observation->clock_status) return ATS2851_LOADER_CLOCK_ERROR;

    observation->now_ms = baseline_ms;
    return ATS2851_LOADER_AGAIN;
}

static int32_t bond_save_window(const struct ats2851_loader_runtime *runtime,
                                struct ats2851_loader_observation *observation, uint32_t budget_ms)
{
    const struct ats2851_reference_runtime_binding *binding = runtime->binding;
    if (!observation || !budget_ms || !runtime->clock_state || !runtime->clock_read || !binding->inbox)
        return ATS2851_LOADER_BOND_SAVE_INVALID;

    int32_t pending = ats2851_module_bonds_pending(binding->module);
    if (pending < 0) return ATS2851_LOADER_BOND_SAVE_INVALID;
    if (!pending) return ATS2851_LOADER_BOND_SAVE_CLEAN;

    const struct ats2851_reference_runtime_report *tick = &observation->tick;
    if (observation->alarm_status < 0 || tick->controller_status || tick->uart_status || tick->uart.wire_errors ||
        (binding->adc && tick->adc_status != ATS2851_ADC_STOPPED)) return ATS2851_LOADER_BOND_SAVE_DEFERRED;

    const struct ats2851_module_v1 *module = ats2851_module_api();
    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    if (!module || module->version != 1 || !clock || clock->version != 1)
        return ATS2851_LOADER_BOND_SAVE_INVALID;

    struct ats2851_capture_info capture;
    int32_t active = module->capture(binding->module, &capture);
    if (active < 0) return ATS2851_LOADER_BOND_SAVE_INVALID;
    if (active) return ATS2851_LOADER_BOND_SAVE_DEFERRED;

    if (sample_clock(runtime, clock, observation)) return ATS2851_LOADER_BOND_SAVE_CLOCK_ERROR;
    uint64_t deadline;
    int32_t armed = ats2851_reference_runtime_next_deadline(binding->module, &deadline);
    if (armed < 0) return ATS2851_LOADER_BOND_SAVE_INVALID;
    if (armed && (deadline <= observation->now_ms || deadline - observation->now_ms <= budget_ms))
        return ATS2851_LOADER_BOND_SAVE_DEFERRED;

    pending = ats2851_module_hci_rx_pending(binding->inbox);
    if (pending < 0) return ATS2851_LOADER_BOND_SAVE_INVALID;
    if (pending) return ATS2851_LOADER_BOND_SAVE_DEFERRED;
    return 0;
}

int32_t ats2851_loader_runtime_save_bonds(const struct ats2851_loader_runtime *runtime,
                                         struct ats2851_loader_observation *observation,
                                         uint32_t budget_ms, const struct ats2851_bonds_v2 *bonds,
                                         const struct ats2851_bond_flash *flash,
                                         const struct ats2851_loader_bond_guard *guard,
                                         struct ats2851_loader_bond_save *save)
{
    if (!runtime || !runtime->binding || !save || bonds != runtime->bond_api)
        return ATS2851_LOADER_BOND_SAVE_INVALID;
    if (save->phase == ATS2851_LOADER_BOND_SAVE_BEGIN) {
        if (!bond_api_matches(ats2851_module_bonds_api(), bonds) || bonds->can_persist != 1)
            return ATS2851_LOADER_BOND_SAVE_INVALID;
        int32_t status = bond_save_window(runtime, observation, budget_ms);
        if (status) return status;
    }
    return ats2851_loader_bond_save_step(bonds, runtime->binding->module, flash, guard, save);
}

int32_t ats2851_loader_runtime_restart(const struct ats2851_reference_runtime_binding *binding,
                                       uint64_t now_ms, const struct ats2851_rtp_seed *seed,
                                       uint32_t uart_fresh_boundary)
{
    if (!binding || !binding->module || !binding->uart || !binding->inbox || !seed || uart_fresh_boundary > 1)
        return ATS2851_LOADER_INVALID;
    const struct ats2851_module_v1 *module = ats2851_module_api();
    const struct ats2851_hci_rx_v1 *hci = ats2851_module_hci_rx_api();
    const struct ats2851_module_uart_v1 *uart = ats2851_module_uart_api();
    if (!module || module->version != 1 || !hci || hci->version != 1 || !uart || uart->version != 1 ||
        !module->state_align || (uintptr_t)binding->module % module->state_align ||
        !hci->state_align || (uintptr_t)binding->inbox % hci->state_align ||
        !uart->state_align || (uintptr_t)binding->uart % uart->state_align ||
        (uintptr_t)seed % _Alignof(struct ats2851_rtp_seed))
        return ATS2851_LOADER_INVALID;
    int32_t status = uart->prepare_restart(binding->uart, uart_fresh_boundary);
    if (status) return status;
    status = hci->reset((void *)binding->inbox);
    if (status) return status;
    return module->restart(binding->module, now_ms, seed);
}

int32_t ats2851_loader_runtime_recover(const struct ats2851_loader_runtime *runtime,
                                       struct ats2851_loader_observation *observation,
                                       const struct ats2851_loader_recovery_io *io,
                                       const struct ats2851_rtp_seed *seed, uint32_t uart_fresh_boundary,
                                       struct ats2851_loader_recovery *recovery)
{
    if (!runtime || !runtime->binding || !runtime->clock_state || !runtime->clock_read ||
        !observation || !io || !io->quiesce || !io->reset || !io->resume ||
        !seed || uart_fresh_boundary > 1 || !recovery)
        return ATS2851_LOADER_INVALID;

    const struct ats2851_reference_runtime_binding *binding = runtime->binding;
    if (!binding->module || !binding->uart || !binding->inbox) return ATS2851_LOADER_INVALID;
    if (recovery->phase == ATS2851_LOADER_QUIESCE &&
        (observation->alarm_status || observation->tick.controller_status >= 0 ||
         (binding->adc && observation->tick.adc_status != ATS2851_ADC_STOPPED)))
        return ATS2851_LOADER_INVALID;

    for (;;) {
        int32_t status;
        switch (recovery->phase) {
        case ATS2851_LOADER_QUIESCE:
            status = io->quiesce(io->context);
            break;
        case ATS2851_LOADER_RESET:
            status = io->reset(io->context);
            break;
        case ATS2851_LOADER_RESTART_RUNTIME: {
            const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
            if (!clock || clock->version != 1) return ATS2851_LOADER_INVALID;
            if (sample_clock(runtime, clock, observation)) {
                recovery->status = observation->clock_status;
                return ATS2851_LOADER_CLOCK_ERROR;
            }
            status = ats2851_loader_runtime_restart(binding, observation->now_ms, seed, uart_fresh_boundary);
            break;
        }
        case ATS2851_LOADER_RESUME:
            status = io->resume(io->context);
            break;
        case ATS2851_LOADER_RECOVERY_COMPLETE:
            return ATS2851_LOADER_AGAIN;
        default:
            return ATS2851_LOADER_INVALID;
        }

        recovery->status = status;
        if (status > 0) return ATS2851_LOADER_RECOVERY_PENDING;
        if (status < 0) return ATS2851_LOADER_RECOVERY_ERROR;
        ++recovery->phase;
    }
}
