#ifndef ATS2851_LOADER_NOR_HEX_H
#define ATS2851_LOADER_NOR_HEX_H

#include <stdint.h>

#define ATS2851_NOR_HEX_RECORD_BYTES 64u

/* Caller-owned storage. Keep fields private to the encoder. */
struct ats2851_loader_nor_hex {
    void *context;
    int32_t (*write)(void *, const uint8_t *, uint32_t);
    uint32_t accepted, next, block_end, end, bank;
    uint32_t sent, length, finished;
    uint8_t line[12 + 2 * ATS2851_NOR_HEX_RECORD_BYTES];
};

/* Bind an output stream to one nonempty three-byte-addressed NOR span.
 * write returns the number of bytes appended, zero for busy, or a negative
 * result when none were appended. Keep the stream exclusive and ordered. */
int32_t ats2851_loader_nor_hex_init(struct ats2851_loader_nor_hex *out,
                                    uint32_t offset, uint32_t bytes, void *context,
                                    int32_t (*write)(void *, const uint8_t *, uint32_t));

/* Pass as the NOR capture sink with the initialized encoder as context.
 * It writes at most once per call. Retry a busy or failed write with the
 * same stream and staged capture block. */
int32_t ats2851_loader_nor_hex_sink(void *context, uint32_t offset,
                                    const uint8_t *data, uint32_t bytes);

/* Call after capture returns OK. Retry on zero (busy) or a negative output
 * error. A positive result means the EOF record has been written. */
int32_t ats2851_loader_nor_hex_finish(struct ats2851_loader_nor_hex *hex);

#endif
