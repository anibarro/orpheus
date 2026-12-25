#include "ats2851_loader.h"
#include "ats2851_loader_bond_nor.h"
#include "ats2851_loader_runtime.h"
#include "ats2851_loader_spi_nor.h"
#include "ats2851_reference_hci.h"
#include "ats2851_timer_probe.h"
#include <stddef.h>

enum {
    DMA_HALF = 1u << 19,
    DMA_COMPLETE = 1u << 3,
    DMA_RELOAD = 1u << 18,
    NEIGHBOR_IRQ = 1u << 2,
    LATE_NEIGHBOR_IRQ = 1u << 1,
    UART1_BASE = 0xc01b0000u,
    STARTUP_TURNS = 8, /* The initial poll and seven HCI replies in the trace. */
    READY_BYTES = 5,
    TIMER0_IRQ = 1u << 4,
    TIMER0_NEIGHBOR_IRQ = 1u << 9,
    TIMER0_HZ = 24000000,
    SERVICE_POLL_MS = 4,
    RUNTIME_STACK_BYTES = 16 * 1024,
    STACK_MARGIN_BYTES = 1024,
    STACK_PATTERN = 0xa5,
    STACK_PROBE_RETURN = 0x5123,
    IDLE_KEY = 0x6284,
    BOND_BODY_BYTES = 509,
    BOND_MARKER_BYTES = 4,
    NOR_BYTES = 0x8000,
    NOR_BLOCK_BYTES = 4096,
    NOR_PAGE_BYTES = 256,
    NOR_ERASE_OPCODE = 0x20,
    NOR_BANK_A = 0x2000,
    NOR_BANK_B = 0x5000,
    NOR_MARKER_OFFSET = 2 * NOR_PAGE_BYTES,
    NOR_COMMIT_OPS = 4, /* Erase, two body pages and one marker page. */
    NOR_SCAN_READS = 2 * (3 + (BOND_BODY_BYTES + ATS2851_SPI_NOR_VERIFY_BYTES - 1) / ATS2851_SPI_NOR_VERIFY_BYTES),
    SPI_POLLS = 4,
    SPI_BUSY = 1,
    SPI_WEL = 2,
};

#include "runtime-trace.inc"

static _Alignas(32) uint8_t capture_arena[32 * 1024 + RUNTIME_STACK_BYTES];
static _Alignas(16) uint8_t timed_arena[32 * 1024];
uint32_t runtime_stack_used;
static struct ats2851_loader_instance capture_instance;
static void *module_state, *uart_state, *inbox;
static const struct ats2851_hci_rx_v1 *rx;
static const uint8_t *uart_next, *uart_end;
static const uint8_t query[] = {0xaa, 0, 2, 6, 2, 0xf6};
static const uint8_t ignored_hci_event[] = {0xff, 0};
static const uint8_t ready_and_identity[] = {
    0xaa, 0, 1, 0x23, 0xdc,
    0xaa, 0, 2, 0, 6, 0xf8,
    0xaa, 0, 9, 6, 'A', 'T', 'S', '2', '8', '5', '1', 0, 0x39,
};
static uint8_t uart_tx[64];
static uint32_t uart_capture_tx, uart_tx_count, uart_slots, player_busy, reply_to_ready, uart_wire_error;
static uint32_t media_packets, callback_error, return_credits;
static uint32_t hold_media, refused_media, media_close_replies, media_suspend_replies;
static uint32_t media_start_replies;
static uint32_t hold_release_reply, refused_release_replies, release_replies, media_disconnect_requests;
static uint8_t local_stream_header, local_stream_signal, local_stream_seid;
static uint32_t echo_replies, burst_echo_replies, hold_echo_burst;
static uint32_t hold_echo_reply, refused_echo_replies;
static uint32_t refused_signaling_disconnect_replies;
static uint32_t discover_replies, early_config_rejects;
static uint32_t hold_reset;
static uint8_t worker_credits;
static uint16_t last_command;
static uint64_t now;
static struct ats2851_reference_runtime_report report;

static struct {
    uint32_t pending, enabled, control, start, remaining, bytes, destination;
    uint32_t digital, fifo, copies, arm_calls, allow_arm, defer_stop;
    int16_t *cpu_ring;
    uint32_t bus_address;
} dma;

struct timer0 {
    uint32_t control, reload, mask;
    uint32_t hold_mask, hold_reload, publish_on_reload;
};

static uint32_t timer0_read(void *context, uint32_t address)
{
    struct timer0 *timer = context;
    switch (address) {
    case 0xc0001008: return 1u << 14;
    case 0xc0120100: return timer->control;
    case 0xc0120104: return timer->reload;
    case 0xc00b0010: return timer->mask;
    default: callback_error = 1; return 0;
    }
}

static void timer0_write(void *context, uint32_t address, uint32_t value)
{
    struct timer0 *timer = context;
    switch (address) {
    case 0xc0120100: timer->control = (value & ~1u) | (timer->control & 1u & ~value); break;
    case 0xc0120104:
        if (timer->hold_reload) break;
        timer->reload = value;
        if (timer->publish_on_reload) {
            timer->publish_on_reload = 0;
            ats2851_reference_hci_host_received(ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT);
        }
        break;
    case 0xc00b0010: if (!timer->hold_mask) timer->mask = value; break;
    default: callback_error = 1; break;
    }
}

struct idle_board {
    uint32_t locked, pending, wait_calls, publish_bytes;
    const uint8_t *publish_before_lock;
};

static uint32_t idle_lock(void *context)
{
    struct idle_board *board = context;
    if (board->locked) callback_error = 1;
    if (board->publish_before_lock) {
        ats2851_reference_hci_host_received(board->publish_before_lock, board->publish_bytes, ATS2851_HCI_EVENT);
        board->publish_before_lock = 0;
    }
    board->locked = 1;
    return IDLE_KEY;
}

static void idle_unlock(void *context, uint32_t key)
{
    struct idle_board *board = context;
    if (!board->locked || key != IDLE_KEY) callback_error = 1;
    board->locked = 0;
}

static uint32_t idle_pending(void *context)
{
    const struct idle_board *board = context;
    if (!board->locked) callback_error = 1;
    return board->pending;
}

static void idle_wait(void *context)
{
    struct idle_board *board = context;
    if (!board->locked || board->pending) callback_error = 1;
    ++board->wait_calls;
}

struct timer1 {
    uint32_t gated, control, reload, counter, reads;
};

static uint32_t timer1_read(void *context, uint32_t address)
{
    struct timer1 *timer = context;
    ++timer->reads;
    if (address == 0xc0001008) return timer->gated ? 0 : 1u << 14;
    if (!timer->gated) {
        switch (address) {
        case 0xc0120120: return timer->control;
        case 0xc0120124: return timer->reload;
        case 0xc0120128: return timer->counter;
        }
    }
    callback_error = 1;
    return 0;
}

static uint32_t uart_read(void *context, uint32_t address)
{
    (void)context;
    if (address == UART1_BASE + 12)
        return (uart_next == uart_end ? 1u << 5 : 0) | (uart_capture_tx && !uart_slots ? 1u << 6 : 0) |
               uart_wire_error;
    if (address == UART1_BASE + 4 && uart_next != uart_end) return *uart_next++;
    callback_error = 1;
    return 0;
}

static void uart_write(void *context, uint32_t address, uint32_t value)
{
    (void)context;
    if (address == UART1_BASE + 12 && value && value == uart_wire_error) {
        uart_wire_error = 0;
        return;
    }
    if (address != UART1_BASE + 8 || value > 255) {
        callback_error = 1;
    } else if (uart_capture_tx) {
        if (!uart_slots || uart_tx_count == sizeof uart_tx) {
            callback_error = 1;
            return;
        }
        --uart_slots;
        uart_tx[uart_tx_count++] = (uint8_t)value;
        if (reply_to_ready && uart_tx_count == READY_BYTES) {
            /* The player responds as soon as the complete Ready reaches it. */
            uart_next = query;
            uart_end = query + sizeof query;
        }
    }
}

static uint32_t uart_busy(void *context)
{
    (void)context;
    return player_busy;
}

static int32_t send_hci(void *context, uint32_t kind, const uint8_t *packet, uint32_t count)
{
    (void)context;
    if (kind == ATS2851_HCI_COMMAND && count >= 3) {
        last_command = (uint16_t)(packet[0] | (packet[1] << 8));
        if (hold_reset && last_command == 0x0c03) return 0;
    }
    /* An RTP header and SBC sync word after the HCI and L2CAP headers. */
    if (kind == ATS2851_HCI_ACL && count >= 22 && packet[8] == 0x80 && packet[9] == 0x60 &&
        packet[16] == 1 && packet[17] == 2 && packet[18] == 3 && packet[19] == 4 && packet[21] == 0x9c) {
        if (hold_media) {
            ++refused_media;
            return 0;
        }
        ++media_packets;
    }
    if (kind == ATS2851_HCI_ACL && count == 16 &&
        packet[6] == 1 && packet[7] == 0 && packet[8] == 7 && packet[9] == 0x55)
        ++media_close_replies;
    if (kind == ATS2851_HCI_ACL && count == 16 &&
        packet[6] == 1 && packet[7] == 0 && packet[8] == 7 && packet[9] == 0x54) {
        ++refused_signaling_disconnect_replies;
        return 0;
    }
    if (kind == ATS2851_HCI_ACL && count == 10 &&
        packet[6] == 0x40 && packet[7] == 0 && packet[8] == 0x62 && packet[9] == 9)
        ++media_suspend_replies;
    if (kind == ATS2851_HCI_ACL && count == 10 &&
        packet[6] == 0x40 && packet[7] == 0 && packet[8] == 0x62 && packet[9] == 7)
        ++media_start_replies;
    if (kind == ATS2851_HCI_ACL && count == 10 && packet[6] == 0x40 && packet[7] == 0 &&
        packet[8] == 0x62 && (packet[9] == 8 || packet[9] == 0x0a)) {
        if (hold_release_reply) {
            ++refused_release_replies;
            return 0;
        }
        ++release_replies;
    }
    if (kind == ATS2851_HCI_ACL && count == 16 && packet[6] == 1 && packet[7] == 0 &&
        packet[8] == 6 && packet[12] == 0x42 && packet[14] == 0x43)
        ++media_disconnect_requests;
    if (kind == ATS2851_HCI_ACL && count == 11 && packet[6] == 0x40 && packet[7] == 0 &&
        !(packet[8] & 0x0f) && (packet[9] == 7 || packet[9] == 9)) {
        local_stream_header = packet[8];
        local_stream_signal = packet[9];
        local_stream_seid = packet[10];
    }
    if (kind == ATS2851_HCI_ACL && count == 13 &&
        packet[6] == 1 && packet[7] == 0 && packet[8] == 9 && packet[9] == 0x61 && packet[12] == 0xa5) {
        if (hold_echo_reply) {
            ++refused_echo_replies;
            return 0;
        }
        ++echo_replies;
    }
    if (kind == ATS2851_HCI_ACL && count == 13 && packet[6] == 1 && packet[7] == 0 &&
        packet[8] == 9 && packet[9] >= 0x70 && packet[9] < 0x80) {
        if (hold_echo_burst) return 0;
        if (packet[9] != 0x70 + burst_echo_replies || packet[12] != packet[9]) callback_error = 1;
        ++burst_echo_replies;
    }
    if (kind == ATS2851_HCI_ACL && count == 12 && packet[6] == 0x40 && packet[7] == 0 &&
        packet[8] >= 0x82 && packet[8] <= 0xb2 && packet[9] == 1) {
        if (packet[8] != 0x82 + 16 * discover_replies) callback_error = 1;
        ++discover_replies;
    }
    if (kind == ATS2851_HCI_ACL && count == 18 && packet[6] == 1 && packet[7] == 0 &&
        packet[8] == 1 && packet[9] == 0x57) {
        const uint8_t expected[] = {1, 0, 14, 0, 10, 0, 1, 0, 1, 0x57, 6, 0, 2, 0, 0x40, 0, 0, 0};
        for (unsigned i = 0; i < sizeof expected; ++i)
            if (packet[i] != expected[i]) callback_error = 1;
        ++early_config_rejects;
    }
    if (return_credits && kind == ATS2851_HCI_ACL) {
        const uint8_t completed[] = {0x13, 5, 1, 1, 0, 1, 0};
        if (rx->enqueue(inbox, completed, sizeof completed, ATS2851_HCI_EVENT)) {
            callback_error = 1;
            return -1;
        }
    }
    return 1;
}

static uint32_t dma_read(void *context, uint32_t address)
{
    (void)context;
    switch (address) {
    case 0xc0001008: return 1u << 24; /* ADC gate */
    case 0xc0001080: return 0xe003;   /* ADC path clocks */
    case 0xc0051000: return dma.digital;
    case 0xc005100c: return dma.fifo;
    case 0xc0010000: return dma.pending;
    case 0xc0010004: return dma.enabled;
    case 0xc0010400: return dma.control;
    case 0xc0010404: return dma.start;
    case 0xc001041c: return dma.remaining;
    default: callback_error = 1; return 0;
    }
}

static void dma_write(void *context, uint32_t address, uint32_t value)
{
    (void)context;
    switch (address) {
    case 0xc0051000:
        if ((value & 3) && (!dma.start || (dma.fifo & 0x81) != 0x81)) callback_error = 1;
        dma.digital = value;
        break;
    case 0xc005100c: dma.fifo = value; break;
    case 0xc0010000: dma.pending &= ~value; break; /* Write one to clear. */
    case 0xc0010004: dma.enabled = value; break;
    case 0xc0010400: dma.control = value; break;
    case 0xc0010404:
        if (value == 1) dma.remaining = dma.bytes;
        if (!dma.defer_stop || value) dma.start = value;
        break;
    case 0xc0010408: if (value) callback_error = 1; break;
    case 0xc0010410: dma.destination = value; break;
    case 0xc0010418: dma.bytes = value; break;
    default: callback_error = 1; break;
    }
}

static int32_t copy_half(void *context, uint32_t half, int16_t *data, uint32_t count)
{
    (void)context;
    if (half != (dma.copies & 1) || count != 256 || !dma.cpu_ring) return -1;
    const int16_t *completed = dma.cpu_ring + half * count;
    for (uint32_t i = 0; i < count; ++i) data[i] = completed[i];
    ++dma.copies;
    return 0;
}

static int32_t map_ring(void *context, const struct ats2851_reference_ram_region *ring, uint32_t *bus_base)
{
    (void)context;
    if (ring->bytes != 1024 || (ring->base & 31)) return -1;
    dma.cpu_ring = (int16_t *)(uintptr_t)ring->base;
    *bus_base = dma.bus_address;
    return 0;
}

static int32_t worker(void)
{
    if (worker_credits) {
        const uint8_t completed[] = {0x13, 5, 1, 1, 0, worker_credits, 0};
        worker_credits = 0;
        ats2851_reference_hci_host_received(completed, sizeof completed, ATS2851_HCI_EVENT);
    }
    return 0;
}

static uint32_t arm_allowed(void *context)
{
    (void)context;
    ++dma.arm_calls;
    return dma.allow_arm;
}

static const struct ats2851_module_uart_io uart_io = {0, uart_read, uart_write, uart_busy, send_hci};
static const struct ats2851_module_adc_io adc_io = {0, dma_read, dma_write, 0};
static const struct ats2851_loader_adc loader_adc = {&adc_io, 3, map_ring, copy_half, arm_allowed};
static const struct ats2851_rtp_seed seed = {7, 100, 0x01020304};
static struct ats2851_reference_runtime_binding binding;

struct bond_nor {
    uint8_t cells[NOR_BYTES];
    uint32_t reads, mutations, fail_read, short_array_at, cut_marker, fail_program_offset;
    uint32_t latch, busy_reads, busy_duration, waits, deny_wren, reject_write, enables;
    uint32_t fail_wren_status, short_status, deny_wrdi, fail_marker_transfer;
    uint32_t xip_closed;
#ifdef XIP
    uint32_t xip_writes;
#endif
};

static struct bond_nor bond_storage;

#ifdef XIP
extern int32_t nor_xip_protect(uint32_t protection);
extern const struct ats2851_bonds_v2 *journal_bonds_api(void);
extern const uint8_t journal_size[], journal_window[];
extern uint8_t journal_base[], journal_staging[];
static const struct ats2851_bonds_v2 *loaded_journal;

static void set_nor_xip_access(struct bond_nor *nor, uint32_t closed)
{
    if (nor_xip_protect(closed ? 0 : 5)) callback_error = 1;
    else nor->xip_closed = closed;
}
#endif

static const struct ats2851_bonds_v2 *runtime_bonds(void)
{
#ifdef XIP
    return loaded_journal;
#else
    return ats2851_module_bonds_api();
#endif
}

static int32_t bond_nor_read(void *context, uint32_t offset, uint8_t *data, uint32_t bytes)
{
    struct bond_nor *nor = context;
    if (offset > NOR_BYTES || bytes > NOR_BYTES - offset) return -1;
    ++nor->reads;
    if (nor->fail_read) return -1;
    for (uint32_t i = 0; i < bytes; ++i) {
        if (!nor->short_array_at || offset + i != nor->short_array_at) data[i] = nor->cells[offset + i];
    }
    return 0;
}

static int32_t bond_nor_erase(void *context, uint32_t offset, uint32_t bytes, uint32_t opcode)
{
    struct bond_nor *nor = context;
    if ((offset != NOR_BANK_A && offset != NOR_BANK_B) || bytes != NOR_BLOCK_BYTES || opcode != NOR_ERASE_OPCODE)
        return -1;
    for (uint32_t i = 0; i < bytes; ++i) nor->cells[offset + i] = 0xff;
    ++nor->mutations;
    return 0;
}

static int32_t bond_nor_program(void *context, uint32_t offset, const uint8_t *data, uint32_t bytes)
{
    struct bond_nor *nor = context;
    uint32_t base = offset & ~(uint32_t)(NOR_BLOCK_BYTES - 1);
    if ((base != NOR_BANK_A && base != NOR_BANK_B) || offset == nor->fail_program_offset) return -1;
    uint32_t within = offset - base;
    if (within != 0 && within != NOR_PAGE_BYTES && within != NOR_MARKER_OFFSET) return -1;
    if (bytes != (within == 0 ? NOR_PAGE_BYTES :
                  within == NOR_PAGE_BYTES ? BOND_BODY_BYTES - NOR_PAGE_BYTES : BOND_MARKER_BYTES)) return -1;
    int interrupted = within == NOR_MARKER_OFFSET && nor->cut_marker;
    uint32_t written = interrupted ? bytes / 2 : bytes;
    for (uint32_t i = 0; i < written; ++i) {
        if ((nor->cells[offset + i] & data[i]) != data[i]) return -1;
        nor->cells[offset + i] = data[i];
    }
    ++nor->mutations;
    return interrupted || (within == NOR_MARKER_OFFSET && nor->fail_marker_transfer) ? -1 : 0;
}

