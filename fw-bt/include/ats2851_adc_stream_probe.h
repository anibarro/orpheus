#ifndef ATS2851_ADC_STREAM_PROBE_H
#define ATS2851_ADC_STREAM_PROBE_H

#include <stdint.h>

enum ats2851_adc_stream_status {
    ATS2851_ADC_STREAM_PENDING = 0,
    ATS2851_ADC_STREAM_READY_FIRST = 1,
    ATS2851_ADC_STREAM_READY_SECOND = 2,
    ATS2851_ADC_STREAM_STOP_PENDING = 3,
    ATS2851_ADC_STREAM_STOPPED = 4,
    ATS2851_ADC_STREAM_INVALID = -1,
    ATS2851_ADC_STREAM_OVERRUN = -2,
    ATS2851_ADC_STREAM_CHANNEL_STOPPED = -3,
    ATS2851_ADC_STREAM_BUSY = -4,
    ATS2851_ADC_STREAM_COPY_FAILED = -5,
};

struct ats2851_adc_stream_config {
    uint32_t channel;
    uint32_t destination; /* DMA bus address. */
    uint32_t frames;      /* Total frames over both halves. */
    uint32_t channels;
    uint32_t generation;  /* Capture interval assigned at start. */
};

struct ats2851_adc_stream_copy {
    void *context;
    /* DMA-safe copy of half 0 or 1 to separate staging memory. */
    void (*copy)(void *context, uint32_t half, uint32_t bytes, uint32_t generation);
};

struct ats2851_adc_stream_v1 {
    uint32_t version;
    uint32_t state_bytes;
    uint32_t state_align;
    /* Start in fresh storage or after observing STOPPED on the previous ring. */
    int32_t (*start)(void *state, const struct ats2851_adc_stream_config *config);
    /* Publish the staged copy only on READY_FIRST or READY_SECOND. */
    int32_t (*poll)(void *state, const struct ats2851_adc_stream_copy *copy);
    int32_t (*request_stop)(void *state);
};

const struct ats2851_adc_stream_v1 *ats2851_probe_adc_stream_api(void);

/* Return zero after synchronizing and copying the full half. COPY_FAILED
 * invalidates staging and starts shutdown. Poll to STOPPED. */
int32_t ats2851_probe_adc_stream_poll_checked(void *state, void *context,
                                              int32_t (*copy)(void *, uint32_t, uint32_t, uint32_t));

enum ats2851_adc_stream_rate_status {
    ATS2851_ADC_STREAM_RATE_OK = 0,
    ATS2851_ADC_STREAM_RATE_INVALID = 1,
    ATS2851_ADC_STREAM_RATE_TIMER_DISABLED = 2,
    ATS2851_ADC_STREAM_RATE_TIMER_WINDOW = 3,
    ATS2851_ADC_STREAM_RATE_FRAME_DELTA = 4,
    ATS2851_ADC_STREAM_RATE_CAPTURE_CHANGED = 5,
    ATS2851_ADC_STREAM_RATE_RETRY = 6,
};

struct ats2851_adc_stream_rate_snapshot {
    uint32_t generation, before, frames, after;
};

struct ats2851_adc_stream_rate_bounds {
    uint32_t version, frames, timer_min_ticks, timer_max_ticks;
    uint64_t min_hz, max_hz;
};

/* Sample during an active capture, serialized with polling and shutdown.
 * read_word supplies verified DMA and Timer1 reads. Service pending DMA
 * events before retrying an ambiguous sample. */
int32_t ats2851_probe_adc_stream_rate_sample(
    const void *state, void *context, uint32_t (*read_word)(void *, uint32_t),
    struct ats2851_adc_stream_rate_snapshot *out);

/* Use one contiguous capture and its measured Timer1 frequency. Keep
 * the clocks steady and take snapshots less than half a wrap apart.
 * The result bounds the average rate of whole interleaved frames
 * delivered by DMA. Both operations publish out on success. */
int32_t ats2851_probe_adc_stream_rate_estimate(
    const struct ats2851_adc_stream_rate_snapshot *start,
    const struct ats2851_adc_stream_rate_snapshot *end, uint32_t timer_hz,
    struct ats2851_adc_stream_rate_bounds *out);

#endif
