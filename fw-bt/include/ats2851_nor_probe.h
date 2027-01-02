#ifndef ATS2851_NOR_PROBE_H
#define ATS2851_NOR_PROBE_H

#include <stdint.h>

enum ats2851_nor_status {
    ATS2851_NOR_OK = 0,
    ATS2851_NOR_INVALID_ARGUMENTS = 1,
    ATS2851_NOR_TRANSFER_FAILED = 2,
    ATS2851_NOR_NO_IDENTIFICATION = 3,
    ATS2851_NOR_NO_SFDP = 4,
    ATS2851_NOR_INVALID_SFDP = 5,
    ATS2851_NOR_RANGE = 6,
    ATS2851_NOR_ADDRESS_MODE = 7,
    ATS2851_NOR_CAPTURE_MORE = 8,
    ATS2851_NOR_CAPTURE_BUSY = 9,
    ATS2851_NOR_CAPTURE_SINK_FAILED = 10,
    ATS2851_NOR_CAPTURE_MISMATCH = 11,
};

#define ATS2851_NOR_MAX_READ_BYTES 4096u

enum ats2851_nor_address_mode {
    ATS2851_NOR_THREE_BYTES = 0,
    ATS2851_NOR_THREE_OR_FOUR_BYTES = 1,
    ATS2851_NOR_FOUR_BYTES = 2,
};

struct ats2851_nor_bus {
    void *context;
    /* Drive the command and receive data under one chip-select assertion. Return zero on success. */
    int32_t (*read)(void *context, const uint8_t *command, uint32_t command_bytes,
                    uint8_t *data, uint32_t data_bytes);
};

struct ats2851_nor_erase_type {
    uint32_t bytes;
    uint32_t opcode;
};

struct ats2851_nor_info {
    uint32_t jedec_id;
    uint32_t capacity_bytes;
    uint32_t page_bytes;
    uint32_t address_mode;
    uint32_t sector_map_present;
    struct ats2851_nor_erase_type erase[4];
};

int32_t ats2851_probe_nor_info(const struct ats2851_nor_bus *bus, struct ats2851_nor_info *info);

/* Read a block with opcode 0x03. The flash must be in three-byte address
 * mode. On transfer failure, discard the destination contents and retry
 * after the loader has recovered the bus. */
int32_t ats2851_probe_nor_read(const struct ats2851_nor_bus *bus, const struct ats2851_nor_info *info,
                              uint32_t address, uint8_t *data, uint32_t bytes);

struct ats2851_nor_capture {
    uint32_t next; /* First flash byte still awaiting acceptance. */
    uint32_t end, pending, buffer_bytes;
    uint8_t *buffer;
    const struct ats2851_nor_info *info;
};

/* Validate the whole requested span before reading. Keep the cursor,
 * geometry and 1..4096-byte buffer live and disjoint. Init owns the
 * buffer through the capture. Read next for checkpointing and use init
 * to start at a checkpoint. Keep the other fields private to the probe. */
int32_t ats2851_probe_nor_capture_init(const struct ats2851_nor_info *info,
                                      uint32_t offset, uint32_t bytes,
                                      uint8_t *buffer, uint32_t buffer_bytes,
                                      struct ats2851_nor_capture *out);

/* Process one block. The sink returns positive after accepting the whole
 * block at its supplied flash offset, zero for busy, or negative on error.
 * Only positive advances next. Retry busy or error with the same cursor
 * to deliver the staged block again. A transfer failure restarts the read
 * at next after bus recovery. Serialize calls and keep the flash stable.
 * OK means complete. MORE means another block remains after acceptance. */
int32_t ats2851_probe_nor_capture_step(struct ats2851_nor_capture *capture,
                                      const struct ats2851_nor_bus *bus, void *context,
                                      int32_t (*sink)(void *, uint32_t, const uint8_t *, uint32_t));

/* Use this entry throughout a verified capture. Before offering each new
 * block, reread it in chunks of up to 256 bytes into differently filled
 * scratch storage. CAPTURE_MISMATCH leaves next at the same offset and
 * offers nothing to the sink. The internal scratch uses 32-byte alignment. */
int32_t ats2851_probe_nor_capture_step_verified(struct ats2851_nor_capture *capture,
                                               const struct ats2851_nor_bus *bus, void *context,
                                               int32_t (*sink)(void *, uint32_t, const uint8_t *, uint32_t));

struct ats2851_reference_nor {
    const void *device;
    int32_t (*read)(const void *, uint32_t, uint8_t *, uint32_t);
    uint32_t capacity_bytes;
};

enum ats2851_reference_nor_status {
    ATS2851_REFERENCE_NOR_OK = 0,
    ATS2851_REFERENCE_NOR_INVALID = -1,
    ATS2851_REFERENCE_NOR_RANGE = -2,
    ATS2851_REFERENCE_NOR_DRIVER = -3,
    ATS2851_REFERENCE_NOR_MISMATCH = -4,
};

/* Array-only SPI callback for a board-verified reference flash device and
 * read slot. Supply its binding as context. Each driver call reads up to
 * 256 bytes. The callback reads each chunk twice with different fills
 * and compares the copies. Discard the destination after an error.
 * Verify the capacity independently and serialize use of the device. */
int32_t ats2851_probe_nor_reference_read(void *context, const uint8_t *command, uint32_t command_bytes,
                                          uint8_t *data, uint32_t bytes);

struct ats2851_nor_mapping_request {
    uint32_t cpu_address;
    uint32_t bytes;
    uint32_t flash_offset; /* Start of the board-verified allowed flash range. */
    uint32_t flash_bytes;
};