static uint32_t flash_address(const uint8_t *command)
{
    return ((uint32_t)command[1] << 16) | ((uint32_t)command[2] << 8) | command[3];
}

static int32_t bond_spi_read(void *context, const uint8_t *command, uint32_t command_bytes,
                              uint8_t *data, uint32_t bytes)
{
    struct bond_nor *nor = context;
    if (command_bytes == 1 && command[0] == 0x05 && bytes == 1) {
        if (nor->short_status) {
            if (nor->short_status-- == SPI_POLLS) {
                *data = SPI_BUSY | SPI_WEL;
            } else if (*data != SPI_BUSY) {
                return -1;
            }
            return 0;
        }
        if (nor->fail_wren_status && nor->latch && !nor->busy_reads) {
            nor->fail_wren_status = 0;
            return -1;
        }
#ifdef XIP
        if (!nor->busy_reads && nor->xip_closed) set_nor_xip_access(nor, 0);
#endif
        *data = (uint8_t)(nor->latch | (nor->busy_reads ? SPI_BUSY : 0));
        if (nor->busy_reads && !--nor->busy_reads) nor->latch = 0;
        return 0;
    }
    if (command_bytes != 4 || command[0] != 0x03 || nor->busy_reads) return -1;
#ifdef XIP
    set_nor_xip_access(nor, 1);
#endif
    int32_t result = bond_nor_read(context, flash_address(command), data, bytes);
#ifdef XIP
    set_nor_xip_access(nor, 0);
#endif
    return result;
}

static int32_t bond_spi_write(void *context, const uint8_t *command, uint32_t command_bytes,
                               const uint8_t *data, uint32_t bytes)
{
    struct bond_nor *nor = context;
    if (nor->busy_reads) return -1;
    if (command_bytes == 1 && !bytes) {
        switch (command[0]) {
        case 0x06:
            ++nor->enables;
            if (!nor->deny_wren) nor->latch = SPI_WEL;
            return 0;
        case 0x04:
            if (!nor->deny_wrdi) nor->latch = 0;
            return 0;
        default: return -1;
        }
    }
    if (command_bytes != 4 || !nor->latch) return -1;
    if (nor->reject_write) return 0;

    uint32_t offset = flash_address(command);
    const uint32_t prior = nor->mutations;
    int32_t status;
    if (command[0] == NOR_ERASE_OPCODE && !bytes)
        status = bond_nor_erase(context, offset, NOR_BLOCK_BYTES, command[0]);
    else if (command[0] == 0x02 && data)
        status = bond_nor_program(context, offset, data, bytes);
    else
        return -1;
    if (nor->mutations != prior) {
        nor->busy_reads = nor->busy_duration;
#ifdef XIP
        set_nor_xip_access(nor, 1);
        ++nor->xip_writes;
#endif
    }
    return status;
}

static void bond_spi_wait(void *context)
{
    struct bond_nor *nor = context;
    ++nor->waits;
}

static struct ats2851_loader_spi_nor spi_nor, spi_read_only;
static struct ats2851_loader_bond_nor bond_flash, bond_read_only;

/* 2026-11-30. A short status transfer can report success without writing
 * its output. Discard the previous value before each read and wait for a
 * received idle status before starting an array command. */
static int regress_spi_nor_requires_a_received_status(void)
{
    const struct ats2851_loader_nor_io *io = &spi_read_only.io;
    const uint32_t reads = bond_storage.reads;
    uint32_t waits = bond_storage.waits;
    uint8_t data = 0x5a;
    bond_storage.short_status = SPI_POLLS;
    if (ats2851_loader_spi_nor_wait_ready(&spi_nor) != ATS2851_SPI_NOR_BUSY || bond_storage.short_status ||
        bond_storage.waits != waits + SPI_POLLS - 1 || bond_storage.enables || bond_storage.mutations)
        return 170;
    waits = bond_storage.waits;
    bond_storage.short_status = SPI_POLLS;
    if (io->read(io->context, NOR_BANK_A, &data, 1) != ATS2851_SPI_NOR_BUSY || data != 0x5a ||
        bond_storage.reads != reads || bond_storage.short_status || bond_storage.waits != waits + SPI_POLLS - 1)
        return 170;
    if (io->read(io->context, NOR_BANK_A, &data, 1) || data != 0xff || bond_storage.reads != reads + 2)
        return 194;
    bond_storage.reads = reads;
    return 0;
}

static int test_spi_nor_completion(void)
{
    const struct ats2851_loader_nor_io *io = &spi_nor.io;
    const uint8_t page[NOR_PAGE_BYTES] = {0};
    if (io->program_page(io->context, NOR_BANK_A + 1, page, sizeof page) != ATS2851_SPI_NOR_INVALID ||
        io->erase(io->context, NOR_BANK_A, NOR_BLOCK_BYTES, 0xc7) != ATS2851_SPI_NOR_INVALID ||
        bond_storage.enables) return 215;

    /* 2026-11-30. A transient failure immediately after WREN left the
     * latch armed even when a fresh status read could safely clear it. */
    bond_storage.fail_wren_status = 1;
    if (io->program_page(io->context, NOR_BANK_A, page, sizeof page) != ATS2851_SPI_NOR_TRANSFER ||
        bond_storage.enables != 1 || bond_storage.mutations || bond_storage.latch) return 170;

    bond_storage.deny_wren = 1;
    if (io->program_page(io->context, NOR_BANK_A, page, sizeof page) != ATS2851_SPI_NOR_WRITE_LATCH ||
        bond_storage.enables != 2 || bond_storage.mutations) return 216;
    bond_storage.deny_wren = 0;
    bond_storage.reject_write = 1;
    if (io->program_page(io->context, NOR_BANK_A, page, sizeof page) != ATS2851_SPI_NOR_REJECTED ||
        bond_storage.latch || bond_storage.mutations) return 217;
    bond_storage.reject_write = 0;

    const uint32_t waits = bond_storage.waits;
    bond_storage.busy_duration = SPI_POLLS + 1;
    if (io->program_page(io->context, NOR_BANK_A, page, sizeof page) != ATS2851_SPI_NOR_BUSY ||
        bond_storage.waits != waits + SPI_POLLS - 1 || bond_storage.busy_reads != 1 ||
        bond_storage.mutations != 1) return 218;
#ifdef XIP
    if (!bond_storage.xip_closed) return 223;
#endif
    uint8_t byte = 0xff;
    if (io->read(io->context, NOR_BANK_A, &byte, 1) || byte || bond_storage.busy_reads || bond_storage.latch)
        return 219;

    bond_storage.busy_duration = 2;
    if (io->erase(io->context, NOR_BANK_A, NOR_BLOCK_BYTES, NOR_ERASE_OPCODE)) return 220;
    bond_storage.mutations = bond_storage.reads = 0;
    return 0;
}

/* 2026-11-30. A successful short read of the only committed record made
 * the journal select that same bank for erase. Preserve it on read error. */
static int regress_short_array_read_preserves_the_bond(const struct ats2851_bonds_v2 *bonds)
{
    const uint32_t mutations = bond_storage.mutations;
    const uint32_t enables = bond_storage.enables;
    if (bond_storage.cells[NOR_BANK_A] != 'Y' || bond_storage.cells[NOR_BANK_B] != 0xff) return 170;
    const uint32_t missing[] = {NOR_BANK_A, NOR_BANK_A + BOND_BODY_BYTES - 1};
    for (unsigned i = 0; i < sizeof missing / sizeof missing[0]; ++i) {
        bond_storage.short_array_at = missing[i];
        int32_t status = bonds->save(module_state, &bond_flash.flash);
        bond_storage.short_array_at = 0;
        if (status != ATS2851_BOND_FLASH || bond_storage.mutations != mutations || bond_storage.enables != enables ||
            bond_storage.cells[NOR_BANK_A] != 'Y') return 170;
    }
    if (bonds->save(module_state, &bond_flash.flash) || bond_storage.mutations != mutations ||
        bond_storage.enables != enables) return 194;
    return 0;
}

static int prepare_bond_nor(void)
{
    const struct ats2851_bonds_v2 *bonds = runtime_bonds();
    const struct ats2851_nor_info geometry = {
        .capacity_bytes = NOR_BYTES, .page_bytes = NOR_PAGE_BYTES,
        .sector_map_present = 1, .erase = {{NOR_BLOCK_BYTES, NOR_ERASE_OPCODE}},
    };
    struct ats2851_loader_spi_nor_config spi_config = {
        .geometry = &geometry, .bus = {&bond_storage, bond_spi_read},
        .write = bond_spi_write, .poll_wait = bond_spi_wait, .poll_attempts = SPI_POLLS,
    };
    if (ats2851_loader_spi_nor_init(&spi_config, &spi_nor)) return 221;
    spi_config.write = 0;
    if (ats2851_loader_spi_nor_init(&spi_config, &spi_read_only) || spi_read_only.io.erase ||
        spi_read_only.io.program_page) return 222;
    const struct ats2851_loader_nor_range reserved[] = {
        {0, NOR_BANK_A},
        {NOR_BANK_A + NOR_BLOCK_BYTES, NOR_BANK_B - NOR_BANK_A - NOR_BLOCK_BYTES},
        {NOR_BANK_B + NOR_BLOCK_BYTES, NOR_BYTES - NOR_BANK_B - NOR_BLOCK_BYTES},
    };
    const struct ats2851_loader_bond_nor_config config = {
        .geometry = &geometry, .io = &spi_nor.io,
        .allowed = {NOR_BANK_A, NOR_BANK_B + NOR_BLOCK_BYTES - NOR_BANK_A},
        .reserved = reserved, .reservation_count = sizeof reserved / sizeof reserved[0],
        .bank = {NOR_BANK_A, NOR_BANK_B},
    };

    struct ats2851_loader_bond_nor rejected = {.page_bytes = UINT32_MAX};
    struct ats2851_loader_bond_nor_config invalid = config;
    invalid.bank[1] = NOR_BANK_A;
    if (ats2851_loader_bond_nor_init(&invalid, bonds, &rejected) != -1) return 206;
    invalid.bank[1] = NOR_BANK_A + NOR_BLOCK_BYTES;
    if (ats2851_loader_bond_nor_init(&invalid, bonds, &rejected) != -1) return 207;
    invalid = config;
    --invalid.allowed.bytes;
    if (ats2851_loader_bond_nor_init(&invalid, bonds, &rejected) != -1) return 208;
    invalid = config;
    invalid.allowed.bytes = UINT32_MAX;
    if (ats2851_loader_bond_nor_init(&invalid, bonds, &rejected) != -1) return 209;
    invalid = config;
    invalid.erase_index = 1;
    if (ats2851_loader_bond_nor_init(&invalid, bonds, &rejected) != -1 || rejected.page_bytes != UINT32_MAX ||
        rejected.flash.context || bond_storage.reads || bond_storage.mutations) return 210;

    struct ats2851_loader_bond_nor_config read_only = config;
    read_only.io = &spi_read_only.io;
    if (ats2851_loader_bond_nor_init(&config, bonds, &bond_flash) ||
        ats2851_loader_bond_nor_init(&read_only, bonds, &bond_read_only) ||
        bond_read_only.flash.program || bond_read_only.flash.erase || bond_flash.marker_offset != NOR_MARKER_OFFSET)
        return 211;
    if (bond_flash.flash.erase(bond_flash.flash.context, 2) != -1 || bond_storage.mutations) return 212;

    for (unsigned i = 0; i < sizeof bond_storage.cells; ++i) bond_storage.cells[i] = 0xff;
    int status = regress_spi_nor_requires_a_received_status();
    if (status) return status;
    status = test_spi_nor_completion();
    if (status) return status;
    const uint8_t sample[BOND_BODY_BYTES] = {0};
    bond_storage.fail_program_offset = NOR_BANK_A + NOR_PAGE_BYTES;
    if (bond_flash.flash.program(bond_flash.flash.context, ATS2851_BOND_BANK_A, ATS2851_BOND_BODY,
                                 sample, sizeof sample) != ATS2851_SPI_NOR_TRANSFER ||
        bond_storage.mutations != 1 || bond_storage.busy_reads || bond_storage.latch ||
        bond_storage.cells[NOR_BANK_A + NOR_PAGE_BYTES - 1] ||
        bond_storage.cells[NOR_BANK_A + NOR_PAGE_BYTES] != 0xff ||
        bond_storage.cells[NOR_BANK_A + NOR_MARKER_OFFSET] != 0xff) return 213;
    bond_storage.fail_program_offset = 0;
    if (bond_flash.flash.erase(bond_flash.flash.context, ATS2851_BOND_BANK_A)) return 214;
    bond_storage.mutations = 0;
    return 0;
}

static struct ats2851_loader_startup startup_config(uint8_t *arena, uint32_t bytes,
                                                      const struct ats2851_irq_io *timer_io, struct timer1 *clock)
{
    return (struct ats2851_loader_startup) {
        .layout = {
            .arena = {(uint32_t)(uintptr_t)arena, bytes},
#ifdef XIP
            .image = {0x01800000, 0x200},
#else
            .image = {0x01000000, 0x20000},
#endif
            .stack_bytes = 4096,
        },
        .seed = &seed, .now_ms = now, .sample_rate = SAMPLE_RATE, .uart_index = 1,
        .worker = worker, .uart_io = &uart_io,
        .clock_context = clock, .clock_read = timer1_read, .clock_hz = TIMER0_HZ,
        .alarm_io = timer_io, .alarm_hz = TIMER0_HZ, .alarm_attempts = 3, .adc_poll_ms = 2, .worker_budget = 2,
#ifdef XIP
        .bond_image = {(uintptr_t)journal_base, (uintptr_t)journal_size},
#endif
    };
}

#ifdef XIP
static unsigned journal_sync_calls;
static int fail_journal_sync;
extern const uint8_t image_base[], image_size[];

/* 2026-11-30. The XIP runtime's RAM planner could allocate state or
 * accept a companion destination over mapped code and initializers. */
static int regress_xip_layout_reserves_linked_flash(const struct ats2851_loader_startup *config)
{
    const uint32_t cached = (uintptr_t)image_base + 0x80000000u;
    const uint32_t uncached_end = (uintptr_t)image_base + (uintptr_t)image_size + 0xa0000000u;
    struct ats2851_loader_startup request = *config;
    struct ats2851_reference_timed_layout plan = {0};
    request.layout.arena.base = cached;
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_RESERVED || plan.runtime.stack_top)
        return 13;
    request = *config;
    request.layout.image = (struct ats2851_reference_ram_region) {cached, 4};
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_RESERVED || plan.runtime.stack_top)
        return 14;
    request = *config;
    request.bond_image = (struct ats2851_reference_ram_region) {uncached_end - 1, 1};
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_RESERVED || plan.runtime.stack_top)
        return 15;
    ++request.bond_image.base;
    if (ats2851_loader_runtime_plan(&request, &plan) || !plan.runtime.stack_top) return 16;
    return 0;
}

static int32_t journal_sync(const void *base, uint32_t bytes)
{
    ++journal_sync_calls;
    if (base != journal_base || bytes != (uintptr_t)journal_size) return -1;
    const uint8_t *copy = base;
    for (uint32_t i = 0; i < bytes; ++i) {
        if (copy[i] != journal_staging[i]) return -1;
    }
    return fail_journal_sync ? 1 : ats2851_loader_sync_code(base, bytes);
}

/* Exercise the real image copy from a separate staging address. */
static int regress_load_journal_companion(const struct ats2851_irq_io *timer_io, struct timer1 *clock)
{
    struct ats2851_loader_startup config = startup_config(capture_arena, sizeof capture_arena, timer_io, clock);
    int status = regress_xip_layout_reserves_linked_flash(&config);
    if (status) return status;
    const uint32_t bytes = config.bond_image.bytes;
    const uint32_t entry = (uintptr_t)journal_bonds_api - (uintptr_t)journal_base;
    journal_base[0] = journal_base[bytes] = 0xa5;
    if (ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes - 1, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_INVALID ||
        ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, entry + 1,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_INVALID ||
        ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, bytes,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_INVALID)
        return 3;
    const void *alias = (const void *)((uintptr_t)journal_base + 0xa0000000u);
    const void *wrapping_source = (const void *)(uintptr_t)0xfffffff0u;
    struct ats2851_loader_startup overlap = config;
    overlap.layout.image = config.bond_image;
    if (ats2851_loader_runtime_load_bond_image(&config, alias, bytes, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_INVALID ||
        ats2851_loader_runtime_load_bond_image(&config, wrapping_source, bytes, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_INVALID ||
        ats2851_loader_runtime_load_bond_image(&overlap, journal_staging, bytes, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_RESERVED ||
        journal_base[0] != 0xa5 || journal_sync_calls || loaded_journal) return 4;
    overlap = config;
    overlap.bond_image.base = (uintptr_t)image_base + 0xa0000000u;
    if (ats2851_loader_runtime_load_bond_image(&overlap, journal_staging, bytes, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_RESERVED ||
        journal_sync_calls || loaded_journal) return 5;

    fail_journal_sync = 1;
    if (ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, entry,
                                               journal_sync, &loaded_journal) != ATS2851_LOADER_START_CODE_SYNC ||
        journal_sync_calls != 1 || loaded_journal) return 7;
    fail_journal_sync = 0;
    if (ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, entry,
                                               journal_sync, &loaded_journal) ||
        journal_sync_calls != 2 || !loaded_journal || journal_base[bytes] != 0xa5) return 8;

    const struct ats2851_bonds_v2 *rejected = 0;
    uintptr_t stamp = (uintptr_t)&loaded_journal->build_id[0] - (uintptr_t)journal_base;
    journal_staging[stamp] ^= 1;
    if (ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, entry,
                                               journal_sync, &rejected) != ATS2851_LOADER_START_ABI || rejected)
        return 9;
    journal_staging[stamp] ^= 1;
    if (ats2851_loader_runtime_load_bond_image(&config, journal_staging, bytes, entry,
                                               journal_sync, &loaded_journal) ||
        journal_sync_calls != 4 || !loaded_journal || journal_base[bytes] != 0xa5) return 12;
    return 0;
}
#endif

/* A companion could overlap the linked image or working RAM through a
 * different alias. Validate addresses without reading the proposed slot. */
static int regress_companion_storage_disjoint(const struct ats2851_loader_startup *config)
{
    struct ats2851_loader_startup request = *config;
    struct ats2851_reference_timed_layout plan;
    request.bond_image = (struct ats2851_reference_ram_region) {0x01c00000, 0x2000};
    request.bond_api = (const void *)(uintptr_t)request.bond_image.base;
    if (ats2851_loader_runtime_plan(&request, &plan)) return 248;

    uint32_t stack_top = plan.runtime.stack_top;
    plan.runtime.stack_top = 0;
    request.bond_image = (struct ats2851_reference_ram_region) {0xa0000000 + stack_top - 4, 4};
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_IMAGE_OVERLAP ||
        plan.runtime.stack_top) return 249;

    request.bond_image = (struct ats2851_reference_ram_region) {0xa0000000 + request.layout.image.base, 4};
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_RESERVED ||
        plan.runtime.stack_top) return 250;

    const struct ats2851_reference_ram_region controller = {0xa1c01000, 0x100};
    request.bond_image = (struct ats2851_reference_ram_region) {0x01c00000, 0x2000};
    request.reserved = &controller;
    request.reservation_count = 1;
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_RESERVED ||
        plan.runtime.stack_top) return 251;

    request.bond_image = (struct ats2851_reference_ram_region) {0xbffffff0, 32};
    if (ats2851_loader_runtime_plan(&request, &plan) != ATS2851_LOADER_START_INVALID ||
        plan.runtime.stack_top) return 252;

    request.bond_image = (struct ats2851_reference_ram_region) {0xa0000000 + stack_top, 4};
    if (ats2851_loader_runtime_plan(&request, &plan) || plan.runtime.stack_top != stack_top) return 253;
    return 0;
}

