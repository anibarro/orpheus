//! ADC frame rate bounds from Timer1-bracketed DMA progress.

use crate::timer::rate;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u32,
    pub before: u32,
    pub frames: u32,
    pub after: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub version: u32,
    pub frames: u32,
    pub timer_min_ticks: u32,
    pub timer_max_ticks: u32,
    pub min_hz: u64,
    pub max_hz: u64,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid = 1,
    TimerWindow = 3,
    FrameDelta = 4,
    CaptureChanged = 5,
}

/// Bound the rate of whole interleaved PCM frames from two snapshots in
/// the same contiguous capture. Keep the clocks steady and take samples
/// less than half a wrap apart on Timer1 and on the frame counter.
pub fn estimate(start: Snapshot, end: Snapshot, timer_hz: u32) -> Result<Bounds, Error> {
    if start.generation != end.generation {
        return Err(Error::CaptureChanged);
    }
    // The common estimator takes an up-counting reference.
    let rate = rate::estimate_ticks(
        [start.before.wrapping_neg(), start.after.wrapping_neg()],
        [end.before.wrapping_neg(), end.after.wrapping_neg()],
        end.frames.wrapping_sub(start.frames),
        timer_hz,
    )
    .map_err(|error| match error {
        rate::Error::Invalid => Error::Invalid,
        rate::Error::ReferenceWindow => Error::TimerWindow,
        rate::Error::TimerDelta => Error::FrameDelta,
    })?;
    Ok(Bounds {
        version: 1,
        frames: rate.timer_ticks,
        timer_min_ticks: rate.reference_min_ticks,
        timer_max_ticks: rate.reference_max_ticks,
        min_hz: rate.min_hz,
        max_hz: rate.max_hz,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_contiguous_capture_across_frame_and_timer_wrap() {
        let start = Snapshot { generation: 7, before: 10, frames: u32::MAX - 31, after: 6 };
        let end = Snapshot {
            generation: 7,
            before: 10u32.wrapping_sub(2_400_000),
            frames: start.frames.wrapping_add(4410),
            after: 6u32.wrapping_sub(2_400_000),
        };
        assert_eq!(
            estimate(start, end, 24_000_000),
            Ok(Bounds {
                version: 1,
                frames: 4410,
                timer_min_ticks: 2_399_995,
                timer_max_ticks: 2_400_005,
                min_hz: 44_089,
                max_hz: 44_111,
            })
        );
        assert_eq!(
            estimate(start, Snapshot { generation: 8, ..end }, 24_000_000),
            Err(Error::CaptureChanged)
        );
        assert_eq!(
            estimate(start, Snapshot { frames: start.frames, ..end }, 24_000_000),
            Err(Error::FrameDelta)
        );
        assert_eq!(estimate(end, start, 24_000_000), Err(Error::TimerWindow));
    }
}
