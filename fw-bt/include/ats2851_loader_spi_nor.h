#ifndef ATS2851_LOADER_SPI_NOR_H
#define ATS2851_LOADER_SPI_NOR_H

#include "ats2851_loader_bond_nor.h"

#define ATS2851_SPI_NOR_VERIFY_BYTES 256u

struct ats2851_loader_spi_nor_config {
    const struct ats2851_nor_info *geometry;
    struct ats2851_nor_bus bus;
    /* Send the header and optional data under the same chip select. */
    int32_t (*write)(void *, const uint8_t *, uint32_t, const uint8_t *, uint32_t);
    void (*poll_wait)(void *context);
    uint32_t poll_attempts;
};

enum ats2851_loader_spi_nor_status {
    ATS2851_SPI_NOR_INVALID = -1,
    ATS2851_SPI_NOR_TRANSFER = -2,
    ATS2851_SPI_NOR_BUSY = -3,
    ATS2851_SPI_NOR_WRITE_LATCH = -4,
    ATS2851_SPI_NOR_REJECTED = -5,
};

struct ats2851_loader_spi_nor {
    struct ats2851_loader_nor_io io;
    struct ats2851_nor_bus bus;
    int32_t (*write)(void *, const uint8_t *, uint32_t, const uint8_t *, uint32_t);
    void (*poll_wait)(void *context);
    uint32_t poll_attempts, limit, page_bytes;
    struct ats2851_nor_erase_type erase[4];
};

/* Supply a verified single-lane, three-byte NOR bus using status register
 * 1 bits 0 (busy) and 1 (write enabled). Board transfers must terminate
 * each command with chip select deasserted, including after an error.
 * Supply the chip's status-read budget per wait and a bounded poll_wait
 * when spacing the status reads.
 * The read interface is available with a null write callback. Array reads
 * verify the result with a second pass in chunks of up to 256 bytes using
 * 32-byte-aligned stack scratch. Discard the destination on error. Erase
 * handles the reported 4/32/64 KiB types using 20h/52h/D8h respectively.
 * Check the erase type against the sector map when allocating the banks.
 *
 * Execute write callers, transfers, poll hooks and permitted interrupt
 * handlers from RAM or independent memory. A timeout or bus fault may
 * leave the chip busy or write-enabled. Establish array readiness before
 * resuming code mapped from that device. Keep out & its bus context live
 * and stable. */
int32_t ats2851_loader_spi_nor_init(const struct ats2851_loader_spi_nor_config *config,
                                    struct ats2851_loader_spi_nor *out);

/* Use the configured poll budget to confirm that BUSY has cleared. With
 * a write callback, also clear and verify any remaining write-enable latch.
 * An incomplete read that leaves the status byte unwritten uses a busy poll.
 * Call from resident code while holding exclusive access to the flash. */
int32_t ats2851_loader_spi_nor_wait_ready(const struct ats2851_loader_spi_nor *nor);

#endif