static int start_capture_runtime(const struct ats2851_irq_io *timer_io, struct timer1 *clock)
{
    /* Check the reference layout with the target's o32 sizes. The image
     * boundary and the reserved ranges are also exercised on the host. */
    const struct ats2851_reference_layout_request reference = {
        .arena = {0xbfc2d200, 0xa000}, .image = {0xbfc37000, 12},
        .stack_bytes = 12 * 1024, .dma_frames = 256, .adc_mask = 3, .dma_align = 32,
    };
    const struct ats2851_reference_ram_region reserved[] = {
        {0x9fc21000, 0x43bc}, {0x9fc253c0, 0x617c},
        {0x9fc38000, 0x1190}, {0x9fc40200, 0x4f50},
    };
    struct ats2851_reference_timed_layout plan;
    if (ats2851_reference_runtime_layout_timed(&reference, reserved,
            sizeof reserved / sizeof reserved[0], &plan)) return 224;

    struct ats2851_loader_startup config = startup_config(capture_arena, sizeof capture_arena, timer_io, clock);
    config.layout.stack_bytes = RUNTIME_STACK_BYTES;
    config.service_poll_ms = SERVICE_POLL_MS;
    config.layout.dma_frames = 256;
    config.layout.adc_mask = 3;
    config.layout.dma_align = 32;
    config.adc = &loader_adc;
    config.bond_flash = &bond_read_only.flash;
    config.bond_api = runtime_bonds();

    int status = regress_companion_storage_disjoint(&config);
    if (status) return status;

    if (ats2851_reference_runtime_layout_timed(&config.layout, 0, 0, &plan)) return 144;
    config.reserved = &plan.timer1;
    config.reservation_count = 1;
    capture_instance.layout.runtime.bytes_needed = UINT32_MAX;
    if (ats2851_loader_runtime_start(&config, &capture_instance) != ATS2851_LOADER_START_RESERVED ||
        capture_instance.layout.runtime.bytes_needed != UINT32_MAX || clock->reads || dma.cpu_ring) return 145;

    config.reserved = 0;
    config.reservation_count = 0;
    dma.bus_address = 0xfffffe00u; /* The last byte of the ring would wrap. */
    if (ats2851_loader_runtime_start(&config, &capture_instance) != ATS2851_LOADER_START_DMA_ADDRESS ||
        capture_instance.layout.runtime.bytes_needed != UINT32_MAX || clock->reads) return 146;

    dma.bus_address = 0x2000;
    clock->gated = 1;
    if (ats2851_loader_runtime_start(&config, &capture_instance) != ATS2851_LOADER_START_CLOCK ||
        capture_instance.layout.runtime.bytes_needed != UINT32_MAX || !clock->reads || dma.start) return 147;

    clock->gated = 0;
    if (ats2851_loader_runtime_start(&config, &capture_instance) ||
        capture_instance.layout.runtime.dma.base != (uintptr_t)dma.cpu_ring ||
        capture_instance.layout.runtime.stack_top != plan.runtime.stack_top ||
        capture_instance.runtime.binding != &capture_instance.binding ||
        capture_instance.runtime.capture != &capture_instance.capture ||
        capture_instance.runtime.bond_api != config.bond_api ||
        capture_instance.runtime.service_poll_ms != SERVICE_POLL_MS ||
        capture_instance.bonds_restored || bond_storage.reads != NOR_SCAN_READS || bond_storage.mutations ||
        capture_instance.capture.destination != dma.bus_address || dma.start || callback_error) return 148;

    binding = capture_instance.binding;
    module_state = binding.module;
    if (ats2851_module_bonds_pending(0) != -1 || ats2851_module_bonds_pending(module_state)) return 204;
    uart_state = binding.uart;
    inbox = (void *)(uintptr_t)capture_instance.layout.runtime.inbox.base;
    return ats2851_reference_hci_bind_host(inbox, 1) ? 150 : 0;
}

static int replay_trace(unsigned turns)
{
    for (unsigned i = 0; i < turns; ++i) {
        const struct trace_turn *turn = &trace[i];
        if (turn->kind == TRACE_UART) {
            uart_next = trace_bytes + turn->offset;
            uart_end = uart_next + turn->count;
        } else if (turn->kind != TRACE_POLL) {
            ats2851_reference_hci_host_received(trace_bytes + turn->offset, turn->count, turn->kind);
        }
        ++now;
        for (unsigned pass = 0; pass < 8; ++pass) {
            if (ats2851_reference_runtime_tick(&binding, now, 1, &report) ||
                report.controller_status < 0 || report.uart_status || report.uart.wire_errors ||
                report.adc_status != ATS2851_REFERENCE_RUNTIME_SKIPPED) return 0;
        }
        if (uart_next != uart_end) return 0;
    }
    return !callback_error;
}

static int tick(void)
{
    return ats2851_reference_runtime_tick_managed(&binding, &capture_instance.capture, ++now, 2, &report) ||
           report.controller_status < 0 || report.uart_status || callback_error;
}

static int alarm_recovery_test(struct timer0 *timer)
{
    const struct ats2851_loader_runtime *loader = &capture_instance.runtime;
    struct ats2851_loader_observation observed;

    /* The timer is running, but this alarm state never claimed it. */
    timer->control = 0x22;
    timer->reload = 123;
    timer->mask = TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_ALARM_ERROR ||
        observed.alarm_status != ATS2851_IRQ_BUSY || timer->control != 0x22 || timer->reload != 123 ||
        timer->mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ)) return 169;

    /* The prior owner releases the timer. Hold the next two reload writes. */
    timer->control = 0;
    timer->mask = TIMER0_NEIGHBOR_IRQ;
    timer->hold_reload = 1;
    for (unsigned attempt = 0; attempt < 2; ++attempt) {
        if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_ALARM_ERROR ||
            observed.alarm_status != ATS2851_IRQ_WRITE_TIMEOUT || timer->control || timer->reload != 123 ||
            timer->mask != TIMER0_NEIGHBOR_IRQ) return 170 + attempt;
    }

    timer->hold_reload = 0;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer->control != 0x22 ||
        timer->reload != SERVICE_POLL_MS * (TIMER0_HZ / 1000) ||
        timer->mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ) || callback_error) return 172;
    return 0;
}

static int idle_arrival_test(struct timer0 *timer)
{
    const struct ats2851_loader_runtime *loader = &capture_instance.runtime;
    struct ats2851_loader_observation observed;
    struct idle_board board = {0};
    const struct ats2851_loader_idle_io io = {&board, idle_lock, idle_unlock, idle_pending, idle_wait};
    if (ats2851_module_hci_rx_pending(0) != -1 || ats2851_module_hci_rx_pending(inbox)) return 157;

    timer->publish_on_reload = 1;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_AGAIN ||
        observed.tick.controller_status || observed.tick.controller.inbound_packets ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || ats2851_module_hci_rx_pending(inbox) != 1)
        return 158;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller.inbound_packets != 1 || ats2851_module_hci_rx_pending(inbox)) return 159;

    board.publish_before_lock = ignored_hci_event;
    board.publish_bytes = sizeof ignored_hci_event;
    if (ats2851_loader_runtime_wait(loader, &observed, &io) != ATS2851_LOADER_AGAIN ||
        board.locked || board.wait_calls || ats2851_module_hci_rx_pending(inbox) != 1) return 160;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller.inbound_packets != 1) return 161;

    board.pending = 1;
    if (ats2851_loader_runtime_wait(loader, &observed, &io) != ATS2851_LOADER_AGAIN ||
        board.locked || board.wait_calls) return 162;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT) return 163;
    board.pending = 0;
    if (ats2851_loader_runtime_wait(loader, &observed, &io) != ATS2851_LOADER_WAIT ||
        board.locked || board.wait_calls != 1 || callback_error) return 164;
    return 0;
}

struct recovery_board {
    struct timer1 *clock;
    uint32_t callbacks_live, reset_done;
    uint32_t quiesce_calls, reset_calls, resume_calls;
    int32_t quiesce_status, reset_status, resume_status;
};

static int32_t recovery_quiesce(void *context)
{
    struct recovery_board *board = context;
    ++board->quiesce_calls;
    if (dma.start || !board->callbacks_live || board->reset_done) callback_error = 1;
    if (board->quiesce_status) return board->quiesce_status;
    int32_t status = ats2851_reference_hci_bind_host(inbox, 0);
    if (!status) board->callbacks_live = 0;
    return status;
}

static int32_t recovery_reset(void *context)
{
    struct recovery_board *board = context;
    ++board->reset_calls;
    if (board->callbacks_live || board->reset_done) callback_error = 1;
    if (board->reset_status) return board->reset_status;
    board->reset_done = 1;
    board->clock->control = 0;
    return 0;
}

static int32_t recovery_resume(void *context)
{
    struct recovery_board *board = context;
    ++board->resume_calls;
    if (board->callbacks_live || !board->reset_done || ats2851_module_hci_rx_pending(inbox)) callback_error = 1;
    if (board->resume_status) return board->resume_status;
    int32_t status = ats2851_reference_hci_bind_host(inbox, 1);
    if (status) return status;
    board->callbacks_live = 1;
    ats2851_reference_hci_host_received(ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT);
    return 0;
}

static int complete_capture_recovery(const struct ats2851_loader_runtime *loader,
                                     struct ats2851_loader_observation *observed, struct timer1 *clock)
{
    struct recovery_board board = {
        .clock = clock, .callbacks_live = 1, .quiesce_status = 1, .reset_status = 1, .resume_status = -23,
    };
    const struct ats2851_loader_recovery_io io = {&board, recovery_quiesce, recovery_reset, recovery_resume};
    struct ats2851_loader_recovery recovery = {0};
    struct ats2851_loader_observation before_stop = *observed;
    before_stop.tick.adc_status = ATS2851_ADC_STOP_PENDING;
    if (ats2851_loader_runtime_recover(loader, &before_stop, &io, &seed, 1, &recovery) != ATS2851_LOADER_INVALID ||
        board.quiesce_calls) return 180;

    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_RECOVERY_PENDING ||
        recovery.phase != ATS2851_LOADER_QUIESCE || recovery.status != 1 || board.quiesce_calls != 1 ||
        !board.callbacks_live || board.reset_calls || !ats2851_module_hci_rx_pending(inbox)) return 181;

    board.quiesce_status = 0;
    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_RECOVERY_PENDING ||
        recovery.phase != ATS2851_LOADER_RESET || recovery.status != 1 || board.quiesce_calls != 2 ||
        board.callbacks_live || board.reset_calls != 1 || board.resume_calls) return 182;

    board.reset_status = 0;
    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_CLOCK_ERROR ||
        recovery.phase != ATS2851_LOADER_RESTART_RUNTIME || recovery.status != ATS2851_TIMER_NOT_CONFIGURED ||
        board.reset_calls != 2 || !board.reset_done || board.resume_calls) return 183;

    clock->control = 0x24;
    clock->counter = 131;
    const uint64_t rebased = observed->now_ms + 3;
    if (ats2851_loader_runtime_rebase_clock(loader, TIMER0_HZ, rebased, observed) != ATS2851_LOADER_AGAIN ||
        ats2851_loader_runtime_recover(loader, observed, &io, &seed, 0, &recovery) != ATS2851_LOADER_RECOVERY_ERROR ||
        recovery.phase != ATS2851_LOADER_RESTART_RUNTIME || recovery.status != ATS2851_UART_ERROR ||
        board.reset_calls != 2 || board.callbacks_live || board.resume_calls ||
        ats2851_module_hci_rx_pending(inbox) != 1) return 184;

    /* With a fresh UART boundary, resume the same recovery without repeating reset. */
    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_RECOVERY_ERROR ||
        recovery.phase != ATS2851_LOADER_RESUME || recovery.status != -23 || board.reset_calls != 2 ||
        board.callbacks_live || board.resume_calls != 1 || observed->now_ms != rebased) return 184;
    ats2851_reference_hci_host_received(ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT);
    if (ats2851_module_hci_rx_pending(inbox)) return 185;

    board.resume_status = 0;
    const uint32_t reads = clock->reads;
    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_AGAIN ||
        recovery.phase != ATS2851_LOADER_RECOVERY_COMPLETE || recovery.status || !board.callbacks_live ||
        board.resume_calls != 2 || board.quiesce_calls != 2 || board.reset_calls != 2 || clock->reads != reads ||
        ats2851_module_hci_rx_pending(inbox) != 1 || callback_error) return 186;
    if (ats2851_loader_runtime_recover(loader, observed, &io, &seed, 1, &recovery) != ATS2851_LOADER_AGAIN ||
        board.resume_calls != 2 || board.reset_calls != 2) return 187;
    return 0;
}

static int capture_test(const struct ats2851_module_v1 *module, struct ats2851_capture_info *capture,
                        struct timer0 *timer, struct timer1 *clock)
{
    const struct ats2851_loader_runtime *loader = &capture_instance.runtime;
    void *alarm_state = loader->alarm_state;
    const struct ats2851_irq_io *timer_io = loader->alarm_io;
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    binding = capture_instance.binding;

    if (tick() || report.adc_status != ATS2851_REFERENCE_ADC_ARM_WAIT || dma.start || dma.arm_calls != 1)
        return 10;
    dma.allow_arm = 1;
    dma.enabled = DMA_HALF | NEIGHBOR_IRQ;
    if (tick() || report.adc_status != ATS2851_REFERENCE_ADC_ARMED || !dma.start ||
        dma.enabled != (DMA_HALF | DMA_COMPLETE | NEIGHBOR_IRQ) || (dma.digital & 3) != 3 ||
        dma.bytes != 1024 || dma.destination != dma.bus_address)
        return 11;

    /* Model the samples written to both halves of the mapped ring. */
    for (uint32_t i = 0; i < 512; ++i) dma.cpu_ring[i] = (int16_t)((int32_t)i * 79 - 10000);
    return_credits = 1;
    dma.pending = DMA_HALF;
    dma.remaining = dma.bytes / 2;
    if (tick() || report.adc_status != ATS2851_ADC_SUBMITTED || report.adc.accepted != 256 ||
        report.controller_status != 1 || dma.pending || dma.copies != 1)
        return 13;

