#include "ats2851_loader.h"
#include "ats2851_loader_nor_hex.h"
#include "ats2851_nor_probe.h"
#include <stddef.h>

enum { CAPACITY = 0x200000, STACK_BYTES = 2048, STACK_MARGIN = 512, STACK_PATTERN = 0x6b };
static const struct ats2851_nor_info geometry = {
    .capacity_bytes = CAPACITY, .address_mode = ATS2851_NOR_THREE_OR_FOUR_BYTES,
};
static uint8_t scratch[ATS2851_NOR_MAX_READ_BYTES + 2];
static _Alignas(32) uint8_t stack[STACK_BYTES];
uint32_t runtime_stack_used;

struct capture_model {
    uint32_t accepted, reads, blocks, sink_calls;
    uint32_t short_read;
    int32_t sink_status;
#ifdef NOR_SYSTEM
    const uint8_t *flash;
#endif
};

static uint8_t flash_byte(uint32_t offset)
{
    return (uint8_t)((offset >> 17) ^ (offset >> 11) ^ (offset >> 4) ^ offset);
}

static int32_t read_bytes(struct capture_model *model, uint32_t offset, uint8_t *data, uint32_t bytes)
{
    if (!bytes || offset >= CAPACITY || bytes > CAPACITY - offset) return -1;
    ++model->reads;
#ifdef NOR_SYSTEM
    if (model->flash) {
        for (uint32_t i = 0; i < bytes - model->short_read; ++i) data[i] = model->flash[offset + i];
        return 0;
    }
#endif
    for (uint32_t i = 0; i < bytes - model->short_read; ++i) data[i] = flash_byte(offset + i);
    return 0;
}

static int32_t read_spi(void *context, const uint8_t *command, uint32_t command_bytes,
                        uint8_t *data, uint32_t bytes)
{
    struct capture_model *model = context;
    if (command_bytes != 4 || command[0] != 3 || !bytes) return -1;
    uint32_t offset = (uint32_t)command[1] << 16 | (uint32_t)command[2] << 8 | command[3];
    if (data == scratch + 1) {
        if (offset != model->accepted || data[0] != 0xa5) return -1;
    } else if ((uintptr_t)data % 32 || bytes > 256 || data[0] != 0x5a) {
        return -1;
    }
    return read_bytes(model, offset, data, bytes);
}

/* Device, driver state and operation slot used by the reference wrapper. */
struct reference_state;
struct reference_operations {
    uint32_t reserved[5];
    int32_t (*read)(struct reference_state *, uint32_t, uint8_t *, uint32_t);
};
struct reference_state {
    uint32_t reserved[14];
    const struct reference_operations *operations;
    struct capture_model *model;
};
struct reference_device {
    uint32_t reserved[2];
    struct reference_state *state;
};
_Static_assert(offsetof(struct reference_device, state) == 0x08, "device state offset");
_Static_assert(offsetof(struct reference_state, operations) == 0x38, "operation table offset");
_Static_assert(offsetof(struct reference_operations, read) == 0x14, "read slot offset");

static int32_t read_backend(struct reference_state *state, uint32_t offset, uint8_t *data, uint32_t bytes)
{
    if ((uintptr_t)data % 32 || bytes > 256) return -1;
    if (read_bytes(state->model, offset, data, bytes) || state->model->short_read) return -1;
    return 0;
}

static const struct reference_operations operations = {.read = read_backend};
static struct reference_state driver_state = {.operations = &operations};
static const struct reference_device device = {.state = &driver_state};

#ifdef REFERENCE_NOR
extern const uint8_t reference_nor_wrapper[];
#else
static int32_t read_reference(const void *context, uint32_t offset, uint8_t *data, uint32_t bytes)
{
    const struct reference_device *device = context;
    struct reference_state *state = device->state;
    state->operations->read(state, offset, data, bytes);
    return 0;
}
#endif

static struct ats2851_reference_nor reference_binding(struct capture_model *model)
{
    driver_state.model = model;
    struct ats2851_reference_nor reference = {.device = &device, .capacity_bytes = CAPACITY};
#ifdef REFERENCE_NOR
    reference.read = (typeof(reference.read))((uintptr_t)reference_nor_wrapper | 1u);
#else
    reference.read = read_reference;
#endif
    return reference;
}

static int32_t accept_block(void *context, uint32_t offset, const uint8_t *data, uint32_t bytes)
{
    struct capture_model *model = context;
    ++model->sink_calls;
    if (offset != model->accepted || !bytes || model->short_read || data != scratch + 1) return -1;
    for (uint32_t i = 0; i < bytes; ++i) {
        if (data[i] != flash_byte(offset + i)) return -1;
    }
    if (model->sink_status > 0) {
        model->accepted += bytes;
        ++model->blocks;
    }
    return model->sink_status;
}

