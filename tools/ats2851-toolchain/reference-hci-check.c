#include "ats2851_loader.h"
#include "ats2851_reference_hci.h"
__asm__(
    ".set noreorder\n"
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "lui $sp, 0x8030\n"
    "jal reference_hci_check\n"
    "addiu $sp, $sp, -16\n"
    "1: b 1b\n"
    "nop\n"
);

static void emit(uint8_t byte)
{
    volatile uint8_t *uart = (volatile uint8_t *)(uintptr_t)0xbfd003f8u;
    while (!(uart[5] & 32)) {}
    uart[0] = byte;
}

/* MIPSsim fixture addresses. The mapped pages contain archived controller
 * instructions, and the literal tables point to the modeled board state. */
#define WORD(addr) (*(volatile uint32_t *)(uintptr_t)(addr))
#define BYTE(addr) (*(volatile uint8_t *)(uintptr_t)(addr))

enum diagnostic_mode {
    OFF, AUTO, SILENT, WRONG, SHORT, NO_CREDITS, ZERO_LAST_CREDIT, REJECTED, DISPATCH_FAULT, HARDWARE_FAULT, HANDOFF,
};
static enum diagnostic_mode mode;
static unsigned remaining, probe_commands;
static unsigned command_calls;
static unsigned acl_calls;
static unsigned activity_calls;
static unsigned ready_frames;
static uint32_t command_opcode;
static int32_t command_result, acl_result, pause_result;
static _Alignas(16) uint8_t inbox_storage[4096], other_inbox[4096];
static _Alignas(16) uint8_t module_storage[32768];
enum { STACK_BYTES = 16 * 1024, STACK_MARGIN = 1024, STACK_PATTERN = 0xa5 };
static _Alignas(32) uint8_t stack[STACK_BYTES];

static int32_t stock_can_dispatch(void) { return pause_result; }

static int32_t stock_request_clock(uint32_t enabled)
{
    activity_calls += enabled;
    return 0;
}

static int32_t stock_command(const uint8_t *data)
{
    command_opcode = (uint32_t)data[0] | ((uint32_t)data[1] << 8);
    ++command_calls;
    if (mode != OFF) {
        ++probe_commands;
        if (mode == DISPATCH_FAULT) return 4;
        remaining = (mode != SILENT);
        WORD(0xa0502108) = remaining;
    }
    return command_result;
}

static int32_t stock_acl(const uint8_t *data)
{
    if (data[0] != 0x0b) return 42;
    ++acl_calls;
    return acl_result;
}

static int32_t uart_write(void *context, const uint8_t *data, uint32_t count)
{
    (void)context;
    if (mode == HANDOFF) {
        static const uint8_t ready[] = {0xaa, 0, 1, 0x23, 0xdc};
        if (count != sizeof ready) return -1;
        for (unsigned i = 0; i < sizeof ready; ++i)
            if (data[i] != ready[i]) return -1;
        ++ready_frames;
    }
    return 1;
}

static unsigned dequeues, worker_callbacks, queued_hooks, bad_calls;
static int32_t (*const reference_receive)(uint32_t, const uint8_t *) = (void *)(uintptr_t)0x8f02c391;
static const uint8_t command_credit[] = {0x0e, 3, 1, 0, 0};

struct work_item {
    uint32_t reserved;
    void (*callback)(uint32_t payload);
    uint32_t payload;
};