    /* Settle the media sent from the first half before isolating the reload wakeup. */
    for (unsigned pass = 0; pass < 8 && report.controller_status == 1; ++pass) {
        if (tick() || report.adc_status != ATS2851_ADC_PENDING || report.adc.accepted) return 14;
    }
    if (report.controller_status || !media_packets) return 15;
    dma.pending = DMA_COMPLETE;
    dma.remaining = 0;
    if (tick() || report.adc_status != ATS2851_ADC_PENDING || report.adc.accepted ||
        report.controller_status != 1 || report.controller.inbound_packets ||
        dma.pending != DMA_COMPLETE || dma.copies != 1)
        return 16;
    if (ats2851_reference_runtime_arm_wakeup(&binding, alarm_state, timer_io, now, TIMER0_HZ, 3, 0) !=
            ATS2851_REFERENCE_WAKE_DUE || timer->control || timer->mask != TIMER0_NEIGHBOR_IRQ) return 117;
    /* A 128-frame half lasts less than 3 ms at either rate. The configured
     * 10 ms fallback must wake during the first half of the next period. */
    uint64_t clocked_now = now + 1;
    clock->counter -= (uint32_t)clocked_now * (TIMER0_HZ / 1000);
    struct ats2851_loader_runtime reload_loader = *loader;
    reload_loader.adc_poll_ms = 10;
    reload_loader.service_poll_ms = 0;
    struct ats2851_loader_observation observed;
    if (ats2851_loader_runtime_turn(&reload_loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.now_ms != clocked_now || observed.tick.controller_status ||
        observed.tick.adc_status != ATS2851_ADC_PENDING || observed.tick.adc.accepted ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer->reload != 2 * (TIMER0_HZ / 1000) ||
        dma.pending != DMA_COMPLETE || dma.copies != 1) return 13;
    clock->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(&reload_loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.now_ms != clocked_now + 2 || observed.tick.adc_status != ATS2851_ADC_PENDING ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer->reload != 2 * (TIMER0_HZ / 1000) ||
        dma.pending != DMA_COMPLETE || dma.copies != 1) return 16;
    clock->counter -= timer->reload;
    timer->control = 3;
    dma.remaining = dma.bytes - 4 * (SAMPLE_RATE / 500);
    if (ats2851_loader_runtime_turn(&reload_loader, &observed) != ATS2851_LOADER_AGAIN ||
        observed.now_ms != clocked_now + 4 || observed.tick.adc_status != ATS2851_ADC_SUBMITTED ||
        observed.tick.adc.accepted != 256 || dma.pending || dma.copies != 2)
        return 17;
    now = clocked_now = observed.now_ms;
    if (tick() || report.adc_status != ATS2851_ADC_PENDING || dma.copies != 2) return 18;

    dma.pending = DMA_HALF | DMA_COMPLETE;
    dma.defer_stop = 1;
    dma.enabled |= LATE_NEIGHBOR_IRQ;
    if (tick() || report.adc_status != ATS2851_ADC_OVERRUN || !dma.start || dma.control & DMA_RELOAD ||
        dma.fifo & 0x81 || dma.digital & 3 || dma.enabled != (NEIGHBOR_IRQ | LATE_NEIGHBOR_IRQ))
        return 19;
    if (ats2851_reference_runtime_arm_wakeup(&binding, alarm_state, timer_io, now, TIMER0_HZ, 3, 2) !=
            ATS2851_REFERENCE_WAKE_ARMED || timer->reload != 2 * (TIMER0_HZ / 1000)) return 118;
    if (irq->cancel_timer0(alarm_state, timer_io)) return 119;
    if (tick() || report.adc_status != ATS2851_ADC_STOP_PENDING || !dma.start || dma.copies != 2)
        return 20;
    dma.start = dma.defer_stop = 0;
    if (tick() || report.adc_status != ATS2851_ADC_STOPPED || dma.pending ||
        dma.enabled != (DMA_HALF | NEIGHBOR_IRQ | LATE_NEIGHBOR_IRQ))
        return 21;
    dma.allow_arm = 0;
    if (tick() || report.adc_status != ATS2851_ADC_CAPTURE_GAP || dma.arm_calls != 2 || dma.start)
        return 22;
    if (module->gap(module_state, capture->generation, 256) ||
        tick() || report.adc_status != ATS2851_REFERENCE_ADC_ARM_WAIT || dma.arm_calls != 3 || dma.start)
        return 23;
    dma.allow_arm = 1;
    if (tick() || report.adc_status != ATS2851_REFERENCE_ADC_ARMED || !dma.start) return 24;

    const uint32_t framing_error = 0x00400000;
    uart_wire_error = framing_error;
    if (tick() || report.uart.wire_errors != framing_error || uart_wire_error) return 25;

    /* Bring Timer1 to the time reached by the subsequent raw ticks. */
    clock->counter -= (uint32_t)(now + 1 - clocked_now) * (TIMER0_HZ / 1000);
    const uint8_t truncated_event[] = {0x10, 1};
    dma.defer_stop = 1;
    dma.pending = DMA_HALF;
    ats2851_reference_hci_host_received(truncated_event, sizeof truncated_event, ATS2851_HCI_EVENT);
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller_status != ATS2851_HCI_RX_MALFORMED ||
        observed.tick.adc_status != ATS2851_ADC_STOP_PENDING ||
        observed.now_ms != now + 1 || !dma.start || dma.copies != 2)
        return 25;
    uint64_t protocol_deadline;
    if (ats2851_reference_runtime_next_deadline(module_state, &protocol_deadline) ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer->reload != 2 * (TIMER0_HZ / 1000) ||
        timer->mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ)) return 120;
    struct idle_board board = {0};
    const struct ats2851_loader_idle_io idle = {&board, idle_lock, idle_unlock, idle_pending, idle_wait};
    if (ats2851_module_hci_rx_pending(inbox) != 1 ||
        ats2851_loader_runtime_wait(loader, &observed, &idle) != ATS2851_LOADER_WAIT ||
        board.locked || board.wait_calls != 1 || callback_error) return 165;

    clock->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller_status >= 0 || observed.tick.adc_status != ATS2851_ADC_STOP_PENDING ||
        observed.now_ms != now + 3 || !dma.start || dma.copies != 2) return 121;
    if (observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
        timer->reload != 2 * (TIMER0_HZ / 1000) || timer->mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ)) return 122;

    dma.start = dma.defer_stop = 0;
    clock->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_RECOVER_CONTROLLER ||
        observed.tick.controller_status >= 0 || observed.tick.uart_status != ATS2851_REFERENCE_RUNTIME_SKIPPED ||
        observed.tick.adc_status != ATS2851_ADC_STOPPED || observed.now_ms != now + 5 || dma.pending ||
        module->capture(module_state, capture) || callback_error)
        return 26;
    if (observed.alarm_status || timer->control || timer->mask != TIMER0_NEIGHBOR_IRQ) return 123;

    int status = complete_capture_recovery(loader, &observed, clock);
    if (status) return status;
    now = observed.now_ms;
    last_command = 0;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_AGAIN ||
        observed.tick.controller_status <= 0 || observed.tick.controller.inbound_packets != 1 ||
        last_command != 0x0c03 || dma.start || callback_error)
        return 142;
    return 0;
}

static int clock_recovery_test(struct timer0 *timer, struct timer1 *clock)
{
    const struct ats2851_loader_runtime *loader = &capture_instance.runtime;
    struct ats2851_loader_observation observed;
    uint64_t deadline;
    if (ats2851_reference_runtime_next_deadline(module_state, &deadline) != 1 || deadline != now + 1000 ||
        ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT || observed.now_ms != now ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED) return 173;

    clock->control = 0;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_CLOCK_ERROR ||
        observed.clock_status != ATS2851_TIMER_NOT_CONFIGURED || observed.now_ms != now || callback_error)
        return 143;
    uint64_t rebased = deadline - 3;
    if (ats2851_loader_runtime_rebase_clock(loader, TIMER0_HZ, now - 1, &observed) != ATS2851_LOADER_INVALID ||
        observed.now_ms != now || timer->control != 0x22) return 174;

    timer->hold_mask = 1;
    const uint32_t prior_reads = clock->reads;
    if (ats2851_loader_runtime_rebase_clock(loader, TIMER0_HZ, rebased, &observed) != ATS2851_LOADER_ALARM_ERROR ||
        observed.alarm_status != ATS2851_IRQ_WRITE_TIMEOUT || observed.now_ms != now ||
        clock->reads != prior_reads) return 175;
    timer->hold_mask = 0;
    if (ats2851_loader_runtime_rebase_clock(loader, TIMER0_HZ, rebased, &observed) != ATS2851_LOADER_CLOCK_ERROR ||
        observed.clock_status != ATS2851_TIMER_NOT_CONFIGURED || observed.now_ms != now ||
        timer->control || timer->mask != TIMER0_NEIGHBOR_IRQ) return 176;

    /* The new counter has a different origin. The outstanding HCI timeout stays absolute. */
    clock->control = 0x24;
    clock->counter = 101;
    ats2851_reference_hci_host_received(ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT);
    if (ats2851_loader_runtime_rebase_clock(loader, TIMER0_HZ, rebased, &observed) != ATS2851_LOADER_AGAIN ||
        observed.now_ms != rebased || observed.alarm_status || observed.clock_status) return 177;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller.inbound_packets != 1 || observed.now_ms != rebased ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
        timer->reload != 3 * (TIMER0_HZ / 1000)) return 178;
    clock->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(loader, &observed) != ATS2851_LOADER_RECOVER_CONTROLLER ||
        observed.tick.controller_status >= 0 || observed.now_ms != deadline ||
        timer->control || timer->mask != TIMER0_NEIGHBOR_IRQ || callback_error) return 179;
    now = observed.now_ms;
    return 0;
}

static int rejected_event_test(const struct ats2851_module_v1 *module)
{
    /* The HCI header is complete. Command Complete still needs credits and an opcode. */
    const uint8_t incomplete_reply[] = {0x0e, 0};
    const uint8_t later_event[] = {0xff, 0};
    if (rx->reset(inbox) || module->restart(module_state, ++now, &seed) ||
        rx->enqueue(inbox, incomplete_reply, sizeof incomplete_reply, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, later_event, sizeof later_event, ATS2851_HCI_EVENT) ||
        rx->drain_one(inbox, module_state, now) != ATS2851_HCI_RX_REJECTED)
        return 27;
    struct ats2851_reference_hci_progress progress;
    if (ats2851_reference_hci_service(inbox, module_state, ++now, 1, worker, &progress) !=
            ATS2851_HCI_RX_RESET_REQUIRED || progress.inbound_packets || progress.worker_steps)
        return 28;
    return 0;
}

static int uart_restart_test(struct timer0 *timer, struct timer1 *clock)
{
    binding.adc = 0;
    binding.adc_io = 0;
    binding.adc_copy = 0;
    uart_capture_tx = reply_to_ready = 1;
    if (ats2851_loader_runtime_restart(&binding, ++now, &seed, 0) ||
        !replay_trace(STARTUP_TURNS) || uart_tx_count)
        return 29;

    struct ats2851_loader_runtime loader = capture_instance.runtime;
    loader.binding = &binding;
    loader.capture = 0;
    const struct ats2851_reference_timer1_v1 *clock_api = ats2851_reference_timer1_api();
    if (clock_api->init(loader.clock_state, clock, timer1_read, TIMER0_HZ, ++now)) return 166;

    struct ats2851_loader_observation observed;
    uart_slots = 2;
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.uart_status || observed.tick.uart.sent != 2 || uart_tx_count != 2)
        return 30;
    if (observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
        timer->reload != SERVICE_POLL_MS * (TIMER0_HZ / 1000)) return 167;

    /* The UART becomes writable with no UART wake. Only Timer0 expires. */
    uart_slots = sizeof uart_tx - uart_tx_count;
    clock->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_AGAIN ||
        observed.tick.uart_status || observed.tick.uart.sent != 3 || observed.tick.uart.received ||
        uart_next == uart_end || observed.tick.controller_status != 1 ||
        observed.now_ms != now + SERVICE_POLL_MS || timer->control || timer->mask != TIMER0_NEIGHBOR_IRQ)
        return 31;
    now = observed.now_ms;
    unsigned received = 0;
    for (unsigned pass = 0; pass < 3; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) || report.uart_status)
            return 32;
        received += report.uart.received;
    }
    if (received != sizeof query || uart_tx_count != sizeof ready_and_identity || callback_error) return 33;
    for (unsigned i = 0; i < sizeof ready_and_identity; ++i) {
        if (uart_tx[i] != ready_and_identity[i]) return 34;
    }
    return 0;
}

static int queue_media(const struct ats2851_module_v1 *module)
{
    struct ats2851_capture_info capture;
    static const int16_t samples[256];
    if (module->capture(module_state, &capture) != 1 ||
        module->pcm(module_state, capture.generation, samples, 256) != 256) return 0;
    const uint32_t prior_refused = refused_media;
    hold_media = return_credits = 1;
    return !ats2851_reference_runtime_tick(&binding, ++now, 1, &report) &&
           report.controller_status >= 0 && !report.uart_status && refused_media > prior_refused;
}

/* 2026-11-30. Deferred ACL alone kept the loader from idling even when
 * both the inbox and the worker had no immediate action to take. */
static int regress_idle_with_deferred_acl(const uint8_t *credit, uint32_t bytes)
{
    struct ats2851_loader_runtime loader = capture_instance.runtime;
    loader.binding = &binding;
    loader.capture = 0;
    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    if (clock->init(loader.clock_state, loader.clock_context, loader.clock_read, loader.alarm_hz, ++now)) return 57;

    struct ats2851_loader_observation observed;
    struct idle_board board = {0};
    const struct ats2851_loader_idle_io idle = {&board, idle_lock, idle_unlock, idle_pending, idle_wait};
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller_status || observed.tick.controller.inbound_packets || observed.tick.uart_status ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
        ats2851_module_hci_rx_pending(inbox) != 1 || ats2851_module_hci_rx_runnable(inbox, module_state) ||
        ats2851_loader_runtime_wait(&loader, &observed, &idle) != ATS2851_LOADER_WAIT ||
        board.locked || board.wait_calls != 1 || callback_error) return 57;

    board.publish_before_lock = credit;
    board.publish_bytes = bytes;
    if (ats2851_loader_runtime_wait(&loader, &observed, &idle) != ATS2851_LOADER_AGAIN ||
        board.locked || board.wait_calls != 1 || board.publish_before_lock || callback_error ||
        ats2851_module_hci_rx_runnable(inbox, module_state) != 1) return 57;
    if (ats2851_probe_irq_api()->cancel_timer0(loader.alarm_state, loader.alarm_io)) return 57;
    now = observed.now_ms;
    return 0;
}

static int defer_acl(uint8_t *next_id)
{
    burst_echo_replies = return_credits = 0;
    uint8_t id = 0x70;
    do {
        const uint8_t echo[] = {1, 0x20, 9, 0, 5, 0, 1, 0, 8, id, 1, 0, id};
        if (rx->enqueue(inbox, echo, sizeof echo, ATS2851_HCI_ACL) ||
            ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 58;
        ++id;
    } while (id < 0x80 && !ats2851_module_hci_rx_pending(inbox));
    if (burst_echo_replies != 3 || ats2851_module_hci_rx_pending(inbox) != 1) return 59;

    /* With no credit to deliver, the deferred ACL alone is no work hint. */
    if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
        report.controller_status || report.uart_status || report.controller.inbound_packets ||
        ats2851_module_hci_rx_pending(inbox) != 1) return 57;
    if (next_id) *next_id = id;
    return 0;
}

/* 2026-11-30. An ACL request waiting for room can precede a credit event
 * already in the inbox, or prevent the worker from dispatching that event. */
static int regress_deferred_acl_with_queued_credits(int worker_delivery)
{
    uint8_t id;
    int status = defer_acl(&id);
    if (status) return status;
    uint8_t completed[] = {0x13, 5, 1, 1, 0, 3, 0};
    if (worker_delivery) {
        /* Leave exactly one slot for the callback. The older ACL must remain ordered. */
        for (uint32_t queued = 1; queued + 1 < rx->packet_slots; ++queued, ++id) {
            const uint8_t echo[] = {1, 0x20, 9, 0, 5, 0, 1, 0, 8, id, 1, 0, id};
            if (rx->enqueue(inbox, echo, sizeof echo, ATS2851_HCI_ACL)) return 60;
        }
        worker_credits = completed[5];
        if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
            report.controller_status || report.uart_status || report.controller.worker_steps ||
            worker_credits != completed[5]) return 60;
        if (ats2851_reference_hci_bind_host(inbox, ATS2851_HCI_HOST_ATTACH_SINGLE_CALLBACK)) return 60;
    } else {
        status = regress_idle_with_deferred_acl(completed, sizeof completed);
        if (status) return status;
    }
    for (unsigned pass = 0; pass < 12; ++pass) {
        const uint32_t previous = burst_echo_replies;
        if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 61;
        if (worker_delivery && pass == 0 && (worker_credits || report.controller.worker_steps != 1)) return 61;
        completed[5] = burst_echo_replies - previous;
        if (completed[5]) {
            if (rx->enqueue(inbox, completed, sizeof completed, ATS2851_HCI_EVENT)) return 60;
        } else if (!report.controller_status) {
            break;
        }
    }
    if (worker_credits || burst_echo_replies != id - 0x70u || report.controller_status ||
        ats2851_module_hci_rx_pending(inbox))
        return 62;
    if (worker_delivery && ats2851_reference_hci_bind_host(inbox, ATS2851_HCI_HOST_ATTACH)) return 60;
    return 0;
}

static int start_capture_with_deferred_acl(const struct ats2851_module_v1 *module,
                                           const struct ats2851_module_uart_v1 *uart)
{
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0])) return 150;
    int status = defer_acl(0);
    if (status) return status;
    if (ats2851_module_hci_rx_runnable(inbox, module_state)) return 197;

    binding = capture_instance.binding;
    dma.allow_arm = 1;
    dma.start = dma.defer_stop = dma.copies = dma.pending = 0;
    if (ats2851_module_adc_api()->init(binding.adc) || tick() ||
        report.adc_status != ATS2851_REFERENCE_ADC_ARMED || !dma.start) return 197;
    return 0;
}

/* 2026-11-30. A controller Hardware Error behind a deferred ACL packet
 * left capture running while the host waited for ACL transmit credits. */
static int regress_hardware_error_retires_capture(const struct ats2851_module_v1 *module,
                                                  const struct ats2851_module_uart_v1 *uart)
{
    const struct ats2851_reference_runtime_binding saved = binding;
    int status = start_capture_with_deferred_acl(module, uart);
    if (status) return status;

    static const uint8_t hardware_error[] = {0x10, 1, 0x02};
    ats2851_reference_hci_host_received(hardware_error, sizeof hardware_error, ATS2851_HCI_EVENT);
    dma.pending = DMA_HALF;
    dma.remaining = dma.bytes / 2;
    dma.defer_stop = 1;
    struct ats2851_capture_info capture;
    if (ats2851_module_hci_rx_runnable(inbox, module_state) != 1 ||
        ats2851_reference_runtime_tick_managed(&binding, &capture_instance.capture, ++now, 2, &report) ||
        report.controller_status != ATS2851_HCI_RX_RESET_REQUIRED || report.controller.worker_steps ||
        report.controller.inbound_packets || report.uart_status != ATS2851_REFERENCE_RUNTIME_SKIPPED ||
        report.adc_status != ATS2851_ADC_STOP_PENDING || dma.copies || !dma.start ||
        module->capture(module_state, &capture))
        return 198;
    dma.start = dma.defer_stop = 0;
    if (ats2851_reference_runtime_tick_managed(&binding, &capture_instance.capture, ++now, 2, &report) ||
        report.controller_status != ATS2851_HCI_RX_RESET_REQUIRED || report.adc_status != ATS2851_ADC_STOPPED ||
        dma.pending || dma.copies || callback_error)
        return 199;
    binding = saved;
    return 0;
}

/* 2026-11-30. A peer disconnect behind deferred ACL left the audio path
 * open while the foreground waited for credits for the closed link. */
static int regress_peer_disconnect_retires_capture(const struct ats2851_module_v1 *module,
                                                    const struct ats2851_module_uart_v1 *uart)
{
    const struct ats2851_reference_runtime_binding saved = binding;
    int status = start_capture_with_deferred_acl(module, uart);
    if (status) return status;

    static const uint8_t credits[] = {0x13, 5, 1, 1, 0, 3, 0};
    static const uint8_t peer_closed[] = {0x05, 4, 0, 1, 0, 0x13};
    if (rx->enqueue(inbox, ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, credits, sizeof credits, ATS2851_HCI_EVENT) ||
        ats2851_module_hci_rx_runnable(inbox, module_state)) return 197;
    ats2851_reference_hci_host_received(peer_closed, sizeof peer_closed, ATS2851_HCI_EVENT);
    dma.pending = DMA_HALF;
    dma.remaining = dma.bytes / 2;
    dma.defer_stop = 1;
    last_command = 0;
    const uint32_t echo_replies_before = burst_echo_replies;
    struct ats2851_capture_info capture;
    if (ats2851_module_hci_rx_runnable(inbox, module_state) != 1 || tick() ||
        report.controller.inbound_packets != 4 || report.adc_status != ATS2851_ADC_STOP_PENDING ||
        dma.copies || !dma.start || module->capture(module_state, &capture) || last_command ||
        burst_echo_replies != echo_replies_before || ats2851_module_hci_rx_pending(inbox))
        return 198;
    dma.start = dma.defer_stop = 0;
    if (tick() || report.adc_status != ATS2851_ADC_STOPPED || dma.pending || dma.copies || last_command)
        return 199;
    binding = saved;
    return 0;
}

