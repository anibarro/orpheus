#include "ats2851_loader_spi_nor.h"

enum {
    ADDRESS_LIMIT = 1 << 24,
    READ_ARRAY = 0x03,
    READ_STATUS = 0x05,
    WRITE_ENABLE = 0x06,
    WRITE_DISABLE = 0x04,
    PAGE_PROGRAM = 0x02,
    BUSY_BIT = 1u << 0,
    WRITE_LATCH_BIT = 1u << 1,
};

static int32_t wait_ready(const struct ats2851_loader_spi_nor *nor, uint8_t *status)
{
    const uint8_t command = READ_STATUS;
    for (uint32_t attempt = 0; attempt < nor->poll_attempts; ++attempt) {
        /* An incomplete transfer must not leave an idle status behind. */
        *status = BUSY_BIT;
        if (nor->bus.read(nor->bus.context, &command, 1, status, 1)) return ATS2851_SPI_NOR_TRANSFER;
        if (!(*status & BUSY_BIT)) return 0;
        if (nor->poll_wait && attempt + 1 < nor->poll_attempts) nor->poll_wait(nor->bus.context);
    }
    return ATS2851_SPI_NOR_BUSY;
}

static int32_t clear_write_latch(const struct ats2851_loader_spi_nor *nor)
{
    const uint8_t disable = WRITE_DISABLE;
    if (nor->write(nor->bus.context, &disable, 1, 0, 0)) return ATS2851_SPI_NOR_TRANSFER;
    uint8_t status;
    int32_t result = wait_ready(nor, &status);
    if (result) return result;
    return status & WRITE_LATCH_BIT ? ATS2851_SPI_NOR_WRITE_LATCH : 0;
}

int32_t ats2851_loader_spi_nor_wait_ready(const struct ats2851_loader_spi_nor *nor)
{
    if (!nor || !nor->bus.read || !nor->poll_attempts) return ATS2851_SPI_NOR_INVALID;
    uint8_t status;
    int32_t result = wait_ready(nor, &status);
    if (result) return result;
    if (nor->write && (status & WRITE_LATCH_BIT)) return clear_write_latch(nor);
    return 0;
}

static int32_t finish_write(const struct ats2851_loader_spi_nor *nor, int32_t sent)
{
    uint8_t status;
    int32_t result = wait_ready(nor, &status);
    if (result) return result;
    if (status & WRITE_LATCH_BIT) {
        result = clear_write_latch(nor);
        if (result) return result;
        return sent ? ATS2851_SPI_NOR_TRANSFER : ATS2851_SPI_NOR_REJECTED;
    }
    return sent ? ATS2851_SPI_NOR_TRANSFER : 0;
}

static int array_span(const struct ats2851_loader_spi_nor *nor, uint32_t offset, uint32_t bytes)
{
    return bytes && offset < nor->limit && bytes <= nor->limit - offset;
}

static int32_t mutate(const struct ats2851_loader_spi_nor *nor, uint8_t opcode, uint32_t offset,
                      const uint8_t *data, uint32_t bytes)
{
    uint8_t status;
    int32_t result = wait_ready(nor, &status);
    if (result) return result;

    const uint8_t enable = WRITE_ENABLE;
    int32_t sent = nor->write(nor->bus.context, &enable, 1, 0, 0);
    if (sent) return finish_write(nor, sent);
    result = wait_ready(nor, &status);
    /* A status transfer fault can leave the write-enable latch armed. */
    if (result == ATS2851_SPI_NOR_TRANSFER) return finish_write(nor, result);
    if (result) return result;
    if (!(status & WRITE_LATCH_BIT)) return ATS2851_SPI_NOR_WRITE_LATCH;

    const uint8_t command[] = {opcode, (uint8_t)(offset >> 16), (uint8_t)(offset >> 8), (uint8_t)offset};
    sent = nor->write(nor->bus.context, command, sizeof command, data, bytes);
    /* A transfer error can arrive after chip select released the command. */
    return finish_write(nor, sent);
}

