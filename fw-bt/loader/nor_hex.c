#include "ats2851_loader_nor_hex.h"
#include "ats2851_nor_probe.h"

#define ADDRESS_LIMIT 0x1000000u
#define BANK_BYTES 0x10000u

int32_t ats2851_loader_nor_hex_init(struct ats2851_loader_nor_hex *out,
                                    uint32_t offset, uint32_t bytes, void *context,
                                    int32_t (*write)(void *, const uint8_t *, uint32_t))
{
    if (!out || !write || offset >= ADDRESS_LIMIT || !bytes || bytes > ADDRESS_LIMIT - offset)
        return -1;
    out->context = context;
    out->write = write;
    out->accepted = out->next = out->block_end = offset;
    out->end = offset + bytes;
    out->bank = UINT32_MAX;
    out->sent = out->length = out->finished = 0;
    return 0;
}

static void append_byte(struct ats2851_loader_nor_hex *hex, uint8_t byte)
{
    static const uint8_t digits[] = "0123456789ABCDEF";
    hex->line[hex->length++] = digits[byte >> 4];
    hex->line[hex->length++] = digits[byte & 15];
}

static void queue_record(struct ats2851_loader_nor_hex *hex, uint8_t type, uint16_t address,
                         const uint8_t *data, uint8_t bytes)
{
    const uint8_t high = (uint8_t)(address >> 8);
    const uint8_t low = (uint8_t)address;
    uint8_t sum = bytes + high + low + type;
    hex->line[hex->length++] = ':';
    append_byte(hex, bytes);
    append_byte(hex, high);
    append_byte(hex, low);
    append_byte(hex, type);
    for (uint32_t i = 0; i < bytes; ++i) {
        sum += data[i];
        append_byte(hex, data[i]);
    }
    append_byte(hex, (uint8_t)(0 - sum));
    hex->line[hex->length++] = '\n';
}

static int32_t write_record(struct ats2851_loader_nor_hex *hex)
{
    const uint32_t remaining = hex->length - hex->sent;
    const int32_t written = hex->write(hex->context, hex->line + hex->sent, remaining);
    if (written <= 0) return written;
    if ((uint32_t)written > remaining) return -1;
    hex->sent += (uint32_t)written;
    if (hex->sent < hex->length) return 0;
    hex->length = hex->sent = 0;
    return 1;
}

int32_t ats2851_loader_nor_hex_sink(void *context, uint32_t offset,
                                    const uint8_t *data, uint32_t bytes)
{
    struct ats2851_loader_nor_hex *const hex = context;
    if (!hex || !hex->write || !data || !bytes || bytes > ATS2851_NOR_MAX_READ_BYTES ||
        offset != hex->accepted || bytes > hex->end - offset) return -1;
    const uint32_t block_end = offset + bytes;
    if (hex->block_end != offset && hex->block_end != block_end) return -1;
    hex->block_end = block_end;

    if (!hex->length) {
        const uint32_t bank = hex->next >> 16;
        if (bank != hex->bank) {
            const uint8_t upper[] = {(uint8_t)(bank >> 8), (uint8_t)bank};
            queue_record(hex, 4, 0, upper, sizeof upper);
            hex->bank = bank;
        } else {
            uint32_t count = block_end - hex->next;
            if (count > ATS2851_NOR_HEX_RECORD_BYTES) count = ATS2851_NOR_HEX_RECORD_BYTES;
            const uint16_t low = (uint16_t)hex->next;
            if (count > BANK_BYTES - low) count = BANK_BYTES - low;
            queue_record(hex, 0, low, data + (hex->next - offset), (uint8_t)count);
            hex->next += count;
        }
    }
    const int32_t result = write_record(hex);
    if (result <= 0) return result;
    if (hex->next < block_end) return 0;
    hex->accepted = block_end;
    return 1;
}

int32_t ats2851_loader_nor_hex_finish(struct ats2851_loader_nor_hex *hex)
{
    if (!hex || !hex->write || hex->accepted != hex->end) return -1;
    if (hex->finished) return 1;
    if (!hex->length) queue_record(hex, 1, 0, 0, 0);
    const int32_t result = write_record(hex);
    if (result > 0) hex->finished = 1;
    return result;
}
