#ifndef ATS2851_ADC_FIFO_PROBE_H
#define ATS2851_ADC_FIFO_PROBE_H

#include <stdint.h>

enum ats2851_adc_fifo_status {
    ATS2851_ADC_FIFO_OK = 0,
    ATS2851_ADC_FIFO_INVALID = -1,
    ATS2851_ADC_FIFO_CLOCK_DISABLED = -2,
    ATS2851_ADC_FIFO_UNPREPARED = -3,
    ATS2851_ADC_FIFO_UNSUPPORTED_RATE = -4,
    ATS2851_ADC_FIFO_NO_PLL = -5,
    ATS2851_ADC_FIFO_ACTIVE = -6,
    ATS2851_ADC_FIFO_PLL_UNSTABLE = -7,
    ATS2851_ADC_FIFO_CLOCK_WRITE_FAILED = -8,
    ATS2851_ADC_FIFO_CLOCK_RESTORE_FAILED = -9,
    ATS2851_ADC_CHANNELS_ACTIVE = -10,
    ATS2851_ADC_CHANNEL_WRITE_FAILED = -11,
    ATS2851_ADC_ANALOG_WRITE_FAILED = -12,
    ATS2851_ADC_ANALOG_RESTORE_FAILED = -13,
    ATS2851_ADC_ANALOG_CLOCKS_ENABLED = -14,
};

enum ats2851_adc_channel_mask {
    ATS2851_ADC_CHANNELS_OFF = 0,
    ATS2851_ADC_CHANNEL_FIRST = 1,
    ATS2851_ADC_CHANNEL_SECOND = 2,
    ATS2851_ADC_CHANNELS_BOTH = 3,
};

struct ats2851_adc_registers {
    uint32_t pll0;
    uint32_t pll1;
    uint32_t adc_clock;
    uint32_t digital_control;
    uint32_t fifo_control;
    uint32_t status;
};

struct ats2851_adc_clock_config {
    uint32_t pll_address;
    uint32_t write_pll;
    uint32_t pll_control;
    uint32_t adc_clock;
};

struct ats2851_adc_fifo_v1 {
    uint32_t version;
    /* If the ADC gate is off, only the PLL and ADC clock words are populated. */
    int32_t (*snapshot)(struct ats2851_adc_registers *out);
    /* Computes a plan for the supplied register values. Does no MMIO. */
    int32_t (*plan_clock)(uint32_t sample_rate, uint32_t pll0, uint32_t pll1,
                          uint32_t adc_clock, struct ats2851_adc_clock_config *out);
    int32_t (*prepare_dma)(void);
    int32_t (*enable_dma_requests)(void);
    int32_t (*stop)(void);
};

struct ats2851_adc_analog_registers {
    uint32_t adc_clock;
    uint32_t first_control;
    uint32_t second_control;
    uint32_t input_control;
    uint32_t control;
    uint32_t common_analog_control;
};

struct ats2851_adc_analog_v1 {
    uint32_t version;
    /* The ADC module gate must be on. Populates out only on success. */
    int32_t (*snapshot)(struct ats2851_adc_analog_registers *out);
    /* Stop both channels before changing settings. Use a stable source to
     * enable the FIR, CIC and analog ADC clocks. Pass 1 to enable or 0 to clear. */
    int32_t (*set_clocks)(uint32_t enabled);
    /* Stop both channels. Pass ATS2851_ADC_CHANNEL_FIRST or
     * ATS2851_ADC_CHANNEL_SECOND and a raw gain code from 0 to 15. */
    int32_t (*set_gain)(uint32_t channel, uint32_t code);
};

struct ats2851_adc_input_controls {
    uint32_t input_control;
    uint32_t control;
};

struct ats2851_adc_analog_config {
    uint32_t channels;
    uint32_t sample_rate_hz;
    uint32_t first_gain;
    uint32_t second_gain;
    struct ats2851_adc_input_controls routing;
    uint32_t common_analog_control;
};

const struct ats2851_adc_fifo_v1 *ats2851_probe_adc_fifo_api(void);
const struct ats2851_adc_analog_v1 *ats2851_probe_adc_analog_api(void);

/* Compute the AGPTEK reference's ADC input settings. Pass the two initial
 * control words and the reference's logical source codes. The reference
 * clears these registers at shutdown. Does no MMIO and only updates the
 * supplied words when both codes are valid. */
int32_t ats2851_probe_adc_plan_routes(uint32_t first, uint32_t second,
                                     struct ats2851_adc_input_controls *controls);

/* Stop DMA, the FIFO, the digital channels and the analog path clocks. The
 * ADC module gate and a stable clock source at sample_rate_hz are required.
 * Supply complete board routing and common control words. Capture starts
 * separately. Keep capture stopped after an analog restore failure. */
int32_t ats2851_probe_adc_configure_analog(const struct ats2851_adc_analog_config *config);

/* The FIFO, analog capture and DMA must be stopped. Own both PLL controls
 * and the ADC clock. Return one from wait_stable when the selected PLL is
 * stable, or zero at the deadline. Keep the clock configuration exclusive
 * after CLOCK_RESTORE_FAILED until its state has been verified. */
int32_t ats2851_probe_adc_apply_clock(uint32_t sample_rate, void *context,
                                     uint32_t (*wait_stable)(void *, uint32_t pll_address));

/* Configure the analog inputs and arm the FIFO and DMA before enabling channels. */
int32_t ats2851_probe_adc_set_channels(uint32_t mask);

#endif
