//! Stage stable ADC DMA halves for the Bluetooth module.

use super::dma::{Channel, Cyclic, Half, Registers, StreamPoll, Transfer};
use super::fifo::{self, Channels};
use super::{ADC_CLOCK, analog};
use crate::module::{Capture, Module};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    Inactive,
    InvalidBuffer,
    Busy,
    CaptureGap,
    AdcUnavailable,
    StopPending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    Submitted(usize),
    Backpressure { accepted: usize, remaining: usize },
    Overrun,
    ChannelStopped,
    CopyFailed,
    AdcStopFailed,
    StopPending,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Adc {
    External,
    Running,
    Stopping,
    Stopped,
}

struct Active {
    dma: Cyclic,
    capture: Capture,
    half_samples: usize,
    submitted: usize,
    adc: Adc,
}

impl Active {
    fn submit(&mut self, module: &mut Module, staging: &[i16]) -> Poll {
        let count = module.submit_capture(self.capture, &staging[self.submitted..]).unwrap_or_default();
        self.submitted += count;
        let remaining = staging.len() - self.submitted;
        if remaining == 0 {
            Poll::Submitted(count)
        } else {
            Poll::Backpressure { accepted: count, remaining }
        }
    }

    fn request_stop(&mut self, registers: &mut impl Registers) -> bool {
        self.submitted = self.half_samples;
        if matches!(self.adc, Adc::Running | Adc::Stopping) {
            self.adc = if fifo::quiesce(registers) { Adc::Stopped } else { Adc::Stopping };
        }
        self.dma.request_stop(registers);
        self.adc != Adc::Stopping
    }
}

/// Connect one DMA ring to one module, with up to `N` samples of staging
/// for a single half. The board configures the ADC for the active capture,
/// serializes access, and supplies a DMA bus buffer separate from staging.
/// Keep the bus buffer reserved until `poll` returns `Stopped` and the board
/// has quiesced device writes.
pub struct CaptureDma<const N: usize> {
    staging: [i16; N],
    active: Option<Active>,
    faulted_capture: Option<Capture>,
}