static int media_teardown_test(const struct ats2851_module_v1 *module, const struct ats2851_module_uart_v1 *uart)
{
    uart_capture_tx = return_credits = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0])) return 35;

    /* Four AVDTP requests arrive before a foreground tick. The worker
     * yields while the fourth packet waits for space in the profile queue. */
    discover_replies = 0;
    return_credits = 1;
    for (uint8_t header = 0x80; header <= 0xb0; header += 16) {
        const uint8_t discover[] = {1, 0x20, 6, 0, 2, 0, 0x41, 0, header, 1};
        if (rx->enqueue(inbox, discover, sizeof discover, ATS2851_HCI_ACL)) return 116;
    }
    if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) || report.controller_status != 1 ||
        report.uart_status || report.controller.worker_steps || report.controller.inbound_packets < 4)
        return 118;
    for (unsigned pass = 0; pass < 4 && report.controller_status == 1; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
            report.controller_status < 0 || report.uart_status) return 118;
    }
    if (discover_replies != 4 || callback_error || report.controller_status) return 118;

    /* Fill the inbox again with fixed-channel signaling while HCI TX is busy.
     * The tick must preserve the worker's yield even with no output progress. */
    burst_echo_replies = 0;
    hold_echo_burst = 1;
    for (uint8_t id = 0x70; id < 0x74; ++id) {
        const uint8_t echo[] = {1, 0x20, 9, 0, 5, 0, 1, 0, 8, id, 1, 0, id};
        if (rx->enqueue(inbox, echo, sizeof echo, ATS2851_HCI_ACL)) return 203;
    }
    if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) || report.controller_status != 1 ||
        report.uart_status || report.controller.worker_steps || report.controller.inbound_packets != 4 ||
        burst_echo_replies)
        return 203;
    hold_echo_burst = 0;
    for (unsigned pass = 0; pass < 4 && report.controller_status == 1; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 2, &report) ||
            report.controller_status < 0 || report.uart_status) return 203;
    }
    if (burst_echo_replies != 4 || callback_error || report.controller_status) return 203;
    int status = regress_deferred_acl_with_queued_credits(0);
    if (status) return status;
    status = regress_deferred_acl_with_queued_credits(1);
    if (status) return status;
    if (!queue_media(module)) return 36;

    /* Leave the player's identity response queued behind its ACK. */
    uart_capture_tx = player_busy = 1;
    reply_to_ready = uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = query;
    uart_end = query + sizeof query;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status ||
        report.uart.received != sizeof query || uart_tx_count) return 45;

    struct ats2851_capture_info capture;
    /* Peer Suspend and Start for the source SEID on the AVDTP signaling channel. */
    const uint8_t suspend[] = {1, 0x20, 7, 0, 3, 0, 0x41, 0, 0x60, 9, 4};
    const uint8_t resume[] = {1, 0x20, 7, 0, 3, 0, 0x41, 0, 0x70, 7, 4};
    uint32_t prior_media = media_packets;
    hold_media = 0;
    if (rx->enqueue(inbox, suspend, sizeof suspend, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 41;
    if (media_packets != prior_media) return 43;
    if (media_suspend_replies != 1 || module->capture(module_state, &capture) || uart_tx_count) return 42;
    player_busy = 0;
    const unsigned identity_bytes = sizeof ready_and_identity - READY_BYTES;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || uart_tx_count != identity_bytes) return 46;
    for (unsigned i = 0; i < identity_bytes; ++i) {
        if (uart_tx[i] != ready_and_identity[READY_BYTES + i]) return 47;
    }
    uart_capture_tx = 0;
    if (rx->enqueue(inbox, resume, sizeof resume, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || !queue_media(module)) return 44;

    /* Disconnect Request for local media CID 0x0043 and peer CID 0x0042. */
    const uint8_t close[] = {1, 0x20, 12, 0, 8, 0, 1, 0, 6, 0x55, 4, 0, 0x43, 0, 0x42, 0};
    prior_media = media_packets;
    hold_media = 0;
    if (rx->enqueue(inbox, close, sizeof close, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 38;
    if (media_close_replies != 1 || module->capture(module_state, &capture)) return 39;
    if (media_packets != prior_media) return 40;
    return 0;
}

static int media_stall_test(const struct ats2851_module_v1 *module, const struct ats2851_module_uart_v1 *uart)
{
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0])) return 95;
    if (!queue_media(module)) return 96;
    uint64_t deadline;
    if (ats2851_reference_runtime_next_deadline(module_state, &deadline) != 1 ||
        deadline != now + 5000) return 101;
    const uint8_t echo[] = {1, 0x20, 9, 0, 5, 0, 1, 0, 8, 0x61, 1, 0, 0xa5};
    const uint32_t prior_media = media_packets;
    echo_replies = discover_replies = last_command = 0;
    for (unsigned i = 0; i < 4; ++i) {
        now += 1000;
        const uint8_t discover[] = {1, 0x20, 6, 0, 2, 0, 0x41, 0, 0x80 + 16 * i, 1};
        if (rx->enqueue(inbox, echo, sizeof echo, ATS2851_HCI_ACL) ||
            rx->enqueue(inbox, discover, sizeof discover, ATS2851_HCI_ACL) ||
            ats2851_reference_runtime_tick(&binding, now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 97;
        if (echo_replies != i + 1 || discover_replies != i + 1 || last_command) return 98;
        uint64_t next;
        if (ats2851_reference_runtime_next_deadline(module_state, &next) != 1 || next != deadline)
            return 102;
    }
    now = deadline;
    if (ats2851_reference_runtime_tick(&binding, now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 99;
    if (last_command != 0x0406 || media_packets != prior_media) return 100;
    return 0;
}

static int capture_backpressure_fault_test(const struct ats2851_module_v1 *module,
                                          const struct ats2851_module_uart_v1 *uart, int stopped)
{
    struct ats2851_reference_runtime_binding saved = binding;
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0]) || !queue_media(module)) return 150;

    binding = capture_instance.binding;
    const struct ats2851_module_adc_v1 *adc = ats2851_module_adc_api();
    dma.allow_arm = 1;
    dma.start = dma.defer_stop = dma.copies = dma.pending = 0;
    if (adc->init(binding.adc) || tick() || report.adc_status != ATS2851_REFERENCE_ADC_ARMED) return 150;

    /* Fill the PCM queue behind the refused media packet and staged encoder output. */
    struct ats2851_capture_info capture;
    static const int16_t backlog[2048];
    if (module->capture(module_state, &capture) != 1 ||
        module->pcm(module_state, capture.generation, backlog, 2048) != 2048 || tick() ||
        module->pcm(module_state, capture.generation, backlog, 2048) <= 0) return 150;

    dma.pending = DMA_HALF;
    dma.remaining = dma.bytes / 2;
    if (tick() || report.adc_status != ATS2851_ADC_BACKPRESSURE || report.adc.accepted ||
        report.adc.remaining != 256 || dma.pending || dma.copies != 1) return 195;
    dma.pending = DMA_COMPLETE;
    dma.remaining = dma.bytes;
    if (tick() || report.adc_status != ATS2851_ADC_BACKPRESSURE || report.adc.accepted ||
        report.adc.remaining != 256 || dma.pending != DMA_COMPLETE || dma.copies != 1) return 195;

    if (stopped) {
        dma.start = 0;
    } else {
        dma.pending |= DMA_HALF;
        dma.remaining = dma.bytes / 2;
    }
    const uint32_t pending = dma.pending;
    if (tick() || report.adc_status != (stopped ? ATS2851_ADC_CHANNEL_STOPPED : ATS2851_ADC_OVERRUN) ||
        report.adc.accepted || dma.copies != 1 || dma.start || dma.pending != pending ||
        dma.fifo & 0x81 || dma.digital & 3) return 196;
    if (tick() || report.adc_status != ATS2851_ADC_STOPPED || report.controller_status != 1 || dma.pending ||
        tick() || report.adc_status != ATS2851_ADC_CAPTURE_GAP || dma.copies != 1) return 196;

    /* Account for the gap and exercise the arm retry with no general service poll. */
    struct timer0 timer = {.mask = TIMER0_NEIGHBOR_IRQ};
    struct timer1 clock = {.control = 0x24, .reload = UINT32_MAX, .counter = 100000};
    const struct ats2851_irq_io alarm_io = {&timer, timer0_read, timer0_write};
    const struct ats2851_reference_timer1_v1 *clock_api = ats2851_reference_timer1_api();
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    struct ats2851_loader_runtime loader = capture_instance.runtime;
    loader.clock_context = &clock;
    loader.alarm_io = &alarm_io;
    loader.service_poll_ms = 0;
    dma.allow_arm = 0;
    const uint32_t arms = dma.arm_calls;
    struct ats2851_loader_observation observed;
    if (module->gap(module_state, capture.generation, 256) || irq->init(loader.alarm_state) ||
        clock_api->init(loader.clock_state, &clock, timer1_read, TIMER0_HZ, now) ||
        ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.adc_status != ATS2851_REFERENCE_ADC_ARM_WAIT || dma.arm_calls != arms + 1 || dma.start ||
        observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer.reload != 2 * (TIMER0_HZ / 1000))
        return 10;

    dma.allow_arm = 1;
    clock.counter -= timer.reload;
    timer.control = 3;
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_WAIT || observed.now_ms != now + 2 ||
        observed.tick.adc_status != ATS2851_REFERENCE_ADC_ARMED || dma.arm_calls != arms + 2 || !dma.start)
        return 24;
    now = observed.now_ms;
    if (adc->request_stop(binding.adc, binding.adc_io) || tick() || report.adc_status != ATS2851_ADC_STOPPED ||
        irq->cancel_timer0(loader.alarm_state, &alarm_io)) return 21;
    binding = saved;
    return 0;
}

static int crossed_suspend_test(const struct ats2851_module_v1 *module, const struct ats2851_module_uart_v1 *uart)
{
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0])) return 250;

    const uint8_t pause[] = {0xaa, 0, 3, 5, 0x15, 0, 0xe3};
    uart_next = pause;
    uart_end = pause + sizeof pause;
    return_credits = 1;
    local_stream_signal = media_suspend_replies = last_command = 0;
    for (unsigned pass = 0; pass < 4 && !local_stream_signal; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 251;
    }
    if (uart_next != uart_end || local_stream_signal != 9) return 251;

    const uint8_t suspend[] = {1, 0x20, 7, 0, 3, 0, 0x41, 0, 0x60, 9, 4};
    const uint8_t reject[] = {1, 0x20, 8, 0, 4, 0, 0x41, 0,
                              local_stream_header | 3, 9, local_stream_seid, 0x31};
    struct ats2851_capture_info capture;
    if (rx->enqueue(inbox, suspend, sizeof suspend, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        media_suspend_replies != 1 || module->capture(module_state, &capture)) return 252;
    if (rx->enqueue(inbox, reject, sizeof reject, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error || last_command) return 253;

    const uint8_t play[] = {0xaa, 0, 3, 5, 0x14, 0, 0xe4};
    uart_next = play;
    uart_end = play + sizeof play;
    local_stream_signal = 0;
    for (unsigned pass = 0; pass < 4 && !local_stream_signal; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 254;
    }
    if (uart_next != uart_end || local_stream_signal != 7) return 254;
    const uint8_t started[] = {1, 0x20, 6, 0, 2, 0, 0x41, 0, local_stream_header | 2, 7};
    if (rx->enqueue(inbox, started, sizeof started, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        module->capture(module_state, &capture) != 1) return 255;
    return 0;
}

static int start_after_media_open_test(const struct ats2851_module_v1 *module,
                                       const struct ats2851_module_uart_v1 *uart)
{
    /* Stop the recorded exchange at the final L2CAP configuration reply
     * on media CID 0x0043. No AVDTP Start has been sent yet. */
    const unsigned turns = sizeof trace / sizeof trace[0];
    unsigned at;
    for (at = 0; at < turns; ++at) {
        const uint8_t *bytes = trace_bytes + trace[at].offset;
        if (trace[at].kind == ATS2851_HCI_ACL && trace[at].count == 18 &&
            bytes[8] == 5 && bytes[9] == 9 && bytes[12] == 0x43) break;
    }
    uart_capture_tx = return_credits = hold_media = 0;
    if (at == turns || rx->reset(inbox) || uart->init(uart_state, 1) ||
        module->init(module_state, SAMPLE_RATE, &seed) || !replay_trace(at)) return 200;

    const uint8_t play[] = {0xaa, 0, 3, 5, 0x14, 0, 0xe4};
    uart_next = play;
    uart_end = play + sizeof play;
    return_credits = 1;
    local_stream_signal = media_start_replies = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        uart_next != uart_end || local_stream_signal) return 201;

    /* Deliver the completing configuration and a peer Start in one burst. */
    const uint8_t start[] = {1, 0x20, 7, 0, 3, 0, 0x41, 0, 0x60, 7, 4};
    struct ats2851_capture_info capture;
    if (rx->enqueue(inbox, trace_bytes + trace[at].offset, trace[at].count, ATS2851_HCI_ACL) ||
        rx->enqueue(inbox, start, sizeof start, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        media_start_replies != 1 || local_stream_signal || module->capture(module_state, &capture) != 1)
        return 202;
    return 0;
}

static int peer_stream_release_test(const struct ats2851_module_v1 *module,
                                    const struct ats2851_module_uart_v1 *uart, uint8_t signal)
{
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0]) || !queue_media(module)) return 37;

    const uint8_t release[] = {1, 0x20, 7, 0, 3, 0, 0x41, 0, 0x60, signal, 4};
    const uint32_t prior_media = media_packets;
    hold_release_reply = 1;
    hold_media = refused_release_replies = release_replies = media_disconnect_requests = last_command = 0;
    struct ats2851_capture_info capture;
    if (rx->enqueue(inbox, release, sizeof release, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        !refused_release_replies || release_replies || media_disconnect_requests || last_command ||
        media_packets != prior_media || module->capture(module_state, &capture)) return 103;

    hold_release_reply = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        release_replies != 1 || media_disconnect_requests || last_command || media_packets != prior_media)
        return 108;

    /* Occupy the ACL control slot before the media channel disconnects. */
    const uint8_t echo[] = {1, 0x20, 9, 0, 5, 0, 1, 0, 8, 0x61, 1, 0, 0xa5};
    const uint32_t prior_echo = echo_replies;
    hold_echo_reply = 1;
    refused_echo_replies = return_credits = 0;
    if (rx->enqueue(inbox, echo, sizeof echo, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        !refused_echo_replies || last_command || echo_replies != prior_echo) return 134;

    const uint8_t disconnect[] = {1, 0x20, 12, 0, 8, 0, 1, 0, 6, 0x55, 4, 0, 0x43, 0, 0x42, 0};
    const uint32_t prior_replies = media_close_replies;
    if (rx->enqueue(inbox, disconnect, sizeof disconnect, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        media_close_replies != prior_replies || last_command) return 135;
    hold_echo_reply = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        echo_replies != prior_echo + 1 || media_close_replies != prior_replies + 1 ||
        media_disconnect_requests || media_packets != prior_media || last_command)
        return 135;

    /* The controller must complete both ACL packets before HCI Disconnect. */
    const uint8_t completed[] = {0x13, 5, 1, 1, 0, 1, 0};
    for (unsigned done = 1; done <= 2; ++done) {
        if (rx->enqueue(inbox, completed, sizeof completed, ATS2851_HCI_EVENT) ||
            ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error ||
            last_command != (done == 2 ? 0x0406 : 0)) return 141;
    }
    return 0;
}