static int32_t transfer_array_read(const struct ats2851_loader_spi_nor *nor, uint32_t offset,
                                   uint8_t *data, uint32_t bytes)
{
    const uint8_t command[] = {READ_ARRAY, (uint8_t)(offset >> 16), (uint8_t)(offset >> 8), (uint8_t)offset};
    return nor->bus.read(nor->bus.context, command, sizeof command, data, bytes);
}

static int32_t read_array(void *context, uint32_t offset, uint8_t *data, uint32_t bytes)
{
    const struct ats2851_loader_spi_nor *nor = context;
    if (!data || bytes > ATS2851_NOR_MAX_READ_BYTES || !array_span(nor, offset, bytes))
        return ATS2851_SPI_NOR_INVALID;
    uint8_t status;
    int32_t result = wait_ready(nor, &status);
    if (result) return result;

    /* Different fills expose bytes left unwritten by both transfers. */
    for (uint32_t i = 0; i < bytes; ++i) data[i] = 0xa5;
    if (transfer_array_read(nor, offset, data, bytes)) return ATS2851_SPI_NOR_TRANSFER;

    _Alignas(32) uint8_t verify[ATS2851_SPI_NOR_VERIFY_BYTES];
    while (bytes) {
        uint32_t chunk = bytes < sizeof verify ? bytes : sizeof verify;
        for (uint32_t i = 0; i < chunk; ++i) verify[i] = 0x5a;
        if (transfer_array_read(nor, offset, verify, chunk)) return ATS2851_SPI_NOR_TRANSFER;
        for (uint32_t i = 0; i < chunk; ++i) {
            if (data[i] != verify[i]) return ATS2851_SPI_NOR_TRANSFER;
        }
        offset += chunk;
        data += chunk;
        bytes -= chunk;
    }
    return 0;
}

static int32_t erase_array(void *context, uint32_t offset, uint32_t bytes, uint32_t opcode)
{
    const struct ats2851_loader_spi_nor *nor = context;
    if (!array_span(nor, offset, bytes) || offset % bytes) return ATS2851_SPI_NOR_INVALID;
    if (!((opcode == 0x20 && bytes == 4096) || (opcode == 0x52 && bytes == 32768) ||
          (opcode == 0xd8 && bytes == 65536))) return ATS2851_SPI_NOR_INVALID;

    for (unsigned i = 0; i < 4; ++i) {
        if (nor->erase[i].opcode == opcode && nor->erase[i].bytes == bytes)
            return mutate(nor, (uint8_t)opcode, offset, 0, 0);
    }
    return ATS2851_SPI_NOR_INVALID;
}

static int32_t program_page(void *context, uint32_t offset, const uint8_t *data, uint32_t bytes)
{
    const struct ats2851_loader_spi_nor *nor = context;
    if (!data || !array_span(nor, offset, bytes) || bytes > nor->page_bytes - (offset & (nor->page_bytes - 1)))
        return ATS2851_SPI_NOR_INVALID;
    return mutate(nor, PAGE_PROGRAM, offset, data, bytes);
}

int32_t ats2851_loader_spi_nor_init(const struct ats2851_loader_spi_nor_config *config,
                                    struct ats2851_loader_spi_nor *out)
{
    if (!config || !out || !config->geometry || !config->bus.read || !config->poll_attempts)
        return ATS2851_SPI_NOR_INVALID;
    const struct ats2851_nor_info *geometry = config->geometry;
    uint32_t capacity = geometry->capacity_bytes;
    uint32_t page = geometry->page_bytes;
    if (!capacity || geometry->address_mode > ATS2851_NOR_THREE_OR_FOUR_BYTES ||
        (config->write && (!page || (page & (page - 1)) || page > capacity || page > ADDRESS_LIMIT)))
        return ATS2851_SPI_NOR_INVALID;

    *out = (struct ats2851_loader_spi_nor) {
        .io = {out, read_array, config->write ? erase_array : 0, config->write ? program_page : 0},
        .bus = config->bus, .write = config->write, .poll_wait = config->poll_wait,
        .poll_attempts = config->poll_attempts, .page_bytes = page,
        .limit = capacity < ADDRESS_LIMIT ? capacity : ADDRESS_LIMIT,
    };
    for (unsigned i = 0; i < 4; ++i) out->erase[i] = geometry->erase[i];
    return 0;
}
