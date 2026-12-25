#ifndef ATS2851_LOADER_BOND_NOR_H
#define ATS2851_LOADER_BOND_NOR_H

#include "ats2851_module.h"
#include "ats2851_nor_probe.h"

struct ats2851_loader_nor_range {
    uint32_t offset, bytes;
};

struct ats2851_loader_nor_io {
    void *context;
    int32_t (*read)(void *context, uint32_t offset, uint8_t *data, uint32_t bytes);
    int32_t (*erase)(void *context, uint32_t offset, uint32_t bytes, uint32_t opcode);
    int32_t (*program_page)(void *context, uint32_t offset, const uint8_t *data, uint32_t bytes);
};

struct ats2851_loader_bond_nor_config {
    const struct ats2851_nor_info *geometry;
    const struct ats2851_loader_nor_io *io;
    struct ats2851_loader_nor_range allowed;
    const struct ats2851_loader_nor_range *reserved;
    uint32_t reservation_count;
    uint32_t bank[2]; /* Physical erase unit offsets in A, B order. */
    uint32_t erase_index; /* The geometry entry verified for both units. */
};

struct ats2851_loader_bond_nor {
    struct ats2851_bond_flash flash;
    const struct ats2851_loader_nor_io *io;
    uint32_t bank[2], erase_bytes, erase_opcode, page_bytes;
    uint32_t body_bytes, marker_bytes, marker_offset;
};

/* Link loader/bond_nor.c into the loader. Supply the verified NOR geometry,
 * an allowed destination range and any protected ranges, all in physical
 * flash bytes. Verify the erase type for both offsets, including any
 * sector map. The adapter puts the marker on a page beyond the body.
 * Board operations address the physical array and return zero after
 * completion and any busy period.
 * Keep the board's writable code path and IRQ handling safe during NOR
 * busy periods, including execution from mapped flash. Supply both write
 * callbacks or omit both for a read-only binding.
 * Success publishes out->flash for the journal. Keep out and its I/O
 * table live, immovable and immutable during journal access. Invalid
 * input returns -1 and preserves out. */
int32_t ats2851_loader_bond_nor_init(const struct ats2851_loader_bond_nor_config *config,
                                     const struct ats2851_bonds_v2 *bonds,
                                     struct ats2851_loader_bond_nor *out);

struct ats2851_loader_bond_guard {
    void *context;
    int32_t (*acquire)(void *context); /* Quiesce users of the flash mapping. */
    int32_t (*ready)(void *context);   /* Confirm array access is available. */
    int32_t (*release)(void *context); /* Restore mapping and resume its users. */
};

enum ats2851_loader_bond_save_phase {
    ATS2851_LOADER_BOND_SAVE_BEGIN = 0,
    ATS2851_LOADER_BOND_SAVE_WAIT_READY,
    ATS2851_LOADER_BOND_SAVE_RELEASE,
    ATS2851_LOADER_BOND_SAVE_COMPLETE,
};

struct ats2851_loader_bond_save {
    enum ats2851_loader_bond_save_phase phase;
    int32_t journal_status, guard_status;
    /* Inputs bound when the guard is acquired. */
    const struct ats2851_bonds_v2 *bonds;
    void *module;
    const struct ats2851_bond_flash *flash;
    const struct ats2851_loader_bond_guard *guard;
};

enum ats2851_loader_bond_save_status {
    ATS2851_LOADER_BOND_SAVE_INVALID = -1,
    ATS2851_LOADER_BOND_SAVE_GUARD_ERROR = -2,
    ATS2851_LOADER_BOND_SAVE_PENDING = 0,
    ATS2851_LOADER_BOND_SAVE_DONE = 1,
};

/* Start with a zeroed save record. Supply journal code, callbacks and
 * callers that can execute while the flash mapping is unavailable. Match
 * the journal table to the live module build before calling. The runtime
 * save wrapper performs this check before taking the guard. The hooks
 * return 0 for success, positive for pending and negative on error.
 * Pending or failed acquisition leaves original access with the board.
 * Once acquired, keep it held until release succeeds, including on error.
 * Retry the current phase on pending or after resolving a guard error.
 * Keep the original input pointers and tables live through completion.
 * A retry with a different pointer returns INVALID with the save record
 * and guard intact. Serialize access to the module and journal. DONE
 * reports the raw journal result. Start a fresh record for a new save. */
int32_t ats2851_loader_bond_save_step(const struct ats2851_bonds_v2 *bonds, void *module,
                                      const struct ats2851_bond_flash *flash,
                                      const struct ats2851_loader_bond_guard *guard,
                                      struct ats2851_loader_bond_save *save);

#endif
