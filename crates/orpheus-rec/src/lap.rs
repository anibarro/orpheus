//! The capture ring of two halves: which one is read next, and what was lost
//! when the reader came too late.
//!
//! The DMA goes on writing whatever the reader does. The half that is finished
//! now stays whole for as long as the next one takes: from the moment it is
//! finished the reader has one half's time, and it notices a second finished
//! half as sound lost.

/// The next half for a reader that has taken `taken` halves, `events` having
/// been finished: the count with it taken, and how many were lost before it.
#[must_use]
pub const fn next(events: u32, taken: u32) -> (u32, u32) {
    let waiting = events.wrapping_sub(taken);
    if waiting >= 2 { (events, waiting - 1) } else { (taken.wrapping_add(1), 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Halves lost when nothing runs for `masked` µs from `from` on (µs after
    /// a half was finished; a reader that is otherwise at once).
    fn lost(half: u32, from: u32, masked: u32) -> u32 {
        let (mut taken, mut lost) = (0, 0);
        let (start, end) = (10 * half + from, 10 * half + from + masked);
        for k in 1..40 {
            let done = k * half;
            // It runs when the half is finished, or after the stretch.
            let runs = if (start..end).contains(&done) { end } else { done };
            let events = runs / half;
            if events == taken {
                continue;
            }
            let (t, l) = next(events, taken);
            (taken, lost) = (t, lost + l);
        }
        lost
    }

    /// Found by reading (2026-12-30): a sector of the NOR is erased with every
    /// interrupt masked, 45 ms and more. Since the capture ring went into SRAM3
    /// (halves of 35 ms, 46 before) that cost a recording a half in about one of
    /// four cases, wherever in a half it began. Begun right after a half was
    /// taken (`yoton_bsp::settings::beside_a_capture`), one of up to 69 ms costs nothing.
    #[test]
    fn regress_a_nor_erase_took_a_half_of_a_recording() {
        let (half, old) = (34_830, 46_440);
        let hit = |h: u32, us: u32| (0..h).step_by(100).filter(|&f| lost(h, f, us) > 0).count();
        assert_eq!(hit(old, 45_000), 0);
        assert!((60..120).contains(&hit(half, 45_000)), "{}", hit(half, 45_000));
        for us in (40_000..69_000).step_by(500) {
            assert_eq!(lost(half, 100, us), 0, "{us}");
        }
    }

    #[test]
    fn a_late_reader_goes_on_with_the_last_half() {
        assert_eq!(next(1, 0), (1, 0));
        assert_eq!(next(5, 2), (5, 2));
        assert_eq!(next(1, u32::MAX), (1, 1), "the counts wrap");
        assert_eq!(next(0, u32::MAX), (0, 0));
    }
}