struct ats2851_nor_mapping {
    uint32_t slot;
    uint32_t window_base;         /* Base encoded in the mapping register. */
    uint32_t window_bytes;
    uint32_t mapped_flash_offset; /* Flash offset corresponding to window_base. */
    uint32_t flash_offset;        /* First flash byte for the requested span. */
    uint32_t flash_bytes;         /* Span through the last requested data byte. */
    uint32_t interleaved;         /* Two extra bytes between each 32 data bytes. */
};

/* Resolve through the verified reference mapping registers. Keep the
 * registers stable during the call. read_word only reads the requested
 * register. Returns 0 on success, -1 for invalid arguments, -2 if
 * unmapped, -3 if the span crosses a mapping, or -4 if its physical
 * bytes are outside the allowed range. Errors leave the report untouched.
 * A raw XIP blob requires interleaved=0. */
int32_t ats2851_probe_nor_mapping(void *context, uint32_t (*read_word)(void *, uint32_t),
                                  const struct ats2851_nor_mapping_request *request,
                                  struct ats2851_nor_mapping *out);

enum ats2851_nor_compare_status {
    ATS2851_NOR_COMPARE_OK = 0,
    ATS2851_NOR_COMPARE_INVALID = -1,
    ATS2851_NOR_COMPARE_UNMAPPED = -2,
    ATS2851_NOR_COMPARE_SPLIT = -3,
    ATS2851_NOR_COMPARE_OUTSIDE_FLASH = -4,
    ATS2851_NOR_COMPARE_INTERLEAVED = -5,
    ATS2851_NOR_COMPARE_ARRAY_READ = -6,
    ATS2851_NOR_COMPARE_MAPPED_READ = -7,
    ATS2851_NOR_COMPARE_CHANGED = -8,
    ATS2851_NOR_COMPARE_MISMATCH = -9,
    ATS2851_NOR_COMPARE_ADDRESS_MODE = -10,
};

struct ats2851_nor_compare_io {
    void *context;
    uint32_t (*read_word)(void *, uint32_t);
    int32_t (*read_mapped)(void *, uint32_t, uint8_t *, uint32_t);
};

struct ats2851_nor_comparison {
    struct ats2851_nor_mapping mapping;
    uint32_t matched_bytes;
    uint32_t mapped_byte, array_byte; /* First unequal pair on MISMATCH. */
};

/* Compare up to 4 KiB in a linear window. Use board-verified callbacks and
 * an uncached mapped read where available. The array callback restores the
 * window before returning, and read_mapped returns zero for a complete copy.
 * Serialize access and keep flash contents stable. OK and MISMATCH publish
 * the report. The first mismatch is at request->cpu_address + matched_bytes. */
int32_t ats2851_probe_nor_compare(const struct ats2851_nor_bus *bus,
                                  const struct ats2851_nor_info *info,
                                  const struct ats2851_nor_compare_io *io,
                                  const struct ats2851_nor_mapping_request *request,
                                  struct ats2851_nor_comparison *out);

enum ats2851_nor_boot_status {
    ATS2851_NOR_BOOT_OK = 0,
    ATS2851_NOR_BOOT_INVALID = -1,
    ATS2851_NOR_BOOT_RANGE = -2,
    ATS2851_NOR_BOOT_CHANGED = -3,
};

struct ats2851_nor_boot_range {
    uint32_t base;
    uint32_t bytes;
};

struct ats2851_nor_boot_request {
    struct ats2851_nor_boot_range descriptor;
    struct ats2851_nor_boot_range directory;
};

struct ats2851_nor_boot_report {
    uint32_t version;
    uint32_t descriptor;
    uint32_t directory;
    uint32_t service_54;
    uint32_t service_58;
    uint32_t spi_control;
    uint32_t spi_status;
};

/* Capture the reference chain at 0xc00a0120 and the SPI control and status
 * words at 0xc0110000 and 0xc0110004. Verify these fixed register
 * addresses and provide readable spans for the descriptor and directory.
 * Quiesce updates to the service table. Entry words retain the original
 * instruction-mode bit. The probe reports them using read_word only and
 * publishes out on success. */
int32_t ats2851_probe_nor_boot(void *context, uint32_t (*read_word)(void *, uint32_t),
                               const struct ats2851_nor_boot_request *request,
                               struct ats2851_nor_boot_report *out);

enum ats2851_nor_device_status {
    ATS2851_NOR_DEVICE_OK = 0,
    ATS2851_NOR_DEVICE_INVALID = -1,
    ATS2851_NOR_DEVICE_RANGE = -2,
    ATS2851_NOR_DEVICE_CHANGED = -3,
    ATS2851_NOR_DEVICE_NOT_FOUND = -4,
    ATS2851_NOR_DEVICE_AMBIGUOUS = -5,
};

struct ats2851_nor_device_request {
    struct ats2851_nor_boot_range registry;   /* Up to 128 complete 12-byte records. */
    struct ats2851_nor_boot_range image;      /* Mapped configs, names, APIs and public code. */
    struct ats2851_nor_boot_range state;      /* Live driver state. */
    struct ats2851_nor_boot_range operations; /* Readable backend table region. */
};

struct ats2851_nor_device_report {
    uint32_t version;
    uint32_t device, config, name, api, read, state, operations, backend_read;
};

/* Report the unique initialized xspi_nor device through read_word only.
 * Supply verified bounds for the reference registry and all pointer
 * targets. Keep these regions stable during the scan. The report retains
 * the instruction-mode bit on both entries. Verify the board's ABI
 * before using the reported public read slot with a capture binding. */
int32_t ats2851_probe_nor_device(void *context, uint32_t (*read_word)(void *, uint32_t),
                                 const struct ats2851_nor_device_request *request,
                                 struct ats2851_nor_device_report *out);

#endif
