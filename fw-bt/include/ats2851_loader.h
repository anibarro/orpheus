#ifndef ATS2851_LOADER_H
#define ATS2851_LOADER_H

#include <stdint.h>

struct ats2851_module_v1;

/* XIP image only. Call with a live o32 stack and both linked regions
 * mapped. Initializes only the linked writable segment and returns the
 * module table. Call once before using any runtime entry, with runtime
 * callbacks and interrupts that use the image disabled. */
const struct ats2851_module_v1 *ats2851_xip_start(void);

/* Link loader/cache.S into established loader code. Call in privileged
 * MIPS32r2 context after CPU writes through the same executable alias.
 * Keep running code and exception handlers outside the affected cache lines.
 * Returns 1 for a null nonempty or wrapping range, 0 otherwise. */
int32_t ats2851_loader_sync_code(const void *base, uint32_t bytes);

/* Read the primary data cache line size in privileged MIPS32r2 context.
 * Returns 0 for no primary data cache or -1 for unknown geometry. */
int32_t ats2851_loader_data_cache_line_bytes(void);

/* Write back and invalidate the primary data cache for a mapped receive
 * buffer. Align its address and size to whole cache lines. Use the CPU
 * data alias for the ring and handle any outer cache on the board.
 * Call on the entire ring before arming DMA, then on a completed half
 * before reading it. Keep CPU writes out of the ring while DMA owns it.
 * Returns 1 for a null nonempty, wrapping or unaligned range, 2 for
 * unknown geometry, and 0 for success or an empty range. */
int32_t ats2851_loader_dma_rx_sync(const void *base, uint32_t bytes);

/* Link loader/stack.S into the MIPS32r2 loader. Call an o32 entry with
 * context on a writable downward-growing stack and return its result.
 * Reserve a stack disjoint from the live caller stack and data. Align
 * its base and length to 16 bytes. Allow at least 16 bytes for the o32
 * argument area plus room for the entry, its callees and any IRQ frames
 * that use the same stack. Use normal returns and exclusive stack access.
 * Returns -1 for malformed arguments or overlap with the current frame.
 * The board owns interrupt state and stack sizing. */
int32_t ats2851_loader_call_on_stack(void *base, uint32_t bytes,
                                     int32_t (*entry)(void *), void *context);

#endif