static int signaling_disconnect_timeout_test(const struct ats2851_module_v1 *module,
                                              const struct ats2851_module_uart_v1 *uart)
{
    uart_capture_tx = return_credits = hold_media = 0;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed) ||
        !replay_trace(sizeof trace / sizeof trace[0])) return 156;
    last_command = refused_signaling_disconnect_replies = 0;
    const uint8_t disconnect[] = {1, 0x20, 12, 0, 8, 0, 1, 0, 6, 0x54, 4, 0, 0x41, 0, 0x40, 0};
    if (rx->enqueue(inbox, disconnect, sizeof disconnect, ATS2851_HCI_ACL) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        !refused_signaling_disconnect_replies || last_command) return 156;
    const uint32_t attempts = refused_signaling_disconnect_replies;
    uint64_t deadline;
    if (ats2851_reference_runtime_next_deadline(module_state, &deadline) != 1 || deadline != now + 100)
        return 171;
    now = deadline - 1;
    if (ats2851_reference_runtime_tick(&binding, now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error ||
        refused_signaling_disconnect_replies <= attempts || last_command) return 171;
    if (ats2851_reference_runtime_tick(&binding, deadline, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error || last_command != 0x0406)
        return 189;
    now = deadline;
    return 0;
}

static int diagnostic_credit_wakeup_test(void)
{
    static const uint8_t grant[] = {0x0e, 3, 1, 0, 0};
    const struct ats2851_reference_hci_probe_report completed = {.hci = {.version = 1, .completed = 4}};
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    const uint64_t start = now + 1;

    if (ats2851_reference_hci_bind_host(inbox, ATS2851_HCI_HOST_DETACH)) return 104;
    for (unsigned mode = 0; mode < 3; ++mode) {
        struct timer0 timer = {.mask = TIMER0_NEIGHBOR_IRQ};
        struct timer1 clock = {.control = 0x24, .reload = 0xffffffff, .counter = 20000};
        const struct ats2851_irq_io timer_io = {&timer, timer0_read, timer0_write};
        struct ats2851_loader_startup config = startup_config(timed_arena, sizeof timed_arena, &timer_io, &clock);
        config.now_ms = start;
        config.clock_hz = config.alarm_hz = 1000;
        struct ats2851_loader_instance instance;
        if (ats2851_loader_runtime_start(&config, &instance) ||
            ats2851_reference_hci_handoff(instance.binding.module, &completed) ||
            ats2851_reference_hci_bind_host((void *)instance.binding.inbox, ATS2851_HCI_HOST_ATTACH))
            return 105;

        struct idle_board board = {0};
        const struct ats2851_loader_idle_io idle = {&board, idle_lock, idle_unlock, idle_pending, idle_wait};
        struct ats2851_loader_observation observed;
        return_credits = last_command = 0;
        if (ats2851_loader_runtime_turn(&instance.runtime, &observed) != ATS2851_LOADER_WAIT ||
            observed.now_ms != start || observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
            observed.tick.uart_status || observed.tick.uart.sent || last_command || timer.reload != 1000 ||
            ats2851_loader_runtime_wait(&instance.runtime, &observed, &idle) != ATS2851_LOADER_WAIT ||
            board.wait_calls != 1 || board.locked)
            return 106;

        if (mode == 1) {
            clock.counter -= 137;
            if (ats2851_loader_runtime_turn(&instance.runtime, &observed) != ATS2851_LOADER_WAIT ||
                observed.now_ms != start + 137 || last_command || timer.reload != 863)
                return 107;
            board.publish_before_lock = grant;
            board.publish_bytes = sizeof grant;
            if (ats2851_loader_runtime_wait(&instance.runtime, &observed, &idle) != ATS2851_LOADER_AGAIN ||
                board.wait_calls != 1 || board.locked || last_command ||
                ats2851_loader_runtime_turn(&instance.runtime, &observed) != ATS2851_LOADER_AGAIN ||
                observed.tick.controller.inbound_packets != 1 || last_command != 0x0c03 ||
                irq->cancel_timer0(instance.runtime.alarm_state, &timer_io))
                return 108;
        } else {
            if (mode == 2) {
                clock.counter -= 800;
                hold_reset = 1;
                ats2851_reference_hci_host_received(grant, sizeof grant, ATS2851_HCI_EVENT);
                const int32_t action = ats2851_loader_runtime_turn(&instance.runtime, &observed);
                hold_reset = 0;
                if (action != ATS2851_LOADER_WAIT || observed.now_ms != start + 800 ||
                    observed.tick.controller.inbound_packets != 1 || last_command != 0x0c03 ||
                    observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED || timer.reload != 200)
                    return 107;
                last_command = 0;
            }
            clock.counter -= timer.reload;
            timer.control = 3;
            if (ats2851_loader_runtime_turn(&instance.runtime, &observed) != ATS2851_LOADER_RECOVER_CONTROLLER ||
                observed.now_ms != start + 1000 || observed.tick.controller_status != ATS2851_HCI_RX_RESET_REQUIRED ||
                observed.alarm_status || observed.tick.uart.sent || last_command)
                return 109;
        }
        if (timer.control || timer.mask != TIMER0_NEIGHBOR_IRQ || callback_error ||
            ats2851_reference_hci_bind_host((void *)instance.binding.inbox, ATS2851_HCI_HOST_DETACH))
            return 110;
    }
    return ats2851_reference_hci_bind_host(inbox, ATS2851_HCI_HOST_ATTACH) ? 111 : 0;
}

static int quiet_startup_deadline_test(const struct ats2851_module_v1 *module,
                                       const struct ats2851_module_uart_v1 *uart)
{
    struct timer0 timer = {.mask = TIMER0_NEIGHBOR_IRQ};
    struct timer1 clock = {.control = 0x24, .reload = 0xffffffff, .counter = 17};
    struct ats2851_timer_sample sample;
    const struct ats2851_irq_io timer_io = {&timer, timer0_read, timer0_write};
    const struct ats2851_irq_v1 *irq = ats2851_probe_irq_api();
    const struct ats2851_reference_timer1_v1 *clock_api = ats2851_reference_timer1_api();
    struct ats2851_loader_startup config = startup_config(timed_arena, sizeof timed_arena, &timer_io, &clock);
    config.now_ms = now + 1;
    struct ats2851_loader_instance instance;
    if (ats2851_loader_runtime_start(&config, &instance) || instance.runtime.capture ||
        instance.binding.adc || instance.binding.adc_io || instance.binding.adc_copy ||
        instance.layout.runtime.adc.bytes || instance.layout.runtime.dma.bytes ||
        instance.layout.runtime.module.bytes != module->state_bytes ||
        instance.layout.runtime.inbox.bytes != rx->state_bytes ||
        instance.layout.runtime.uart.bytes != uart->state_bytes) return 133;
    void *alarm_state = instance.runtime.alarm_state;
    void *clock_state = instance.runtime.clock_state;
    void *clocked_module = instance.binding.module;
    const struct ats2851_reference_runtime_binding clocked_binding = instance.binding;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != now + 1 || sample.counter != clock.counter) return 124;
    now = sample.now_ms;
    return_credits = hold_media = 0;
    uint64_t deadline = 42;
    if (ats2851_reference_runtime_next_deadline(0, &deadline) != -1 ||
        ats2851_reference_runtime_next_deadline(clocked_module, 0) != -1 ||
        ats2851_reference_runtime_next_deadline(clocked_module, &deadline) || deadline != 42) return 104;
    if (ats2851_reference_runtime_arm_timer0(clocked_module, alarm_state, &timer_io, now, 0, 3) !=
            ATS2851_IRQ_INVALID ||
        ats2851_reference_runtime_arm_timer0(clocked_module, alarm_state, &timer_io, now, TIMER0_HZ, 3) !=
            ATS2851_REFERENCE_WAKE_IDLE || timer.mask != TIMER0_NEIGHBOR_IRQ || timer.control) return 109;
    last_command = 0;
    if (ats2851_reference_runtime_tick(&clocked_binding, now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0c03 ||
        ats2851_reference_runtime_next_deadline(clocked_module, &deadline) != 1 ||
        deadline != now + 1000) return 105;
    if (ats2851_reference_runtime_arm_timer0(clocked_module, alarm_state, &timer_io, now, TIMER0_HZ, 3) !=
            ATS2851_REFERENCE_WAKE_ARMED || timer.reload != 0xffffff || timer.control != 0x22 ||
        timer.mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ) || irq->take_timer0(alarm_state, &timer_io)) return 110;

    /* The first bounded alarm fires with 301 whole milliseconds remaining. */
    clock.counter -= timer.reload;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != now + 699 || sample.counter <= 17) return 125;
    now = sample.now_ms;
    timer.control = 3;
    timer.hold_mask = 1;
    if (irq->take_timer0(alarm_state, &timer_io) != ATS2851_IRQ_WRITE_TIMEOUT || timer.control ||
        timer.mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ)) return 140;
    timer.hold_mask = 0;
    if (irq->take_timer0(alarm_state, &timer_io) != 1 || irq->take_timer0(alarm_state, &timer_io) ||
        timer.control || timer.mask != TIMER0_NEIGHBOR_IRQ) return 111;
    if (ats2851_reference_runtime_tick(&clocked_binding, now, 1, &report) ||
        report.controller_status || report.uart_status) return 112;
    if (ats2851_reference_runtime_arm_clocked_wakeup_bounded(
            &clocked_binding, clock_state, alarm_state, &timer_io, TIMER0_HZ, 3, 2, 500) !=
            ATS2851_REFERENCE_WAKE_ARMED || timer.reload != 301 * (TIMER0_HZ / 1000) ||
        timer.mask != (TIMER0_IRQ | TIMER0_NEIGHBOR_IRQ)) return 113;

    clock.counter -= timer.reload - TIMER0_HZ / 1000;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != deadline - 1) return 126;
    now = sample.now_ms;
    if (ats2851_reference_runtime_tick(&clocked_binding, now, 1, &report) ||
        report.controller_status || report.uart_status) return 106;
    clock.counter -= TIMER0_HZ / 1000;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != deadline) return 127;
    now = sample.now_ms;
    timer.control = 3;
    if (irq->take_timer0(alarm_state, &timer_io) != 1 ||
        ats2851_reference_runtime_arm_timer0(clocked_module, alarm_state, &timer_io, now, TIMER0_HZ, 3) !=
            ATS2851_REFERENCE_WAKE_DUE || timer.control || timer.mask != TIMER0_NEIGHBOR_IRQ || callback_error)
        return 114;
    if (ats2851_reference_runtime_tick(&clocked_binding, now, 1, &report) ||
        report.controller_status >= 0 ||
        ats2851_reference_runtime_next_deadline(clocked_module, &deadline) || deadline != now) return 107;
    if (ats2851_reference_runtime_arm_timer0(clocked_module, alarm_state, &timer_io, now, TIMER0_HZ, 3) !=
        ATS2851_REFERENCE_WAKE_IDLE) return 115;
    /* Use a simulated slow Timer0 so the half-period wait fits one reload. */
    if (ats2851_reference_runtime_arm_clocked_wakeup_bounded(
            &clocked_binding, clock_state, alarm_state, &timer_io, 1000, 3, 2, UINT32_MAX) !=
            ATS2851_REFERENCE_WAKE_ARMED || timer.reload != 89478 || irq->cancel_timer0(alarm_state, &timer_io))
        return 168;
    /* There is no controller deadline now. Keep sampling through a full Timer1 period. */
    const uint64_t idle_start = now;
    const unsigned periods = 260;
    const uint32_t reload = 0xffffff;
    const uint64_t elapsed_ticks = (uint64_t)periods * reload;
    for (unsigned i = 0; i < periods; ++i) {
        if (ats2851_reference_runtime_arm_clocked_wakeup(
                &clocked_binding, clock_state, alarm_state, &timer_io, TIMER0_HZ, 3, 2) !=
                ATS2851_REFERENCE_WAKE_ARMED || timer.reload != reload) return 136;
        clock.counter -= timer.reload;
        timer.control = 3;
        if (irq->take_timer0(alarm_state, &timer_io) != 1 ||
            clock_api->sample(clock_state, &clock, timer1_read, &sample)) return 137;
    }
    if (elapsed_ticks <= 0xffffffff || sample.now_ms != idle_start + elapsed_ticks / (TIMER0_HZ / 1000))
        return 138;
    now = sample.now_ms;
    clock.gated = 1;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) !=
            ATS2851_TIMER_NOT_CONFIGURED || sample.now_ms != now || sample.counter != clock.counter ||
        callback_error) return 128;
    if (ats2851_reference_runtime_arm_clocked_wakeup(
            &clocked_binding, clock_state, alarm_state, &timer_io, TIMER0_HZ, 3, 2) !=
            ATS2851_REFERENCE_WAKE_CLOCK_UNAVAILABLE || timer.control || timer.mask != TIMER0_NEIGHBOR_IRQ)
        return 139;
    clock.gated = 0;
    const uint32_t prior_reads = clock.reads;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) !=
            ATS2851_TIMER_NOT_CONFIGURED || clock.reads != prior_reads) return 129;
    if (clock_api->init(clock_state, &clock, timer1_read, 32768, now)) return 130;
    clock.counter -= 32;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != now) return 131;
    --clock.counter;
    if (clock_api->sample(clock_state, &clock, timer1_read, &sample) ||
        sample.now_ms != now + 1 || callback_error) return 132;
    return 0;
}

static int factory_startup_test(const struct ats2851_module_v1 *module, const struct ats2851_module_uart_v1 *uart)
{
    /* See docs/hw/bluetooth.md §4.1 for the factory startup transcript. */
    const uint8_t probe[] = {0xaa, 0, 2, 6, 0, 0xf8};
    const uint8_t commands[] = {
        0xaa, 0, 2, 6, 2, 0xf6,         /* Model. */
        0xaa, 0, 1, 0x2c, 0xd3,         /* Read settings. */
        0xaa, 0, 3, 0x30, 1, 1, 0xcb,   /* Startup command. */
        0xaa, 0, 2, 0x2a, 0xff, 0xd5,   /* Empty paired list. */
    };
    const uint8_t expected[] = {
        0xaa, 0, 1, 0x23, 0xdc,
        0xaa, 0, 2, 0, 6, 0xf8,         /* Deferred probe acknowledgment. */
        0xaa, 0, 2, 0, 6, 0xf8,
        0xaa, 0, 9, 6, 'A', 'T', 'S', '2', '8', '5', '1', 0, 0x39,
        0xaa, 0, 2, 0, 0x2c, 0xd2,
        0xaa, 0, 3, 0x2c, 6, 7, 0xc4,
        0xaa, 0, 2, 0, 0x30, 0xce,
        0xaa, 0, 2, 0, 0x2a, 0xd4,
    };
    uart_capture_tx = 1;
    return_credits = hold_media = reply_to_ready = player_busy = uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    if (rx->reset(inbox) || uart->init(uart_state, 1) || module->init(module_state, SAMPLE_RATE, &seed))
        return 48;
    uart_next = probe;
    uart_end = probe + sizeof probe;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) || report.uart_status ||
        report.uart.received || uart_tx_count) return 49;
    if (!replay_trace(STARTUP_TURNS) || uart_tx_count != READY_BYTES + sizeof probe) return 50;

    uart_next = commands;
    uart_end = commands + sizeof commands;
    for (unsigned pass = 0; pass < 12; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status) return 51;
    }
    if (uart_tx_count != sizeof expected || callback_error) return 52;
    for (unsigned i = 0; i < sizeof expected; ++i) {
        if (uart_tx[i] != expected[i]) return 53;
    }
    return 0;
}

static int extended_inquiry_names_test(void)
{
    const uint8_t inquiry[] = {0xaa, 0, 4, 0, 0x0f, 0x0c, 3, 0xde};
    const uint8_t status[] = {0x0f, 4, 0, 1, 1, 4};
    const uint8_t done[] = {1, 1, 0};
    const uint8_t nameless[] = {0x22, 15, 1, 7, 8, 9, 10, 11, 12, 1, 0, 0x24, 4, 0x14, 0x34, 0x12, 0xc4};
    const uint8_t lookup[] = {0xaa, 0, 7, 2, 1, 2, 3, 4, 5, 6, 0xe2};
    const uint8_t lookup_failed[] = {0x0f, 4, 4, 1, 0x19, 4};
    const uint8_t expected[] = {
        0xaa, 0, 2, 0, 0, 0xfe,
        0xaa, 0, 0x0b, 3, 1, 2, 3, 4, 5, 6, 0, 0x24, 4, 0x14, 0xa1,
        0xaa, 0, 0x0f, 3, 7, 8, 9, 10, 11, 12, 0, 0x24, 4, 0x14, 'D', 'e', 's', 'k', 0xf2,
        0xaa, 0, 1, 4, 0xfb,
        0xaa, 0, 2, 0, 2, 0xfc,
        0xaa, 0, 9, 5, 1, 2, 3, 4, 5, 6, 'S', 'p', 0x1a,
    };
    const uint8_t next_scan[] = {
        0xaa, 0, 2, 0, 0, 0xfe,
        0xaa, 0, 0x0b, 3, 7, 8, 9, 10, 11, 12, 0, 0x24, 4, 0x14, 0x7d,
        0xaa, 0, 1, 4, 0xfb,
    };
    uint8_t result[257] = {0x2f, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14,
                           0x34, 0x12, 0xc4, 3, 8, 'S', 'p'};
    uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = inquiry;
    uart_end = inquiry + sizeof inquiry;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0401) return 70;
    if (rx->enqueue(inbox, status, sizeof status, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, result, sizeof result, ATS2851_HCI_EVENT)) return 71;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 72;
    for (unsigned i = 3; i < 9; ++i) result[i] += 6;
    result[17] = 5;
    result[18] = 9;
    result[19] = 'D';
    result[20] = 'e';
    result[21] = 's';
    result[22] = 'k';
    if (rx->enqueue(inbox, result, sizeof result, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, nameless, sizeof nameless, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, done, sizeof done, ATS2851_HCI_EVENT)) return 71;
    for (unsigned pass = 0; pass < 5; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 72;
    }
    /* The shortened result occupies a 15-byte UART frame with no name. */
    if (uart_tx[8] != 0x0b) return 73;
    /* The nameless repeat for the named peer must not reach the player. */
    if (uart_tx_count != 45 || uart_tx[43] != 4) return 78;
    uart_next = lookup;
    uart_end = lookup + sizeof lookup;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0419) return 74;
    if (rx->enqueue(inbox, lookup_failed, sizeof lookup_failed, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 75;
    if (uart_tx_count != sizeof expected) return 76;
    for (unsigned i = 0; i < sizeof expected; ++i) {
        if (uart_tx[i] != expected[i]) return 77;
    }

    uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = inquiry;
    uart_end = inquiry + sizeof inquiry;
    last_command = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0401) return 79;
    if (rx->enqueue(inbox, status, sizeof status, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, nameless, sizeof nameless, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, done, sizeof done, ATS2851_HCI_EVENT)) return 80;
    for (unsigned pass = 0; pass < 3; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 81;
    }
    if (uart_tx_count != sizeof next_scan) return 82;
    for (unsigned i = 0; i < sizeof next_scan; ++i) {
        if (uart_tx[i] != next_scan[i]) return 83;
    }
    return 0;
}

static int remote_names_test(void)
{
    const uint8_t commands[] = {
        0xaa, 0, 7, 2, 1, 2, 3, 4, 5, 6, 0xe2,
        0xaa, 0, 7, 2, 7, 8, 9, 10, 11, 12, 0xbe,
    };
    const uint8_t expected[] = {
        0xaa, 0, 2, 0, 2, 0xfc,
        0xaa, 0, 2, 0, 2, 0xfc,
        0xaa, 0, 8, 5, 1, 2, 3, 4, 5, 6, 'A', 0x9d,
        0xaa, 0, 8, 5, 7, 8, 9, 10, 11, 12, 'B', 0x78,
    };
    const uint8_t accepted[] = {0x0f, 4, 0, 1, 0x19, 4};
    uint8_t name[257] = {7, 255, 0, 1, 2, 3, 4, 5, 6, 'A'};
    uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = commands;
    uart_end = commands + sizeof commands;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error || last_command != 0x0419)
        return 63;
    for (unsigned pass = 0; pass < 3; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 63;
    }
    if (uart_tx_count != 12) return 64;
    for (unsigned peer = 0; peer < 2; ++peer) {
        if (rx->enqueue(inbox, accepted, sizeof accepted, ATS2851_HCI_EVENT) ||
            ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status) return 65;
        last_command = 0;
        now += 3000;
        if (rx->enqueue(inbox, name, sizeof name, ATS2851_HCI_EVENT) ||
            ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 66;
        if (last_command != (peer == 0 ? 0x0419 : 0)) return 67;
        for (unsigned i = 3; i < 9; ++i) name[i] += 6;
        name[9] = 'B';
    }
    if (uart_tx_count != sizeof expected) return 68;
    for (unsigned i = 0; i < sizeof expected; ++i) {
        if (uart_tx[i] != expected[i]) return 69;
    }
    return 0;
}

static int inquiry_burst_test(void)
{
    const uint8_t inquiry[] = {0xaa, 0, 4, 0, 0x0f, 0x0c, 3, 0xde};
    const uint8_t status[] = {0x0f, 4, 0, 1, 1, 4};
    const uint8_t done[] = {1, 1, 0};
    const uint8_t named[257] = {0x2f, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14,
                                0x34, 0x12, 0xc4, 5, 9, 'D', 'e', 's', 'k'};
    const uint8_t peer[] = {1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14, 0x34, 0x12, 0xc4};
    const uint8_t expected[] = {
        0xaa, 0, 2, 0, 0, 0xfe,
        0xaa, 0, 0x0f, 3, 1, 2, 3, 4, 5, 6, 0, 0x24, 4, 0x14, 'D', 'e', 's', 'k', 0x16,
        0xaa, 0, 0x0b, 3, 7, 8, 9, 10, 11, 12, 0, 0x24, 4, 0x14, 0x7d,
        0xaa, 0, 1, 4, 0xfb,
    };
    uint8_t burst[3 + 18 * sizeof peer] = {0x22, 18 * sizeof peer + 1, 18};
    for (unsigned i = 0; i < 18; ++i) {
        for (unsigned j = 0; j < sizeof peer; ++j) {
            burst[3 + i * sizeof peer + j] = peer[j] + (i == 17 && j < 6 ? 6 : 0);
        }
    }
    uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = inquiry;
    uart_end = inquiry + sizeof inquiry;
    last_command = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0401) return 89;
    if (rx->enqueue(inbox, status, sizeof status, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, burst, sizeof burst, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, named, sizeof named, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || callback_error) return 90;
    if (rx->enqueue(inbox, done, sizeof done, ATS2851_HCI_EVENT)) return 91;
    for (unsigned pass = 0; pass < 6; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || callback_error) return 92;
    }
    if (uart_tx_count != sizeof expected) return 93;
    for (unsigned i = 0; i < sizeof expected; ++i) {
        if (uart_tx[i] != expected[i]) return 94;
    }
    return 0;
}