impl<const N: usize> CaptureDma<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self { staging: [0; N], active: None, faulted_capture: None }
    }

    /// The adapter still owns a running or stopping ring.
    #[must_use]
    pub const fn owns_ring(&self) -> bool {
        self.active.is_some()
    }

    /// Continue polling after a completion that reached the foreground
    /// before the DMA counter reloaded.
    #[must_use]
    pub fn reload_pending(&self) -> bool {
        self.active.as_ref().is_some_and(|active| active.dma.reload_pending())
    }

    /// Latest whole-millisecond retry interval strictly before DMA can
    /// reach the completed half again. Zero requests an immediate retry.
    #[must_use]
    pub fn reload_poll_limit_ms(&self) -> Option<u32> {
        let active = self.active.as_ref().filter(|active| active.dma.reload_pending())?;
        let half_frames = active.half_samples as u32 / u32::from(active.capture.channels());
        // The validated transfer byte count bounds half_frames and this product.
        Some((half_frames * 1000 - 1) / active.capture.sample_rate())
    }

    /// A foreground poll must finish shutdown before the ring can be released.
    #[must_use]
    pub fn stop_pending(&self) -> bool {
        self.active.as_ref().is_some_and(|active| active.adc == Adc::Stopping || active.dma.stop_pending())
    }

    /// This interval must be replaced before another ring can be armed.
    #[must_use]
    pub fn requires_capture_gap(&self, capture: Capture) -> bool {
        self.faulted_capture == Some(capture)
    }

    /// Arm a ring of `frames` total interleaved frames for the module's
    /// current capture interval. Call after polling the module's inputs.
    pub fn start(
        &mut self,
        module: &Module,
        channel: Channel,
        destination: u32,
        frames: u32,
        registers: &mut impl Registers,
    ) -> Result<(), StartError> {
        self.start_with_adc(module, channel, destination, frames, None, registers)
    }

    /// Arm DMA, then start the board's configured analog ADC channels.
    /// Supply the mono input or both inputs to match the module's capture.
    /// Hold the ADC gate and all path clocks and serialize the FIFO, ADC,
    /// and DMA. The FIFO and digital channels start disabled. If start
    /// returns `StopPending`, poll to `Stopped` before reusing the ring.
    pub fn start_managed(
        &mut self,
        module: &Module,
        channel: Channel,
        destination: u32,
        frames: u32,
        adc_channels: Channels,
        registers: &mut impl Registers,
    ) -> Result<(), StartError> {
        self.start_with_adc(module, channel, destination, frames, Some(adc_channels), registers)
    }

    fn start_with_adc(
        &mut self,
        module: &Module,
        channel: Channel,
        destination: u32,
        frames: u32,
        adc_channels: Option<Channels>,
        registers: &mut impl Registers,
    ) -> Result<(), StartError> {
        if self.active.is_some() {
            return Err(StartError::Busy);
        }
        let capture = module.capture().ok_or(StartError::Inactive)?;
        if self.requires_capture_gap(capture) {
            return Err(StartError::CaptureGap);
        }
        let channels = capture.channels();
        let transfer =
            Transfer::new(channel, destination, frames, channels).ok_or(StartError::InvalidBuffer)?;
        let half_samples = (frames as usize / 2) * usize::from(channels);
        if half_samples > N
            || adc_channels.is_some_and(|mask| (mask as u32).count_ones() != u32::from(channels))
        {
            return Err(StartError::InvalidBuffer);
        }
        if adc_channels.is_some() {
            if !fifo::clock_enabled(registers)
                || fifo::is_enabled(registers)
                || fifo::channels_active(registers)
                || registers.read(ADC_CLOCK) & analog::PATH_CLOCKS != analog::PATH_CLOCKS
            {
                return Err(StartError::AdcUnavailable);
            }
            if channel.is_running(registers) {
                return Err(StartError::Busy);
            }
            fifo::prepare_dma(registers).map_err(|_| StartError::AdcUnavailable)?;
        }
        let Some(dma) = transfer.arm_cyclic(registers) else {
            if adc_channels.is_some() && !fifo::quiesce(registers) {
                return Err(StartError::AdcUnavailable);
            }
            return Err(StartError::Busy);
        };
        let adc = if adc_channels.is_some() { Adc::Running } else { Adc::External };
        let mut active = Active { dma, capture, half_samples, submitted: half_samples, adc };
        if let Some(mask) = adc_channels
            && (!channel.is_running(registers)
                || fifo::enable_dma_requests(registers).is_err()
                || fifo::set_channels(registers, mask).is_err())
        {
            active.request_stop(registers);
            self.active = Some(active);
            self.faulted_capture = Some(capture);
            return Err(StartError::StopPending);
        }
        self.active = Some(active);
        self.faulted_capture = None;
        Ok(())
    }

    /// Copy at most one stable half. Fill the entire staging slice promptly
    /// using the board's cache-coherent DMA access. While a suffix is
    /// retained, check for a DMA fault before retrying it. A valid pending
    /// half waits until staging is free. Counts are samples across channels.
    ///
    /// Service after processing module inputs and when DMA or queue state
    /// advances. On `Overrun` or `ChannelStopped`, wait for `Stopped` and
    /// obtain a fresh capture interval before rearming. The board can
    /// report a known loss with [`Module::report_capture_gap`].
    /// `AdcStopFailed` keeps the managed ring active for shutdown retries.
    #[must_use]
    pub fn poll(
        &mut self,
        module: &mut Module,
        registers: &mut impl Registers,
        copy: impl FnOnce(Half, &mut [i16]),
    ) -> Poll {
        self.poll_checked(module, registers, |half, staging| {
            copy(half, staging);
            true
        })
    }

    /// Report `false` if cache synchronization or copying fails. This
    /// discards the staging buffer, stops capture, and requires a fresh
    /// module capture interval before rearming.
    #[must_use]
    pub fn poll_checked(
        &mut self,
        module: &mut Module,
        registers: &mut impl Registers,
        copy: impl FnOnce(Half, &mut [i16]) -> bool,
    ) -> Poll {
        let Some(active) = &mut self.active else { return Poll::Stopped };
        if (active.adc == Adc::Stopping || module.capture() != Some(active.capture))
            && !active.request_stop(registers)
        {
            return Poll::AdcStopFailed;
        }
        let staging = &mut self.staging[..active.half_samples];
        let progress = if active.submitted < staging.len() {
            match active.dma.check_backpressure(registers) {
                Ok(()) => return active.submit(module, staging),
                Err(fault) => fault,
            }
        } else {
            active.dma.poll_checked(registers, |half, _| copy(half, staging))
        };
        match progress {
            StreamPoll::Ready(_) => {
                active.submitted = 0;
                active.submit(module, staging)
            }
            StreamPoll::Pending => Poll::Pending,
            StreamPoll::Overrun => {
                self.faulted_capture = Some(active.capture);
                active.request_stop(registers);
                Poll::Overrun
            }
            StreamPoll::ChannelStopped => {
                self.faulted_capture = Some(active.capture);
                active.request_stop(registers);
                Poll::ChannelStopped
            }
            StreamPoll::CopyFailed => {
                self.faulted_capture = Some(active.capture);
                active.request_stop(registers);
                Poll::CopyFailed
            }
            StreamPoll::StopPending => Poll::StopPending,
            StreamPoll::Stopped => {
                self.active = None;
                Poll::Stopped
            }
        }
    }

    /// Discard staged samples and request a DMA stop. Continue polling for
    /// `Stopped` before releasing the bus buffer. Restart a managed ring
    /// with a fresh capture interval.
    pub fn request_stop(&mut self, registers: &mut impl Registers) {
        if let Some(active) = &mut self.active {
            if active.adc != Adc::External {
                self.faulted_capture = Some(active.capture);
            }
            active.request_stop(registers);
        }
    }
}

impl<const N: usize> Default for CaptureDma<N> {
    fn default() -> Self {
        Self::new()
    }
}