static void complete_command(void)
{
    if (mode == HARDWARE_FAULT) {
        static const uint8_t event[] = {0x10, 1, 0x02};
        if (reference_receive(4, event) != 1) ++bad_calls;
        return;
    }
    if (mode == REJECTED) {
        const uint8_t status[] = {0x0f, 4, 1, 1, (uint8_t)command_opcode, (uint8_t)(command_opcode >> 8)};
        if (reference_receive(4, status) != 1) ++bad_calls;
        return;
    }
    uint8_t event[14] = {
        0x0e, 0, 1, (uint8_t)command_opcode, (uint8_t)(command_opcode >> 8), 0,
        0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
    };
    switch (command_opcode) {
        case 0x1001:
        case 0x1003:
            event[1] = 12;
            break;
        case 0x1005:
            event[1] = 11;
            break;
        case 0x1009:
            event[1] = 10;
            break;
        case 0x0c03:
        case 0x0c01:
        case 0x0c56:
        case 0x0c45:
            if (mode != HANDOFF) {
                ++bad_calls;
                return;
            }
            event[1] = 4;
            break;
        default:
            ++bad_calls;
            return;
    }
    if (mode == WRONG) event[3] ^= 0xff;
    if (mode == SHORT) event[1] = 4;
    if (mode == NO_CREDITS || (mode == ZERO_LAST_CREDIT && command_opcode == 0x1009)) event[2] = 0;
    if (mode == HANDOFF) {
        if (command_opcode == 0x0c03) event[2] = 0;
        if (command_opcode == 0x1003) {
            for (unsigned i = 6; i < sizeof event; ++i) event[i] = 0;
            event[6] = 4;   /* Encryption. */
            event[9] = 64;  /* Inquiry results with RSSI. */
            event[12] = 8;  /* Secure Simple Pairing controller support. */
        }
    }
    if (reference_receive(4, event) != 1) ++bad_calls;
    for (unsigned i = 0; i < sizeof event; ++i) event[i] = 0;
}

static void deliver(uint32_t payload)
{
    static const uint8_t packet[] = {0x0b, 0x20, 0, 0};
    ++worker_callbacks;
    if (payload != 0x12345678 || BYTE(0xa0502110) != 1)
        ++bad_calls;
    if (mode != OFF) {
        complete_command();
    } else if (reference_receive(2, packet) != 1) {
        ++bad_calls;
    }
}

static struct work_item item = {0, deliver, 0x12345678};

static void prepare(void) { if (mode == AUTO) pause_result = 0; }
static uint32_t lock(void) { return 17; }
static void unlock(uint32_t tag) { if (tag != 17) ++bad_calls; }
static int32_t queue_hook(void) { ++queued_hooks; return 42; }
static int32_t faulty_worker(void) { return 17; }

static struct work_item *take(volatile uint32_t *queue)
{
    ++dequeues;
    if (queue != &WORD(0xa0502108)) ++bad_calls;
    if (!remaining) return 0;
    *queue = --remaining;
    return &item;
}

static void release(struct work_item *pointer, uint32_t count)
{
    if (pointer != &item || count != 1) ++bad_calls;
}

static void prepare_workers(void)
{
    WORD(0xaf0789e0) = 0xa0502000;
    WORD(0xaf0789f0) = 0x8f08374d;
    WORD(0xaf0789f4) = (uint32_t)(uintptr_t)queue_hook;
    WORD(0xaf0837a0) = (uint32_t)(uintptr_t)prepare;
    WORD(0xaf0837a4) = 0xa0502000;
    WORD(0xaf0837a8) = (uint32_t)(uintptr_t)lock;
    WORD(0xaf0837ac) = (uint32_t)(uintptr_t)take;
    WORD(0xaf0837b0) = (uint32_t)(uintptr_t)unlock;
    WORD(0xaf0837b4) = (uint32_t)(uintptr_t)release;
    WORD(0xa0502034) = 0xa0502100;
    remaining = 5;
    WORD(0xa0502108) = remaining;
}

