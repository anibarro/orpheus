//! Timer1 frequency bounds from two snapshots bracketed by a reference clock.

const HALF_WRAP: u32 = 1 << 31;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub before: u32,
    pub timer1: u32,
    pub after: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub version: u32,
    pub timer_ticks: u32,
    pub reference_min_ticks: u32,
    pub reference_max_ticks: u32,
    pub min_hz: u64,
    pub max_hz: u64,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid = 1,
    ReferenceWindow = 3,
    TimerDelta = 4,
}

/// Use a verified reference frequency to bound Timer1's rate. Keep both
/// clocks running steadily throughout a span shorter than half of either
/// counter period. The reference counts up, and Timer1 counts down.
pub fn estimate(start: Snapshot, end: Snapshot, reference_hz: u32) -> Result<Bounds, Error> {
    estimate_ticks(
        [start.before, start.after],
        [end.before, end.after],
        start.timer1.wrapping_sub(end.timer1),
        reference_hz,
    )
}

pub(crate) fn estimate_ticks(
    [start_before, start_after]: [u32; 2],
    [end_before, end_after]: [u32; 2],
    timer_ticks: u32,
    reference_hz: u32,
) -> Result<Bounds, Error> {
    if reference_hz == 0 {
        return Err(Error::Invalid);
    }
    let outer = end_after.wrapping_sub(start_before);
    let inner = end_before.wrapping_sub(start_after);
    let first = start_after.wrapping_sub(start_before);
    let second = end_after.wrapping_sub(end_before);
    if outer >= HALF_WRAP
        || inner < 2
        || u64::from(first) + u64::from(inner) + u64::from(second) != u64::from(outer)
    {
        return Err(Error::ReferenceWindow);
    }
    if timer_ticks == 0 || timer_ticks >= HALF_WRAP {
        return Err(Error::TimerDelta);
    }
    // The exact edge could be one tick away from each clock's observed
    // elapsed count. Round the reported frequency bounds outward as well.
    let reference_min_ticks = inner - 1;
    let reference_max_ticks = outer + 1;
    let reference_hz = u64::from(reference_hz);
    let min_hz = u64::from(timer_ticks - 1) * reference_hz / u64::from(reference_max_ticks);
    let max_hz = (u64::from(timer_ticks + 1) * reference_hz).div_ceil(u64::from(reference_min_ticks));
    Ok(Bounds { version: 1, timer_ticks, reference_min_ticks, reference_max_ticks, min_hz, max_hz })
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: Snapshot = Snapshot { before: 0xffff_fff0, timer1: 10, after: 0xffff_fff4 };
    const END: Snapshot = Snapshot {
        before: (0xffff_fff0u32).wrapping_add(100_000),
        timer1: 10u32.wrapping_sub(24_000),
        after: (0xffff_fff4u32).wrapping_add(100_000),
    };

    #[test]
    fn bounds_the_rate_with_read_skew_and_wrap_on_both_clocks() {
        let result = estimate(START, END, 100_000_000).unwrap();
        assert_eq!(result.version, 1);
        assert_eq!(result.timer_ticks, 24_000);
        assert_eq!((result.reference_min_ticks, result.reference_max_ticks), (99_995, 100_005));
        assert_eq!(result.min_hz, 23_997_800);
        assert_eq!(result.max_hz, 24_002_201);
    }

    /// 2026-11-30. Overlapping or reversed samples must not look like a
    /// long wrap and produce an apparently valid Timer1 frequency.
    #[test]
    fn regress_estimate_rejects_ambiguous_elapsed_counts() {
        assert_eq!(estimate(START, END, 0), Err(Error::Invalid));
        assert_eq!(estimate(END, START, 100), Err(Error::ReferenceWindow));
        let overlap = Snapshot { before: START.after - 1, ..END };
        assert_eq!(estimate(START, overlap, 100), Err(Error::ReferenceWindow));
        let too_close = Snapshot { before: START.after + 1, ..END };
        assert_eq!(estimate(START, too_close, 100), Err(Error::ReferenceWindow));
        let inverted = Snapshot { after: END.before - 1, ..END };
        assert_eq!(estimate(START, inverted, 100), Err(Error::ReferenceWindow));
        for timer1 in [START.timer1, START.timer1 + 1, START.timer1.wrapping_sub(HALF_WRAP)] {
            assert_eq!(estimate(START, Snapshot { timer1, ..END }, 100), Err(Error::TimerDelta));
        }
    }
}