/* Verify a whole device, including a short successful read and staged
 * output retries, through the exported o32 entry points. */
static int capture_nor(uint32_t chunk, int reference_driver)
{
    struct capture_model model = {.short_read = 1};
    struct ats2851_reference_nor reference = reference_binding(&model);
    const struct ats2851_nor_bus spi = {&model, read_spi};
    const struct ats2851_nor_bus stock = {&reference, ats2851_probe_nor_reference_read};
    const struct ats2851_nor_bus *bus = reference_driver ? &stock : &spi;
    const int32_t mismatch = reference_driver ? ATS2851_NOR_TRANSFER_FAILED : ATS2851_NOR_CAPTURE_MISMATCH;
    const uint32_t reads_per_block = reference_driver ? 2 * ((chunk + 255) / 256) : 1 + (chunk + 255) / 256;
    const uint32_t first_failure_reads = 2;
    typeof(&ats2851_probe_nor_capture_step) step = reference_driver
        ? ats2851_probe_nor_capture_step : ats2851_probe_nor_capture_step_verified;

    struct ats2851_nor_capture capture;
    scratch[0] = scratch[chunk + 1] = 0x91;
    if (ats2851_probe_nor_capture_init(&geometry, 0, CAPACITY, scratch + 1, chunk, &capture)) return 1;
    if (step(&capture, bus, &model, accept_block) != mismatch || capture.next ||
        model.sink_calls || model.reads != first_failure_reads) return 2;
    model.short_read = 0;
    if (step(&capture, bus, &model, accept_block) != ATS2851_NOR_CAPTURE_BUSY || capture.next ||
        model.accepted || model.reads != first_failure_reads + reads_per_block) return 3;

    const uint32_t staged = model.reads;
    model.sink_status = -1;
    if (step(&capture, bus, &model, accept_block) != ATS2851_NOR_CAPTURE_SINK_FAILED ||
        capture.next || model.accepted || model.reads != staged) return 4;
    model.sink_status = 1;
    if (step(&capture, bus, &model, accept_block) != ATS2851_NOR_CAPTURE_MORE ||
        capture.next != chunk || model.accepted != chunk || model.reads != staged) return 5;

    int32_t status;
    do {
        status = step(&capture, bus, &model, accept_block);
        if (capture.next != model.accepted) return 6;
    } while (status == ATS2851_NOR_CAPTURE_MORE);
    if (status || model.accepted != CAPACITY || model.blocks != (CAPACITY + chunk - 1) / chunk ||
        scratch[0] != 0x91 || scratch[chunk + 1] != 0x91) return 7;
    const uint32_t total_reads = model.reads;
    return step(&capture, bus, &model, accept_block) != ATS2851_NOR_OK || model.reads != total_reads ? 8 : 0;
}

static const uint8_t expected_hex[] =
    ":020000040000FA\n"
    ":03FFFD001D1E1FA7\n"
    ":020000040001F9\n"
    ":020000002021BD\n"
    ":04000200222324256C\n"
    ":00000001FF\n";

struct hex_output {
    uint32_t calls, used;
    uint8_t data[sizeof expected_hex - 1];
};

static int32_t write_hex(void *context, const uint8_t *data, uint32_t bytes)
{
    struct hex_output *output = context;
    ++output->calls;
    if (output->calls == 2) return 0;
    if (output->calls == 3) return -1;
    const uint32_t count = bytes < 7 ? bytes : 7;
    if (count > sizeof output->data - output->used) return -1;
    for (uint32_t i = 0; i < count; ++i) output->data[output->used++] = data[i];
    return (int32_t)count;
}

/* A stalled or failed partial record must resume without dropping bytes,
 * restarting a flash read or accepting a block before its final record. */