static int verify_handoff(const struct ats2851_module_v1 *module,
                          const struct ats2851_module_outputs *output,
                          int32_t (*worker)(void),
                          const struct ats2851_reference_hci_probe_report *report)
{
    static const uint16_t startup[] = {0x0c03, 0x1003, 0x1009, 0x0c01, 0x0c56, 0x0c45, 0x1005};
    const struct ats2851_rtp_seed seed = {7, 11, 0x01020304};
    struct ats2851_reference_hci_progress progress;
    uint64_t now = 0;
    const unsigned first_command = command_calls;
    if (module->init(module_storage, 48000, &seed)) return 38;
    struct ats2851_reference_hci_probe_report pending = *report;
    pending.reply_pending = 1;
    if (ats2851_reference_hci_handoff(module_storage, &pending) != -1 ||
        ats2851_reference_hci_handoff(module_storage, report) ||
        ats2851_reference_hci_handoff(module_storage, report) != -2)
        return 45;
    mode = HANDOFF;
    if (module->poll(module_storage, now, output) || ready_frames || command_calls != first_command ||
        reference_receive(4, command_credit) != 1 ||
        ats2851_reference_hci_service(inbox_storage, module_storage, now, 1, worker, &progress) < 0 ||
        progress.inbound_packets != 1)
        return 46;
    for (unsigned i = 0; i < sizeof startup / sizeof *startup; ++i) {
        if (module->poll(module_storage, ++now, output) || ready_frames ||
            command_calls != first_command + i + 1 || command_opcode != startup[i])
            return 39;
        if (ats2851_reference_hci_service(inbox_storage, module_storage, now, 1, worker, &progress) < 0 ||
            progress.worker_steps != 1 || progress.inbound_packets != 1)
            return 40;
        if (i == 0) {
            /* Reset returned zero credits. An independent flow-control
             * event must arrive before the host sends Read Features. */
            if (module->poll(module_storage, ++now, output) || ready_frames ||
                command_calls != first_command + 1 || reference_receive(4, command_credit) != 1 ||
                ats2851_reference_hci_service(inbox_storage, module_storage, now, 1, worker, &progress) < 0 ||
                progress.inbound_packets != 1)
                return 41;
        }
    }
    if (module->poll(module_storage, ++now, output) || ready_frames != 1 || bad_calls ||
        command_calls != first_command + sizeof startup / sizeof *startup)
        return 42;
    return 0;
}

