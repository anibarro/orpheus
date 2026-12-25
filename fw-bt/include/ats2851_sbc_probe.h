#ifndef ATS2851_SBC_PROBE_H
#define ATS2851_SBC_PROBE_H

#include <stdint.h>

enum ats2851_sbc_probe_status {
    ATS2851_SBC_OK = 0,
    ATS2851_SBC_INVALID = 1,
    ATS2851_SBC_ENCODE_FAILED = 2,
    ATS2851_SBC_COUNT_STOPPED = 3,
};

struct ats2851_sbc_bench_config {
    uint32_t sample_rate_hz;
    uint32_t channels;
    uint32_t preferred_bitpool;
    uint32_t media_mtu;
    uint32_t pcm_samples; /* Interleaved samples across all channels. */
    uint32_t packets;
    uint8_t capabilities[4]; /* The peer's SBC codec information octets. */
};

struct ats2851_sbc_bench_report {
    uint32_t version;
    uint8_t codec_information[4];
    uint32_t packets;
    uint32_t pcm_frames_per_packet;
    uint32_t sbc_frames_per_packet;
    uint32_t packet_bytes;
    uint32_t count_cycles_per_tick;
    uint32_t first_ticks;
    uint32_t min_ticks;
    uint32_t max_ticks;
    uint64_t total_ticks;
    uint32_t last_packet_crc32;
};

/* Reuse the supplied PCM block for 1–64 packets on privileged MIPS32r2.
 * The block must fit one packet of up to 672 bytes and contain no more
 * than 2048 samples. The report is written only on success. */
int32_t ats2851_probe_sbc_bench(const struct ats2851_sbc_bench_config *config,
                               const int16_t *pcm, struct ats2851_sbc_bench_report *out);

#endif