static int verify_hex_capture(void)
{
    const uint32_t start = 0xfffd;
    struct hex_output output;
    output.calls = output.used = 0;
    struct ats2851_loader_nor_hex hex;
    struct ats2851_nor_capture capture;
    struct capture_model model = {.accepted = start};
    const struct ats2851_nor_bus bus = {&model, read_spi};
    if (ats2851_loader_nor_hex_init(&hex, start, 9, &output, write_hex) ||
        ats2851_probe_nor_capture_init(&geometry, start, 9, scratch + 1, 5, &capture)) return 30;
    if (ats2851_loader_nor_hex_finish(&hex) >= 0 || output.calls) return 31;

    for (uint32_t call = 1; call <= 3; ++call) {
        const int32_t expected = call == 3 ? ATS2851_NOR_CAPTURE_SINK_FAILED : ATS2851_NOR_CAPTURE_BUSY;
        if (ats2851_probe_nor_capture_step_verified(&capture, &bus, &hex, ats2851_loader_nor_hex_sink)
                != expected || capture.next != start || model.reads != 2 || output.calls != call ||
            output.used != 7) return 32;
    }
    int status = ATS2851_NOR_CAPTURE_BUSY;
    for (uint32_t i = 0; i < sizeof expected_hex && status; ++i) {
        const uint32_t calls = output.calls;
        status = ats2851_probe_nor_capture_step_verified(&capture, &bus, &hex, ats2851_loader_nor_hex_sink);
        if (status != ATS2851_NOR_CAPTURE_BUSY && status != ATS2851_NOR_CAPTURE_MORE && status)
            return 33;
        if (output.calls != calls + 1) return 34;
        model.accepted = capture.next;
    }
    if (status || model.reads != 4 || capture.next != start + 9) return 35;
    for (uint32_t i = 0; i < sizeof expected_hex && status == 0; ++i)
        status = ats2851_loader_nor_hex_finish(&hex);
    if (status != 1 || output.used != sizeof output.data) return 36;
    const uint32_t calls = output.calls;
    if (ats2851_loader_nor_hex_finish(&hex) != 1 || output.calls != calls) return 37;
    for (uint32_t i = 0; i < output.used; ++i)
        if (output.data[i] != expected_hex[i]) return 38;
    return 0;
}

static int32_t capture_trace(void *context)
{
    (void)context;
    int status = capture_nor(4096, 0);
    if (status) return status;
    status = capture_nor(1023, 0);
    if (status) return 10 + status;
    status = capture_nor(1023, 1);
    return status ? 20 + status : verify_hex_capture();
}

static int run_on_capture_stack(int32_t (*run)(void *), void *context)
{
    volatile uint8_t *paint = stack;
    for (uint32_t i = 0; i < STACK_BYTES; ++i) paint[i] = STACK_PATTERN;
    const int32_t status = ats2851_loader_call_on_stack(stack, STACK_BYTES, run, context);
    if (status) return status;

    uint32_t untouched = 0;
    while (untouched < STACK_BYTES && paint[untouched] == STACK_PATTERN) ++untouched;
    if (untouched < STACK_MARGIN || untouched == STACK_BYTES) return 29;
    const uint32_t used = STACK_BYTES - untouched;
    if (used > runtime_stack_used) runtime_stack_used = used;
    return 0;
}

int runtime_check(void)
{
    return run_on_capture_stack(capture_trace, 0);
}

#ifdef NOR_SYSTEM
struct serial_replay {
    const uint8_t *flash;
    int32_t (*write)(void *, const uint8_t *, uint32_t);
};

static int32_t capture_to_serial(void *context)
{
    const struct serial_replay *const replay = context;
    struct capture_model model = {.flash = replay->flash};
#ifdef REFERENCE_NOR
    struct ats2851_reference_nor reference = reference_binding(&model);
    const struct ats2851_nor_bus bus = {&reference, ats2851_probe_nor_reference_read};
    typeof(&ats2851_probe_nor_capture_step) step = ats2851_probe_nor_capture_step;
#else
    const struct ats2851_nor_bus bus = {&model, read_spi};
    typeof(&ats2851_probe_nor_capture_step) step = ats2851_probe_nor_capture_step_verified;
#endif
    struct ats2851_loader_nor_hex hex;
    struct ats2851_nor_capture capture;
    if (ats2851_loader_nor_hex_init(&hex, 0, CAPACITY, 0, replay->write) ||
        ats2851_probe_nor_capture_init(&geometry, 0, CAPACITY, scratch + 1, 1023, &capture)) return 40;
    int32_t status;
    do {
        status = step(&capture, &bus, &hex, ats2851_loader_nor_hex_sink);
        model.accepted = capture.next;
    } while (status == ATS2851_NOR_CAPTURE_BUSY || status == ATS2851_NOR_CAPTURE_MORE);
    if (status != ATS2851_NOR_OK || capture.next != CAPACITY) return 41;
    do {
        status = ats2851_loader_nor_hex_finish(&hex);
    } while (!status);
    return status > 0 ? 0 : 42;
}

int runtime_nor_serial(const uint8_t *flash, int32_t (*write)(void *, const uint8_t *, uint32_t))
{
    struct serial_replay replay = {flash, write};
    return run_on_capture_stack(capture_to_serial, &replay);
}
#endif