/* 2026-11-30. An expired scan deadline could spin the foreground while
 * the player held the UART busy and the profile reply queue was full. */
static int regress_blocked_uart_does_not_spin_the_loader(void)
{
    const uint8_t inquiry[] = {0xaa, 0, 4, 0, 0x0f, 0x0c, 3, 0xde};
    const uint8_t accepted[] = {0x0f, 4, 0, 1, 1, 4};
    const uint8_t done[] = {1, 1, 0};
    uint8_t named[257] = {0x2f, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14,
                          0x34, 0x12, 0xc4, 34, 9};
    for (unsigned i = 19; i < 52; ++i) named[i] = 'A';
    uart_capture_tx = 0;
    player_busy = 1;
    uart_next = inquiry;
    uart_end = inquiry + sizeof inquiry;
    last_command = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0401 ||
        rx->enqueue(inbox, accepted, sizeof accepted, ATS2851_HCI_EVENT)) return 53;
    for (unsigned peer = 0; peer < 8; ++peer, ++named[3]) {
        if (rx->enqueue(inbox, named, sizeof named, ATS2851_HCI_EVENT) ||
            ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || report.uart.sent) return 53;
    }
    if (rx->enqueue(inbox, done, sizeof done, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) || report.controller_status ||
        report.uart_status || report.uart.sent) return 53;

    uint64_t deadline;
    if (ats2851_reference_runtime_next_deadline(module_state, &deadline) != 1 || deadline <= now) return 54;
    struct ats2851_loader_runtime loader = capture_instance.runtime;
    const struct ats2851_reference_runtime_binding scan = {
        .module = binding.module, .inbox = binding.inbox, .worker = binding.worker,
        .uart = binding.uart, .uart_io = binding.uart_io,
    };
    loader.binding = &scan;
    loader.capture = 0;
    const struct ats2851_reference_timer1_v1 *clock = ats2851_reference_timer1_api();
    if (clock->init(loader.clock_state, loader.clock_context, loader.clock_read, loader.alarm_hz, deadline))
        return 54;
    struct timer0 *timer = loader.alarm_io->context;
    struct timer1 *counter = loader.clock_context;
    struct ats2851_loader_observation observed;
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_WAIT ||
        observed.now_ms != deadline || observed.alarm_status != ATS2851_REFERENCE_WAKE_ARMED ||
        timer->reload != SERVICE_POLL_MS * (TIMER0_HZ / 1000) ||
        observed.tick.uart_status || observed.tick.uart.sent) return 55;

    /* Timer0 alone wakes the loader after the player releases UART. */
    player_busy = 0;
    counter->counter -= timer->reload;
    timer->control = 3;
    if (ats2851_loader_runtime_turn(&loader, &observed) != ATS2851_LOADER_AGAIN ||
        observed.now_ms != deadline + SERVICE_POLL_MS || observed.tick.uart_status || !observed.tick.uart.sent)
        return 56;
    unsigned sent = observed.tick.uart.sent;
    now = observed.now_ms;
    for (unsigned pass = 0; pass < 12; ++pass) {
        if (ats2851_reference_runtime_tick(&scan, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status) return 56;
        sent += report.uart.sent;
    }
    if (sent != 6 + 8 * 48 + 5 || callback_error ||
        ats2851_reference_runtime_next_deadline(module_state, &deadline)) return 56;
    return 0;
}

static int forget_during_paging_test(void)
{
    const uint8_t lookup[] = {0xaa, 0, 7, 2, 1, 2, 3, 4, 5, 6, 0xe2};
    const uint8_t lookup_status[] = {0x0f, 4, 0, 1, 0x19, 4};
    const uint8_t lookup_cancelled[] = {0x0e, 10, 1, 0x1a, 4, 0, 1, 2, 3, 4, 5, 6};
    const uint8_t lookup_complete[257] = {7, 255, 2, 1, 2, 3, 4, 5, 6};
    const uint8_t connect[] = {0xaa, 0, 7, 3, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0x44};
    const uint8_t forget[] = {0xaa, 0, 7, 0x2b, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0x1c};
    const uint8_t paging[] = {0x0f, 4, 0, 1, 5, 4};
    const uint8_t cancelled[] = {0x0e, 10, 1, 8, 4, 0, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0};
    const uint8_t late_connection[] = {3, 11, 0, 1, 0, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 1, 0};
    const uint8_t disconnect_status[] = {0x0f, 4, 0, 1, 6, 4};
    const uint8_t disconnected[] = {5, 4, 0, 1, 0, 0x13};
    uart_capture_tx = 0;
    uart_next = lookup;
    uart_end = lookup + sizeof lookup;
    last_command = 0;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0419) return 84;
    uart_next = connect;
    uart_end = connect + sizeof connect;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0419) return 85;
    if (rx->enqueue(inbox, lookup_status, sizeof lookup_status, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x041a) return 86;
    if (rx->enqueue(inbox, lookup_cancelled, sizeof lookup_cancelled, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x041a) return 87;
    if (rx->enqueue(inbox, lookup_complete, sizeof lookup_complete, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0405)
        return 54;
    uart_next = forget;
    uart_end = forget + sizeof forget;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0405)
        return 55;
    /* The player retries before the first page has finished closing. */
    uart_next = connect;
    uart_end = connect + sizeof connect;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0405) return 88;
    /* Cancellation waits behind the accepted Create Connection command. */
    now += 900;
    if (rx->enqueue(inbox, paging, sizeof paging, ATS2851_HCI_EVENT)) return 58;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0408)
        return 56;
    if (rx->enqueue(inbox, cancelled, sizeof cancelled, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status) return 59;
    /* Past the stop request's original deadline, within the controller's wait. */
    now += 1300;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status) return 60;
    if (rx->enqueue(inbox, late_connection, sizeof late_connection, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0406)
        return 57;
    if (rx->enqueue(inbox, disconnect_status, sizeof disconnect_status, ATS2851_HCI_EVENT) ||
        rx->enqueue(inbox, disconnected, sizeof disconnected, ATS2851_HCI_EVENT) ||
        ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status) return 61;
    if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
        report.controller_status < 0 || report.uart_status || last_command != 0x0405)
        return 62;
    return 0;
}

static int send_bond_uart(const uint8_t *bytes, uint32_t count)
{
    uart_tx_count = 0;
    uart_slots = sizeof uart_tx;
    uart_next = bytes;
    uart_end = bytes + count;
    for (unsigned pass = 0; pass < 4; ++pass) {
        if (ats2851_reference_runtime_tick(&binding, ++now, 1, &report) ||
            report.controller_status < 0 || report.uart_status || report.uart.wire_errors || callback_error)
            return 0;
    }
    return uart_next == uart_end;
}

static int paired_reply(int have_bond)
{
    const uint8_t command[] = {0xaa, 0, 2, 0x2a, 0xff, 0xd5};
    const uint8_t expected[] = {
        0xaa, 0, 2, 0, 0x2a, 0xd4,
        0xaa, 0, 9, 0x2a, 1, 0, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0x1a,
    };
    uint32_t count = have_bond ? sizeof expected : sizeof command;
    if (!send_bond_uart(command, sizeof command) || uart_tx_count != count) return 0;
    for (uint32_t i = 0; i < count; ++i) {
        if (uart_tx[i] != expected[i]) return 0;
    }
    return 1;
}

struct journal_guard_model {
    uint32_t held, acquired, released;
    int32_t acquire_status, ready_status, release_status;
};

static int32_t journal_acquire(void *context);
static int32_t journal_ready(void *context);
static int32_t journal_release(void *context);

/* 2026-11-30. A failed status read after WREN let the save guard release
 * the flash with the write-enable latch still set. Exercise recovery and
 * retry an uncertain commit before sending UART shutdown completion. */
static int regress_shutdown_bond_save_retries(void)
{
    const uint8_t forget[] = {0xaa, 0, 7, 0x2b, 2, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0x1c};
    const uint8_t shutdown[] = {0xaa, 0, 1, 0x24, 0xdb};
    const uint8_t reset_complete[] = {0x0e, 4, 1, 3, 0x0c, 0};
    const uint8_t shutdown_complete[] = {0xaa, 0, 2, 0x29, 1, 0xd4, 0xaa, 0, 1, 0x24, 0xdb};
    const struct ats2851_bonds_v2 *bonds = runtime_bonds();
    struct timer0 timer = {.mask = TIMER0_NEIGHBOR_IRQ};
    struct timer1 clock = {.control = 0x24, .reload = 0xffffffff, .counter = 31};
    const struct ats2851_irq_io timer_io = {&timer, timer0_read, timer0_write};
    struct ats2851_loader_startup config = startup_config(timed_arena, sizeof timed_arena, &timer_io, &clock);
    config.bond_flash = &bond_read_only.flash;
    config.bond_api = bonds;
    config.flush_bonds_on_shutdown = 1;

    struct ats2851_loader_instance restored = {.bonds_restored = UINT32_MAX};
    const uint32_t initial_mutations = bond_storage.mutations;
    const uint32_t initial_reads = bond_storage.reads;
#ifdef EXTERNAL_BONDS
    const struct ats2851_bonds_v2 *builtin = ats2851_module_bonds_api();
    config.bond_api = 0;
    if (builtin->restore(0, 0) != ATS2851_BOND_EXTERNAL_REQUIRED ||
        builtin->save(0, 0) != ATS2851_BOND_EXTERNAL_REQUIRED ||
        ats2851_loader_runtime_start(&config, &restored) != ATS2851_LOADER_START_BONDS ||
        restored.bonds_restored != UINT32_MAX || bond_storage.reads != initial_reads ||
        bond_storage.mutations != initial_mutations) return 238;
#endif
#ifdef XIP
    struct ats2851_loader_startup misplaced = config;
    misplaced.bond_api = bonds;
    misplaced.bond_image.bytes = (uintptr_t)bonds - misplaced.bond_image.base + sizeof *bonds - 1;
    if (ats2851_loader_runtime_start(&misplaced, &restored) != ATS2851_LOADER_START_ABI ||
        restored.bonds_restored != UINT32_MAX || bond_storage.reads != initial_reads || clock.reads) return 254;

    /* Put the test table in unused mapped bytes after the emitted blob. */
    misplaced.bond_image.bytes = (uintptr_t)journal_window;
    uintptr_t table = misplaced.bond_image.base + misplaced.bond_image.bytes - sizeof *bonds;
    if (table < (uintptr_t)journal_base + (uintptr_t)journal_size) return 254;
    struct ats2851_bonds_v2 *mismatched = (void *)table;
    misplaced.bond_api = mismatched;
    *mismatched = *bonds;
    mismatched->save = ats2851_module_bonds_api()->save;
    if (ats2851_loader_runtime_start(&misplaced, &restored) != ATS2851_LOADER_START_ABI ||
        restored.bonds_restored != UINT32_MAX || bond_storage.reads != initial_reads || clock.reads) return 254;
    *mismatched = *bonds;
    ++mismatched->marker_bytes;
    if (ats2851_loader_runtime_start(&misplaced, &restored) != ATS2851_LOADER_START_ABI ||
        restored.bonds_restored != UINT32_MAX || bond_storage.reads != initial_reads) return 226;
    *mismatched = *bonds;
    mismatched->build_id[0] ^= 1;
    if (ats2851_loader_runtime_start(&misplaced, &restored) != ATS2851_LOADER_START_ABI ||
        restored.bonds_restored != UINT32_MAX || restored.runtime.binding ||
        bond_storage.reads != initial_reads || bond_storage.mutations != initial_mutations) return 239;
#else
    struct ats2851_bonds_v2 misplaced = *bonds;
    config.bond_api = &misplaced;
    if (ats2851_loader_runtime_start(&config, &restored) != ATS2851_LOADER_START_ABI ||
        restored.bonds_restored != UINT32_MAX || bond_storage.reads != initial_reads) return 226;
#endif
    config.bond_api = bonds;
    bond_storage.fail_read = 1;
    if (ats2851_loader_runtime_start(&config, &restored) != ATS2851_LOADER_START_BONDS ||
        restored.bonds_restored != UINT32_MAX || restored.runtime.binding || bond_storage.mutations != initial_mutations)
        return 190;
    bond_storage.fail_read = 0;

    for (unsigned boot = 0; boot < 3; ++boot) {
        config.now_ms = now;
        for (unsigned i = 0; i < sizeof timed_arena; ++i) timed_arena[i] = 0xa5;
        const uint32_t mutations = bond_storage.mutations;
        if (ats2851_loader_runtime_start(&config, &restored) || restored.bonds_restored != 1 ||
            ats2851_module_bonds_pending(restored.binding.module) || bond_storage.mutations != mutations) return 191;
        binding = restored.binding;
        inbox = (void *)(uintptr_t)restored.layout.runtime.inbox.base;
        if (ats2851_reference_hci_bind_host(inbox, 1)) return 192;
        uart_capture_tx = 1;
        return_credits = hold_media = reply_to_ready = player_busy = uart_tx_count = 0;
        uart_slots = sizeof uart_tx;
        uart_next = uart_end = 0;
        if (!replay_trace(STARTUP_TURNS) || uart_tx_count != READY_BYTES) return 193;
        if (!paired_reply(boot < 2)) return 194 + boot;
        if (bonds->save(binding.module, &bond_flash.flash) || bond_storage.mutations != mutations) return 197;
        if (!send_bond_uart(forget, sizeof forget) || !paired_reply(0) ||
            ats2851_module_bonds_pending(binding.module) != (boot < 2)) return 198;
        last_command = 0;
        if (!send_bond_uart(shutdown, sizeof shutdown) || last_command != 0x0c03 ||
            uart_tx_count != 6 || uart_tx[3] != 0 || uart_tx[4] != 0x24) return 242;
        ats2851_reference_hci_host_received(reset_complete, sizeof reset_complete, ATS2851_HCI_EVENT);
        if (!send_bond_uart(shutdown, 0)) return 243;
        if (boot < 2) {
            uint64_t deadline;
            if (uart_tx_count || ats2851_reference_runtime_next_deadline(binding.module, &deadline) != 1 ||
                deadline <= now + 4) return 244;
            clock.counter -= (uint32_t)(now - config.now_ms) * (TIMER0_HZ / 1000);
            struct ats2851_loader_observation observed = {.tick = report};
            struct journal_guard_model board = {0};
            const struct ats2851_loader_bond_guard guard = {&board, journal_acquire, journal_ready, journal_release};
            struct ats2851_loader_bond_save save = {0};
            if (boot == 1) {
                /* Refusing write-disable keeps the latch armed after the status fault. */
                bond_storage.fail_wren_status = bond_storage.deny_wrdi = 1;
                if (ats2851_loader_runtime_save_bonds(&restored.runtime, &observed, 50,
                                                      bonds, &bond_flash.flash, &guard, &save) !=
                        ATS2851_LOADER_BOND_SAVE_GUARD_ERROR ||
                    save.phase != ATS2851_LOADER_BOND_SAVE_WAIT_READY ||
                    save.guard_status != ATS2851_SPI_NOR_WRITE_LATCH || save.journal_status != ATS2851_BOND_FLASH ||
                    !board.held || board.acquired != 1 || board.released || bond_storage.mutations != mutations ||
                    bond_storage.latch != SPI_WEL || ats2851_module_bonds_pending(binding.module) != 1)
                    return 199;

                bond_storage.deny_wrdi = 0;
                if (ats2851_loader_runtime_save_bonds(&restored.runtime, &observed, 50,
                                                      bonds, &bond_flash.flash, &guard, &save) !=
                        ATS2851_LOADER_BOND_SAVE_DONE || save.journal_status != ATS2851_BOND_FLASH ||
                    board.held || board.acquired != 1 || board.released != 1 || bond_storage.mutations != mutations ||
                    bond_storage.latch || ats2851_module_bonds_pending(binding.module) != 1)
                    return 199;
                board = (struct journal_guard_model) {0};
                save = (struct ats2851_loader_bond_save) {0};
            }
            bond_storage.cut_marker = boot == 0;
            bond_storage.fail_marker_transfer = boot == 1;
            if (ats2851_loader_runtime_save_bonds(&restored.runtime, &observed, 50,
                                                  bonds, &bond_flash.flash, &guard, &save) !=
                    ATS2851_LOADER_BOND_SAVE_DONE ||
                save.journal_status != ATS2851_BOND_FLASH || observed.now_ms != now ||
                board.held || board.acquired != 1 || board.released != 1 ||
                bond_storage.mutations != mutations + NOR_COMMIT_OPS ||
                ats2851_module_bonds_pending(binding.module) != 1 ||
                bond_storage.busy_reads || bond_storage.latch)
                return 199;
            bond_storage.cut_marker = bond_storage.fail_marker_transfer = 0;
            if (boot == 1) {
                if (!send_bond_uart(shutdown, 0) || uart_tx_count) return 245;
                clock.counter -= (uint32_t)(now - observed.now_ms) * (TIMER0_HZ / 1000);
                observed.tick = report;
                save = (struct ats2851_loader_bond_save) {0};
                if (ats2851_loader_runtime_save_bonds(&restored.runtime, &observed, 50,
                                                      bonds, &bond_flash.flash, &guard, &save) !=
                        ATS2851_LOADER_BOND_SAVE_DONE || save.journal_status || board.held ||
                    board.acquired != 2 || board.released != 2 || bond_storage.mutations != mutations + NOR_COMMIT_OPS ||
                    ats2851_module_bonds_pending(binding.module)) return 199;
            }
            /* The FIFO stages one of the two completion frames per turn. */
            if (boot == 0) now = deadline - 3;
            if (!send_bond_uart(shutdown, 0)) return 245;
        }
        if (uart_tx_count != sizeof shutdown_complete) return 246;
        for (unsigned i = 0; i < sizeof shutdown_complete; ++i)
            if (uart_tx[i] != shutdown_complete[i]) return 247;
        if (ats2851_reference_hci_bind_host(inbox, 0)) return 192;
    }
    return 0;
}

static int32_t journal_acquire(void *context)
{
    struct journal_guard_model *board = context;
    if (board->held || bond_storage.xip_closed) callback_error = 1;
    if (board->acquire_status) return board->acquire_status;
    board->held = 1;
    ++board->acquired;
    return 0;
}

