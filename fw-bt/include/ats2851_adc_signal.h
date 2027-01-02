#ifndef ATS2851_ADC_SIGNAL_H
#define ATS2851_ADC_SIGNAL_H

#include <stdint.h>

struct ats2851_adc_channel_stats {
    int64_t sum;
    uint64_t square_sum;
    int32_t min;
    int32_t max;
    uint32_t negative_rail;
    uint32_t positive_rail;
};

struct ats2851_adc_signal_stats {
    uint32_t version;
    uint32_t frames;
    uint32_t channels;
    uint32_t reserved;
    struct ats2851_adc_channel_stats channel[2];
    int64_t cross_product_sum;
};

/* Pass stable, CPU-coherent signed 16-bit little-endian PCM in capture order.
 * Accepts complete mono or stereo frames and returns 0 on success or 1 for
 * invalid arguments. The separate output is written only on success. Mono
 * zeros the second channel record and the cross-product sum. */
int32_t ats2851_probe_adc_signal(const uint8_t *pcm, uint32_t byte_len, uint32_t channels,
                                 struct ats2851_adc_signal_stats *out);

#endif