static int verify_diagnostics(const struct ats2851_hci_rx_v1 *inbox,
                              const struct ats2851_reference_hci_binding *binding,
                              const struct ats2851_module_v1 *module,
                              const struct ats2851_module_outputs *output)
{
    int32_t (*worker)(void) = (void *)(uintptr_t)0x8f0789a9;
    struct ats2851_reference_hci_probe_report report;
    report.hci.version = 27;
    if (inbox->reset(inbox_storage) || ats2851_reference_hci_bind_host(inbox_storage, 1) ||
        ats2851_reference_hci_probe(binding, inbox_storage, worker, 0, &report) !=
            ATS2851_HCI_PROBE_INVALID ||
        report.hci.version != 27)
        return 24;

    mode = AUTO;
    pause_result = 1;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 3, &report) !=
            ATS2851_HCI_PROBE_OK ||
        report.hci.version != 1 || report.hci.completed != 4 || report.hci.failed_opcode ||
        report.hci.buffer_size[6] != 0x27 || report.hci.address[5] != 0x26 ||
        report.hci.local_version[7] != 0x28 || report.hci.local_features[0] != 0x21 ||
        report.hci.command_credits != 1 || report.reply_pending || report.transport_status ||
        report.worker_steps != 5 || report.dispatch_attempts != 5 || probe_commands != 4 || bad_calls)
        return 25;

    mode = ZERO_LAST_CREDIT;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_OK ||
        report.hci.failed_opcode || report.hci.completed != 4 || report.reply_pending ||
        report.hci.command_credits || report.worker_steps != 4 || report.dispatch_attempts != 4 ||
        report.transport_status)
        return 43;
    int handoff = verify_handoff(module, output, worker, &report);
    if (handoff) return handoff;

    mode = SILENT;
    probe_commands = 0;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT ||
        report.hci.failed_opcode != 0x1001 || report.hci.completed || report.reply_pending != 1 ||
        report.worker_steps != 2 || report.dispatch_attempts != 1 || probe_commands != 1 ||
        report.transport_status != ATS2851_REFERENCE_PROBE_BUDGET)
        return 26;
    static const uint8_t late_event[] = {0x0e, 12, 1, 1, 0x10, 0, 1, 2, 3, 4, 5, 6, 7, 8};
    probe_commands = 0;
    if (reference_receive(4, late_event) != 1 ||
        ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT ||
        report.transport_status != ATS2851_REFERENCE_PROBE_PENDING_INPUT ||
        report.reply_pending || report.worker_steps || report.dispatch_attempts || probe_commands)
        return 27;

    if (inbox->reset(inbox_storage)) return 28;
    mode = WRONG;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_BAD_EVENT || report.reply_pending != 1 ||
        report.transport_status || report.hci.failed_opcode != 0x1001 || report.hci.completed)
        return 29;
    probe_commands = 0;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT ||
        report.transport_status != ATS2851_REFERENCE_PROBE_PENDING_INPUT ||
        report.dispatch_attempts || report.worker_steps || probe_commands)
        return 34;
    /* The test owns the now-empty stock worker and can reset its model inbox. */
    if (inbox->reset(inbox_storage)) return 35;

    mode = SHORT;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_BAD_EVENT || report.reply_pending || report.transport_status ||
        report.hci.failed_opcode != 0x1001 || report.hci.completed || report.hci.command_credits != 1)
        return 37;

    mode = REJECTED;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_REJECTED || report.reply_pending || report.transport_status ||
        report.hci.hci_status != 1 || report.hci.failed_opcode != 0x1001 || report.hci.completed)
        return 36;

    mode = NO_CREDITS;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_NO_CREDITS ||
        report.hci.failed_opcode != 0x1003 || report.hci.completed != 1 || report.reply_pending ||
        report.worker_steps != 1 || report.dispatch_attempts != 1 || report.transport_status)
        return 30;
    if (reference_receive(4, command_credit) != 1 || inbox->drain_one(inbox_storage, module_storage, 20) != 1)
        return 44;

    mode = DISPATCH_FAULT;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT ||
        report.transport_status != ATS2851_REFERENCE_PROBE_DISPATCH_FAULT ||
        report.reply_pending != 1 || report.dispatch_attempts != 1 || report.worker_steps)
        return 31;

    mode = HARDWARE_FAULT;
    if (ats2851_reference_hci_probe(binding, inbox_storage, worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT || report.transport_status != ATS2851_REFERENCE_PROBE_INBOX_FAULT ||
        report.hci.failed_opcode != 0x1001 || report.hci.completed || report.reply_pending != 1 ||
        report.dispatch_attempts != 1 || report.worker_steps != 1)
        return 47;
    /* All modeled controller work has been retired before the fixture resets the inbox. */
    if (remaining || inbox->reset(inbox_storage)) return 48;

    mode = SILENT;
    if (ats2851_reference_hci_probe(binding, inbox_storage, faulty_worker, 2, &report) !=
            ATS2851_HCI_PROBE_TRANSPORT ||
        report.transport_status != ATS2851_REFERENCE_PROBE_WORKER_FAULT ||
        report.reply_pending != 1 || report.dispatch_attempts != 1 || report.worker_steps != 1 ||
        ats2851_reference_hci_bind_host(inbox_storage, 0))
        return 32;
    return 0;
}