static int32_t journal_ready(void *context)
{
    const struct journal_guard_model *board = context;
    if (!board->held) callback_error = 1;
    if (board->ready_status) return board->ready_status;
    int32_t status = ats2851_loader_spi_nor_wait_ready(&spi_nor);
    return status == ATS2851_SPI_NOR_BUSY ? 1 : status;
}

static int32_t journal_release(void *context)
{
    struct journal_guard_model *board = context;
    if (!board->held || bond_storage.xip_closed || bond_storage.busy_reads || bond_storage.latch) callback_error = 1;
    if (board->release_status) return board->release_status;
    board->held = 0;
    ++board->released;
    return 0;
}

#ifdef XIP
static int32_t scheduled_save(const struct ats2851_bonds_v2 *bonds, struct ats2851_loader_observation *observed,
                              uint32_t budget_ms, const struct ats2851_loader_bond_guard *guard,
                              struct ats2851_loader_bond_save *save)
{
    return ats2851_loader_runtime_save_bonds(&capture_instance.runtime, observed, budget_ms,
                                             bonds, &bond_flash.flash, guard, save);
}

static int check_ram_journal_guard(const struct ats2851_bonds_v2 *bonds)
{
    struct journal_guard_model board = {.acquire_status = 1};
    const struct ats2851_loader_bond_guard guard = {&board, journal_acquire, journal_ready, journal_release};
    const struct ats2851_loader_bond_guard another_guard = guard;
    const struct ats2851_bond_flash another_flash = bond_flash.flash;
    const struct ats2851_bonds_v2 *mapped_bonds = ats2851_module_bonds_api();
    struct ats2851_loader_bond_save save = {0};
    struct ats2851_loader_observation observed;
    if (ats2851_loader_runtime_turn(&capture_instance.runtime, &observed) != ATS2851_LOADER_WAIT) return 232;
    if (scheduled_save(bonds, &observed, 1000, &guard, &save) != ATS2851_LOADER_BOND_SAVE_DEFERRED ||
        save.phase != ATS2851_LOADER_BOND_SAVE_BEGIN || board.acquired || bond_storage.mutations) return 233;

    ats2851_reference_hci_host_received(ignored_hci_event, sizeof ignored_hci_event, ATS2851_HCI_EVENT);
    if (scheduled_save(bonds, &observed, 100, &guard, &save) != ATS2851_LOADER_BOND_SAVE_DEFERRED ||
        board.acquired || bond_storage.mutations || ats2851_module_hci_rx_pending(inbox) != 1) return 234;
    if (ats2851_loader_runtime_turn(&capture_instance.runtime, &observed) != ATS2851_LOADER_WAIT ||
        observed.tick.controller.inbound_packets != 1) return 235;

    const struct ats2851_bonds_v2 unselected = *bonds;
    const uint32_t checked_reads = bond_storage.reads;
    if (scheduled_save(&unselected, &observed, 100, &guard, &save) != ATS2851_LOADER_BOND_SAVE_INVALID ||
        save.phase != ATS2851_LOADER_BOND_SAVE_BEGIN || save.guard_status || board.held ||
        board.acquired || bond_storage.reads != checked_reads || bond_storage.mutations) return 240;
#ifdef EXTERNAL_BONDS
    if (scheduled_save(ats2851_module_bonds_api(), &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_INVALID ||
        save.phase != ATS2851_LOADER_BOND_SAVE_BEGIN || save.guard_status || board.held ||
        board.acquired || bond_storage.reads != checked_reads || bond_storage.mutations) return 241;
#endif

    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_PENDING || save.phase != ATS2851_LOADER_BOND_SAVE_BEGIN ||
        save.guard_status != 1 || board.held || bond_storage.mutations) return 225;

    board.acquire_status = 0;
    bond_storage.busy_duration = 2 * SPI_POLLS + 1;
    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_PENDING || save.phase != ATS2851_LOADER_BOND_SAVE_WAIT_READY ||
        save.journal_status != ATS2851_BOND_FLASH || save.guard_status != 1 || !board.held ||
        board.released || !bond_storage.xip_closed || bond_storage.mutations != 1) return 227;

    if (scheduled_save(&unselected, &observed, 100, &guard, &save) != ATS2851_LOADER_BOND_SAVE_INVALID ||
        save.phase != ATS2851_LOADER_BOND_SAVE_WAIT_READY || !board.held ||
        board.released || !bond_storage.xip_closed || bond_storage.mutations != 1) return 255;

    /* 2026-11-30. An in-progress save accepted a replacement guard or
     * journal binding. Reject mismatches before a callback or flash fetch. */
    const uint32_t busy_reads = bond_storage.busy_reads;
    if (scheduled_save(bonds, &observed, 100, &another_guard, &save) != ATS2851_LOADER_BOND_SAVE_INVALID ||
        ats2851_loader_bond_save_step(bonds, module_state, &another_flash, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_INVALID ||
        ats2851_loader_bond_save_step(bonds, timed_arena, &bond_flash.flash, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_INVALID ||
        ats2851_loader_bond_save_step(mapped_bonds, module_state, &bond_flash.flash, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_INVALID ||
        save.phase != ATS2851_LOADER_BOND_SAVE_WAIT_READY || save.guard_status != 1 ||
        !board.held || board.released || !bond_storage.xip_closed || bond_storage.busy_reads != busy_reads)
        return 255;

    board.ready_status = ATS2851_SPI_NOR_TRANSFER;
    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_GUARD_ERROR || save.phase != ATS2851_LOADER_BOND_SAVE_WAIT_READY ||
        save.guard_status != ATS2851_SPI_NOR_TRANSFER || !board.held || board.released ||
        !bond_storage.xip_closed || bond_storage.mutations != 1) return 228;

    board.ready_status = 0;
    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_DONE || save.journal_status != ATS2851_BOND_FLASH ||
        board.held || board.acquired != 1 || board.released != 1 || bond_storage.xip_closed ||
        bond_storage.mutations != 1 || ats2851_module_bonds_pending(module_state) != 1) return 229;

    save = (struct ats2851_loader_bond_save) {0};
    bond_storage.busy_duration = 2;
    const uint32_t xip_writes = bond_storage.xip_writes;
    board.release_status = -23;
    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_GUARD_ERROR || save.phase != ATS2851_LOADER_BOND_SAVE_RELEASE ||
        save.journal_status != 1 || save.guard_status != -23 || !board.held || board.released != 1 ||
        bond_storage.xip_closed || bond_storage.xip_writes != xip_writes + NOR_COMMIT_OPS) return 230;

    const uint32_t reads = bond_storage.reads;
    board.release_status = 0;
    if (scheduled_save(bonds, &observed, 100, &another_guard, &save) != ATS2851_LOADER_BOND_SAVE_INVALID ||
        save.phase != ATS2851_LOADER_BOND_SAVE_RELEASE || save.guard_status != -23 ||
        !board.held || board.released != 1 || bond_storage.reads != reads) return 255;
    if (scheduled_save(bonds, &observed, 100, &guard, &save) !=
            ATS2851_LOADER_BOND_SAVE_DONE || save.phase != ATS2851_LOADER_BOND_SAVE_COMPLETE ||
        save.journal_status != 1 || board.held || board.acquired != 2 || board.released != 2 ||
        bond_storage.mutations != 1 + NOR_COMMIT_OPS || bond_storage.reads != reads ||
        ats2851_module_bonds_pending(module_state) || callback_error) return 231;
    save = (struct ats2851_loader_bond_save) {0};
    if (scheduled_save(bonds, &observed, 100, &guard, &save) != ATS2851_LOADER_BOND_SAVE_CLEAN ||
        board.acquired != 2 || bond_storage.reads != reads) return 236;
    return 0;
}
#endif

struct runtime_test_context {
    const struct ats2851_module_v1 *module;
    const struct ats2851_module_uart_v1 *uart;
    struct timer0 *timer;
    struct timer1 *clock;
};

static int32_t run_runtime_trace(void *context)
{
    const struct runtime_test_context *fixture = context;
    const struct ats2851_module_v1 *module = fixture->module;
    const struct ats2851_module_uart_v1 *uart = fixture->uart;
    struct ats2851_loader_observation observed;
    if (ats2851_loader_runtime_turn(&capture_instance.runtime, &observed) != ATS2851_LOADER_AGAIN ||
        observed.tick.adc_status != ATS2851_ADC_STOPPED || observed.now_ms != now ||
        last_command != 0x0c03 || dma.start || callback_error) return 149;
    int status = alarm_recovery_test(fixture->timer);
    if (status) return status;
    status = idle_arrival_test(fixture->timer);
    if (status) return status;

    /* The legacy trace verifies negotiation before capture is serviced. */
    binding.adc = 0;
    binding.adc_io = 0;
    binding.adc_copy = 0;
    if (!replay_trace(sizeof trace / sizeof trace[0]) || early_config_rejects != 1) return 5;
    const struct ats2851_bonds_v2 *bonds = runtime_bonds();
    if (!bonds || bonds->version != ATS2851_BONDS_API_VERSION || bonds->body_bytes != BOND_BODY_BYTES ||
        bonds->marker_bytes != BOND_MARKER_BYTES || ats2851_module_bonds_pending(module_state) != 1) return 188;
    struct ats2851_capture_info capture;
    if (module->capture(module_state, &capture) != 1 ||
        capture.sample_rate != SAMPLE_RATE || capture.channels != 2)
        return 6;
    struct ats2851_loader_runtime without_adc = capture_instance.runtime;
    without_adc.binding = &binding;
    without_adc.capture = 0;
    struct ats2851_loader_observation active = {.tick = report};
    struct ats2851_loader_bond_save deferred = {0};
    if (active.tick.controller_status || ats2851_loader_runtime_save_bonds(
            &without_adc, &active, 100, bonds, &bond_flash.flash, 0, &deferred) !=
            ATS2851_LOADER_BOND_SAVE_DEFERRED || bond_storage.mutations) return 237;
    status = capture_test(module, &capture, fixture->timer, fixture->clock);
    if (status) return status;
#ifdef XIP
    status = check_ram_journal_guard(bonds);
    if (status) return status;
#else
    if (ats2851_module_bonds_pending(module_state) != 1 || bonds->save(module_state, &bond_flash.flash) != 1 ||
        ats2851_module_bonds_pending(module_state) || bond_storage.mutations != NOR_COMMIT_OPS) return 205;
#endif
    status = regress_short_array_read_preserves_the_bond(bonds);
    if (status) return status;
    status = clock_recovery_test(fixture->timer, fixture->clock);
    if (status) return status;
    status = rejected_event_test(module);
    if (status) return status;
    status = uart_restart_test(fixture->timer, fixture->clock);
    if (status) return status;
    status = media_teardown_test(module, uart);
    if (status) return status;
    status = crossed_suspend_test(module, uart);
    if (status) return status;
    status = start_after_media_open_test(module, uart);
    if (status) return status;
    status = peer_stream_release_test(module, uart, 8);
    if (status) return status;
    status = peer_stream_release_test(module, uart, 0x0a);
    if (status) return status;
    status = signaling_disconnect_timeout_test(module, uart);
    if (status) return status;
    status = media_stall_test(module, uart);
    if (status) return status;
    status = capture_backpressure_fault_test(module, uart, 1);
    if (status) return status;
    status = capture_backpressure_fault_test(module, uart, 0);
    if (status) return status;
    status = regress_hardware_error_retires_capture(module, uart);
    if (status) return status;
    status = regress_peer_disconnect_retires_capture(module, uart);
    if (status) return status;
    status = diagnostic_credit_wakeup_test();
    if (status) return status;
    status = quiet_startup_deadline_test(module, uart);
    if (status) return status;
    status = factory_startup_test(module, uart);
    if (status) return status;
    status = extended_inquiry_names_test();
    if (status) return status;
    status = remote_names_test();
    if (status) return status;
    status = inquiry_burst_test();
    if (status) return status;
    status = regress_blocked_uart_does_not_spin_the_loader();
    if (status) return status;
    status = forget_during_paging_test();
    if (status) return status;
    if (ats2851_reference_hci_bind_host(inbox, 0)) return 151;
    return regress_shutdown_bond_save_retries();
}

static int32_t unexpected_stack_entry(void *context)
{
    (void)context;
    return 0;
}

static int32_t check_stack_entry(void *context)
{
    const struct ats2851_reference_ram_region *stack = context;
    volatile uint8_t marker = 1;
    uintptr_t local = (uintptr_t)&marker;
    if (local < stack->base || local - stack->base >= stack->bytes) return 152;
    if (ats2851_loader_call_on_stack((void *)(uintptr_t)stack->base, stack->bytes,
                                     unexpected_stack_entry, 0) != -1) return 153;
    return STACK_PROBE_RETURN;
}

extern void *memmove(void *destination, const void *source, size_t count);
extern void *memcpy(void *destination, const void *source, size_t count);
extern void *memset(void *destination, int value, size_t count);

static int check_memmove(void)
{
    static const uint8_t positions[] = {0, 1, 2, 3, 4, 5, 6, 7, 80, 81, 82, 83};
    _Alignas(4) uint8_t data[160];
    for (unsigned src = 0; src < sizeof positions; ++src) {
        for (unsigned dst = 0; dst < sizeof positions; ++dst) {
            const unsigned source = positions[src], destination = positions[dst];
            for (unsigned count = 0; count <= 72; ++count) {
                for (unsigned i = 0; i < sizeof data; ++i) data[i] = (uint8_t)i;
                if (memmove(data + destination, data + source, count) != data + destination) return 0;
                for (unsigned i = 0; i < sizeof data; ++i) {
                    const unsigned offset = i - destination;
                    const unsigned expected = offset < count ? source + offset : i;
                    if (data[i] != expected) return 0;
                }
            }
        }
    }
    return 1;
}

static int check_memcpy(void)
{
    _Alignas(4) uint8_t data[288];
    for (unsigned source = 0; source < 4; ++source) {
        for (unsigned destination = 144; destination < 148; ++destination) {
            for (unsigned count = 0; count <= 128; ++count) {
                for (unsigned i = 0; i < sizeof data; ++i) data[i] = (uint8_t)i;
                if (memcpy(data + destination, data + source, count) != data + destination) return 0;
                for (unsigned i = 0; i < sizeof data; ++i) {
                    const unsigned offset = i - destination;
                    const uint8_t expected = (uint8_t)(offset < count ? source + offset : i);
                    if (data[i] != expected) return 0;
                }
            }
        }
    }
    return 1;
}

static int check_memset(void)
{
    static const int values[] = {0, -1, 0x5a, 0x1a5, -300};
    _Alignas(4) uint8_t data[144];
    for (unsigned fill = 0; fill < sizeof values / sizeof *values; ++fill) {
        for (unsigned destination = 4; destination < 8; ++destination) {
            for (unsigned count = 0; count <= 128; ++count) {
                for (unsigned i = 0; i < sizeof data; ++i) data[i] = (uint8_t)i;
                if (memset(data + destination, values[fill], count) != data + destination) return 0;
                for (unsigned i = 0; i < sizeof data; ++i) {
                    const unsigned offset = i - destination;
                    const uint8_t expected = offset < count ? (uint8_t)values[fill] : (uint8_t)i;
                    if (data[i] != expected) return 0;
                }
            }
        }
    }
    return 1;
}

int runtime_check(void)
{
#ifdef XIP
    extern const uint8_t __ats2851_xip_copy_source[];
    extern uint8_t __ats2851_xip_ram_base[], __ats2851_xip_copy_end[], __ats2851_xip_ram_end[];
    volatile uint8_t *ram = __ats2851_xip_ram_base;
    const uintptr_t copied = (uintptr_t)__ats2851_xip_copy_end - (uintptr_t)ram;
    const uintptr_t resident = (uintptr_t)__ats2851_xip_ram_end - (uintptr_t)ram;
    for (uintptr_t byte = 0; byte <= resident; ++byte) ram[byte] = 0xa5;
    const struct ats2851_module_v1 *module = ats2851_xip_start();
    if (ram[resident] != 0xa5 || module != ats2851_module_api()) return 1;
    for (uintptr_t byte = 0; byte < resident; ++byte) {
        if (ram[byte] != (byte < copied ? __ats2851_xip_copy_source[byte] : 0)) return 2;
    }
#else
    const struct ats2851_module_v1 *module = ats2851_module_api();
#endif
    if (!check_memmove() || !check_memcpy() || !check_memset()) return 244;
    rx = ats2851_module_hci_rx_api();
    struct timer0 timer = {.mask = TIMER0_NEIGHBOR_IRQ};
    struct timer1 clock = {.control = 0x24, .reload = 0xffffffff, .counter = 17};
    const struct ats2851_irq_io timer_io = {&timer, timer0_read, timer0_write};
    int status;
#ifdef XIP
    status = regress_load_journal_companion(&timer_io, &clock);
    if (status) return status;
#endif
    status = prepare_bond_nor();
    if (status) return status;
    status = start_capture_runtime(&timer_io, &clock);
    if (status) return status;
    struct ats2851_reference_ram_region stack = capture_instance.layout.runtime.stack;
    uint8_t *base = (uint8_t *)(uintptr_t)stack.base;
    if (stack.bytes != RUNTIME_STACK_BYTES ||
        ats2851_loader_call_on_stack(0, stack.bytes, unexpected_stack_entry, 0) != -1 ||
        ats2851_loader_call_on_stack(base + 1, stack.bytes, unexpected_stack_entry, 0) != -1 ||
        ats2851_loader_call_on_stack(base, stack.bytes - 1, unexpected_stack_entry, 0) != -1 ||
        ats2851_loader_call_on_stack(base, 0, unexpected_stack_entry, 0) != -1 ||
        ats2851_loader_call_on_stack(base, stack.bytes, 0, 0) != -1 ||
        ats2851_loader_call_on_stack((void *)(uintptr_t)0xfffffff0u, 32, unexpected_stack_entry, 0) != -1)
        return 154;

    volatile uint8_t *paint = base;
    for (uint32_t i = 0; i < stack.bytes; ++i) paint[i] = STACK_PATTERN;
    status = ats2851_loader_call_on_stack(base, stack.bytes, check_stack_entry, &stack);
    if (status != STACK_PROBE_RETURN) return status ? status : 156;
    struct runtime_test_context fixture = {module, ats2851_module_uart_api(), &timer, &clock};
    status = ats2851_loader_call_on_stack(base, stack.bytes, run_runtime_trace, &fixture);
    if (status) return status;

    uint32_t untouched = 0;
    while (untouched < stack.bytes && paint[untouched] == STACK_PATTERN) ++untouched;
    if (untouched < STACK_MARGIN_BYTES || untouched == stack.bytes) return 155;
    runtime_stack_used = stack.bytes - untouched;
    return 0;
}