static int32_t verify(void *context)
{
    (void)context;
    const struct ats2851_reference_hci_v1 *bridge = ats2851_reference_hci_api();
    const struct ats2851_module_v1 *module = ats2851_module_api();
    const struct ats2851_hci_rx_v1 *inbox = ats2851_module_hci_rx_api();
    struct ats2851_reference_hci_binding binding = {(void *)(uintptr_t)0x8f0788e9};
    const struct ats2851_module_outputs output = {&binding, uart_write, bridge->send};
    const struct ats2851_rtp_seed seed = {7, 11, 0x01020304};
    static const uint8_t acl[] = {0x0b, 0x20, 1, 0, 0x42};

    if (bridge->version != 1 || inbox->version != 1 || module->version != 1 ||
        inbox->state_align > 16 || inbox->state_bytes > sizeof inbox_storage ||
        module->state_align > 16 || module->state_bytes > sizeof module_storage)
        return 1;
    if (bridge->send(&binding, 2, acl, 4) != -1 ||
        bridge->send(&binding, 2, 0, sizeof acl) != -1 ||
        bridge->receive(0, 4, 0, 0) != ATS2851_HCI_RX_INVALID ||
        bridge->receive(inbox_storage, 3, acl, sizeof acl) != ATS2851_HCI_RX_UNSUPPORTED)
        return 2;

    WORD(0xaf02c470) = 0xa0502500;
    WORD(0xaf078974) = 0xa0502000;
    WORD(0xaf078988) = (uint32_t)(uintptr_t)stock_can_dispatch;
    WORD(0xaf078994) = (uint32_t)(uintptr_t)stock_request_clock;
    WORD(0xaf078998) = (uint32_t)(uintptr_t)stock_command;
    WORD(0xaf07899c) = (uint32_t)(uintptr_t)stock_acl;
    WORD(0xa050200c) = 0xa0502080;
    BYTE(0xa050208c) = 0;
    BYTE(0xa050208d) = 0;
    if (bridge->send(&binding, 2, acl, sizeof acl) != 0 || acl_calls != 0 ||
        activity_calls != 0) return 3;
    BYTE(0xa050208c) = 1;
    pause_result = 1;
    if (bridge->send(&binding, 2, acl, sizeof acl) != 0 || acl_calls != 0) return 4;
    pause_result = 0;
    for (int expected = -1; expected <= 1; ++expected) {
        const int result = expected == 0 ? 1 : (expected == -1 ? 0 : -2);
        acl_result = expected;
        if (bridge->send(&binding, 2, acl, sizeof acl) != result) return 5;
    }
    if (acl_calls != 3 || activity_calls != 3) return 6;

    if (module->init(module_storage, 48000, &seed) || inbox->init(inbox_storage)) return 7;
    pause_result = 1;
    if (module->poll(module_storage, 0, &output) || command_calls) return 8;
    pause_result = 0;
    if (module->poll(module_storage, 1, &output) ||
        module->poll(module_storage, 2, &output) || command_calls != 1 || command_opcode != 0x0c03)
        return 9;

    WORD(0xa0502500) = (uint32_t)(uintptr_t)ats2851_reference_hci_host_received;
    uint8_t event[16] = {0x0e, 4, 1, 3, 0x0c, 0, 0xaa};
    if (reference_receive(4, event) != 1 ||
        inbox->drain_one(inbox_storage, module_storage, 3) != 0)
        return 19;
    if (ats2851_reference_hci_bind_host(0, 1) != -1 ||
        ats2851_reference_hci_bind_host(inbox_storage, 3) != -1 ||
        ats2851_reference_hci_bind_host(inbox_storage, 1) != 0 ||
        ats2851_reference_hci_bind_host(inbox_storage, 1) != 0 ||
        inbox->init(other_inbox) ||
        ats2851_reference_hci_bind_host(other_inbox, 1) != 1 ||
        ats2851_reference_hci_bind_host(other_inbox, 0) != 1 ||
        reference_receive(4, event) != 1)
        return 10;
    event[0] = 0;
    if (inbox->drain_one(inbox_storage, module_storage, 3) != 1 ||
        module->poll(module_storage, 3, &output) || command_calls != 2 || command_opcode != 0x1003)
        return 11;
    static const uint8_t sco[] = {1, 0, 1, 0x55};
    if (reference_receive(2, acl) != 1 ||
        inbox->drain_one(inbox_storage, module_storage, 3) != 1 ||
        reference_receive(3, sco) != 1 ||
        reference_receive(1, sco) != 0 ||
        inbox->drain_one(inbox_storage, module_storage, 3) != 0 ||
        inbox->drain_one(other_inbox, module_storage, 3) != 0)
        return 20;
    if (ats2851_reference_hci_bind_host(inbox_storage, 0) ||
        ats2851_reference_hci_bind_host(inbox_storage, 0) ||
        reference_receive(2, acl) != 1 ||
        inbox->drain_one(inbox_storage, module_storage, 3) != 0 ||
        ats2851_reference_hci_bind_host(other_inbox, 1) ||
        reference_receive(2, acl) != 1 ||
        inbox->drain_one(other_inbox, module_storage, 3) != 1)
        return 21;
    static const uint8_t oversized_header[2051] = {0x0b, 0x20, 0xff, 0x07};
    if (reference_receive(2, oversized_header) != 1 ||
        inbox->drain_one(other_inbox, module_storage, 3) != ATS2851_HCI_RX_MALFORMED ||
        ats2851_reference_hci_bind_host(other_inbox, 0) ||
        module->init(module_storage, 48000, &seed))
        return 22;
    int32_t (*worker)(void) = (void *)(uintptr_t)0x8f0789a9;
    struct ats2851_reference_hci_progress progress = {99, 99, 99};
    prepare_workers();
    if (ats2851_reference_hci_bind_host(inbox_storage, ATS2851_HCI_HOST_ATTACH_SINGLE_CALLBACK)) return 23;
    if (ats2851_reference_hci_service(inbox_storage, module_storage, 4, 0, worker, &progress) != -1 ||
        ats2851_reference_hci_service(inbox_storage, module_storage, 4, 1, 0, &progress) != -1 ||
        progress.worker_steps != 99 || dequeues)
        return 12;
    for (unsigned slot = 0; slot < inbox->packet_slots; ++slot)
        if (bridge->receive(inbox_storage, 2, acl, sizeof acl) != 0)
            return 13;
    if (ats2851_reference_hci_service(inbox_storage, module_storage, 4, 3, worker, &progress) != 1 ||
        progress.worker_steps != 3 || progress.inbound_packets != 3 + inbox->packet_slots ||
        progress.last_worker_status != 1 || dequeues != 3 || queued_hooks != 3 ||
        worker_callbacks != 3 || bad_calls)
        return 14;
    if (ats2851_reference_hci_service(inbox_storage, module_storage, 5, 9, worker, &progress) != 0 ||
        progress.worker_steps != 2 || progress.inbound_packets != 2 ||
        progress.last_worker_status != 0 || dequeues != 5 || queued_hooks != 4 ||
        worker_callbacks != 5 || bad_calls || BYTE(0xa0502110))
        return 15;
    if (ats2851_reference_hci_service(inbox_storage, module_storage, 6, 2, worker, &progress) != 0 ||
        progress.worker_steps != 1 || progress.inbound_packets != 0 ||
        progress.last_worker_status != 0 || dequeues != 6 || worker_callbacks != 5 || bad_calls)
        return 16;
    if (bridge->receive(inbox_storage, 2, acl, 4) != ATS2851_HCI_RX_MALFORMED ||
        ats2851_reference_hci_service(inbox_storage, module_storage, 7, 2, worker, &progress) !=
            ATS2851_HCI_RX_MALFORMED ||
        progress.worker_steps != 0 || progress.inbound_packets != 0 || dequeues != 6)
        return 17;
    if (ats2851_reference_hci_bind_host(inbox_storage, 0) ||
        inbox->reset(inbox_storage) || module->init(module_storage, 48000, &seed) ||
        ats2851_reference_hci_service(inbox_storage, module_storage, 8, 2, faulty_worker,
                                      &progress) != -2 ||
        progress.worker_steps != 1 || progress.last_worker_status != 17 ||
        module->poll(module_storage, 8, &output) != ATS2851_RESET_REQUIRED)
        return 18;

    return verify_diagnostics(inbox, &binding, module, &output);
}

void reference_hci_check(void)
{
    volatile uint8_t *const paint = stack;
    for (uint32_t i = 0; i < STACK_BYTES; ++i) paint[i] = STACK_PATTERN;
    int32_t result = ats2851_loader_call_on_stack(stack, STACK_BYTES, verify, 0);
    uint32_t untouched = 0;
    while (untouched < STACK_BYTES && paint[untouched] == STACK_PATTERN) ++untouched;
    if (!result && (untouched < STACK_MARGIN || untouched == STACK_BYTES)) result = 33;
    const uint32_t detail = result ? (uint32_t)result : STACK_BYTES - untouched;
    emit(result ? 'F' : 'P');
    for (int shift = 12; shift >= 0; shift -= 4)
        emit((uint8_t)"0123456789abcdef"[(detail >> shift) & 15]);
    emit('\n');
}
