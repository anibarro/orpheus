use ats2851_prototype::classic::inbox::Inbox;
use ats2851_prototype::module::Module;
use ats2851_prototype::timer::alarm::Alarm;
use core::mem::{align_of, size_of};
use core::ops::Range;

use super::{ram_adc, ram_uart, timer_probe};

const INVALID: i32 = -1;
const TOO_SMALL: i32 = -2;
const OVERLAP: i32 = -3;
const RESERVED: i32 = -4;
const STACK_ALIGN: u32 = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Region {
    pub base: u32,
    pub bytes: u32,
}

impl Region {
    /// Fold the two MIPS direct-map aliases into one address space for
    /// comparisons. Leave other addresses in the loader's address space.
    fn comparable(self) -> Option<Range<u32>> {
        let end = self.base.checked_add(self.bytes)?;
        let (bias, limit) = match self.base {
            0..=0x7fff_ffff => (0, 0x8000_0000),
            0x8000_0000..=0x9fff_ffff => (0x8000_0000, 0xa000_0000),
            0xa000_0000..=0xbfff_ffff => (0xa000_0000, 0xc000_0000),
            _ => (0, u32::MAX),
        };
        (self.bytes != 0 && end <= limit).then(|| (self.base - bias)..(end - bias))
    }
}

#[repr(C)]
pub struct Request {
    pub arena: Region,
    pub image: Region,
    pub stack_bytes: u32,
    pub dma_frames: u32,
    pub adc_mask: u32,
    pub dma_align: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Layout {
    pub bytes_needed: u32,
    pub module: Region,
    pub inbox: Region,
    pub uart: Region,
    pub adc: Region,
    pub dma: Region,
    pub stack: Region,
    pub stack_top: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct TimedLayout {
    pub runtime: Layout,
    pub timer0: Region,
    pub timer1: Region,
}

struct Arena(u32);

impl Arena {
    fn place(&mut self, bytes: u32, align: u32) -> Option<Region> {
        let mask = align - 1;
        let base = self.0.checked_add(mask)? & !mask;
        self.0 = base.checked_add(bytes)?;
        Some(Region { base, bytes })
    }

    fn state<T>(&mut self) -> Option<Region> {
        self.place(size_of::<T>() as u32, align_of::<T>() as u32)
    }
}

fn dma_bytes(request: &Request) -> Option<u32> {
    if request.dma_frames == 0 {
        return (request.adc_mask == 0 && request.dma_align == 0).then_some(0);
    }
    if !matches!(request.adc_mask, 1..=3)
        || !request.dma_frames.is_multiple_of(2)
        || request.dma_align < 2
        || !request.dma_align.is_power_of_two()
    {
        return None;
    }
    let half_samples = (request.dma_frames / 2).checked_mul(request.adc_mask.count_ones())?;
    if half_samples > ram_adc::HALF_SAMPLES as u32 || (half_samples * 2) & (request.dma_align - 1) != 0 {
        return None;
    }
    Some(half_samples * 4)
}

fn plan(request: &Request, ring_bytes: u32, timed: bool) -> Option<TimedLayout> {
    let mut arena = Arena(request.arena.base);
    let module = arena.state::<Module>()?;
    let inbox = arena.state::<Inbox>()?;
    let uart = arena.state::<ram_uart::State>()?;
    let (adc, dma) = if ring_bytes == 0 {
        (Region::default(), Region::default())
    } else {
        (arena.state::<ram_adc::State>()?, arena.place(ring_bytes, request.dma_align)?)
    };
    let (timer0, timer1) = if timed {
        (arena.state::<Alarm>()?, arena.state::<timer_probe::State>()?)
    } else {
        (Region::default(), Region::default())
    };
    let stack = arena.place(request.stack_bytes.checked_next_multiple_of(STACK_ALIGN)?, STACK_ALIGN)?;
    let stack_top = arena.0;
    let bytes_needed = stack_top - request.arena.base;
    let runtime = Layout { bytes_needed, module, inbox, uart, adc, dma, stack, stack_top };
    Some(TimedLayout { runtime, timer0, timer1 })
}

fn overlaps(a: &Range<u32>, b: &Range<u32>) -> bool {
    a.start < b.end && b.start < a.end
}

#[cfg(ats2851_xip)]
fn linked_flash() -> Option<Range<u32>> {
    unsafe extern "C" {
        static ATS2851_FLASH_BASE: u8;
        static __ats2851_xip_flash_end: u8;
    }
    // These linker symbols are addresses, including the flash copy of writable data.
    let base = (&raw const ATS2851_FLASH_BASE).addr() as u32;
    let end = (&raw const __ats2851_xip_flash_end).addr() as u32;
    Region { base, bytes: end.checked_sub(base)? }.comparable()
}

fn plan_checked(request: &Request, reserved: &[Region], timed: bool) -> Option<(TimedLayout, i32)> {
    if request.arena.base == 0 || request.image.base == 0 || request.stack_bytes == 0 {
        return None;
    }
    let arena = request.arena.comparable()?;
    let image = request.image.comparable()?;
    let ring_bytes = dma_bytes(request)?;
    let layout = plan(request, ring_bytes, timed)?;
    let needed = layout.runtime.bytes_needed;
    let used = arena.start..arena.start + needed.min(request.arena.bytes);
    let conflicts_with = |protected| overlaps(&protected, &image) || overlaps(&protected, &used);
    #[cfg(ats2851_xip)]
    let mut conflicts = conflicts_with(linked_flash()?);
    #[cfg(not(ats2851_xip))]
    let mut conflicts = false;
    for region in reserved {
        conflicts |= conflicts_with(region.comparable()?);
    }
    let status = if needed > request.arena.bytes {
        TOO_SMALL
    } else if overlaps(&used, &image) {
        OVERLAP
    } else if conflicts {
        RESERVED
    } else {
        0
    };
    Some((layout, status))
}

/// Plan disjoint working storage without accessing the proposed memory.
///
/// # Safety
/// The request and report are aligned and disjoint. The request is live
/// and initialized. The caller exclusively owns writable report storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_layout(request: *const Request, out: *mut Layout) -> i32 {
    // SAFETY: this entry requires the same request and report and supplies no reservations.
    unsafe { check_and_report(request, core::ptr::null(), 0, out) }
}

/// Check a planned working arena and writable image against board-owned reservations.
///
/// # Safety
/// The request and report are aligned and disjoint. The request and the
/// `count` reservation records are live and immutable throughout the call.
/// The caller owns writable report storage disjoint from both inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_layout_checked(
    request: *const Request,
    reserved: *const Region,
    count: u32,
    out: *mut Layout,
) -> i32 {
    // SAFETY: the entry's caller supplies the request, reservations, and exclusive report.
    unsafe { check_and_report(request, reserved, count, out) }
}

/// Check a layout with storage for the Timer0 alarm and Timer1 clock.
///
/// # Safety
/// Inputs are initialized, aligned and immutable throughout the call.
/// The aligned result is writable and disjoint from both inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_layout_timed(
    request: *const Request,
    reserved: *const Region,
    count: u32,
    out: *mut TimedLayout,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies live inputs and a separate writable result.
    let Some((layout, status)) = (unsafe { plan_from_abi(request, reserved, count, true) }) else {
        return INVALID;
    };
    unsafe { out.write(layout) };
    status
}

unsafe fn check_and_report(
    request: *const Request,
    reserved: *const Region,
    count: u32,
    out: *mut Layout,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies initialized, disjoint inputs and result storage.
    let Some((layout, status)) = (unsafe { plan_from_abi(request, reserved, count, false) }) else {
        return INVALID;
    };
    unsafe { out.write(layout.runtime) };
    status
}

// Share placement and validation between both result formats in the runtime image.
#[inline(never)]
unsafe fn plan_from_abi(
    request: *const Request,
    reserved: *const Region,
    count: u32,
    timed: bool,
) -> Option<(TimedLayout, i32)> {
    if request.is_null() || !request.is_aligned() {
        return None;
    }
    let reserved = if count == 0 {
        &[]
    } else {
        let bytes = (count as usize).checked_mul(size_of::<Region>())?;
        if reserved.is_null()
            || !reserved.is_aligned()
            || bytes > isize::MAX as usize
            || reserved.addr().checked_add(bytes).is_none()
        {
            return None;
        }
        // SAFETY: the loader supplies a readable reservation array for this call.
        unsafe { core::slice::from_raw_parts(reserved, count as usize) }
    };
    // SAFETY: the loader supplies an initialized request.
    plan_checked(unsafe { &*request }, reserved, timed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_separate_state_and_detects_cached_image_aliases() {
        let mut request = Request {
            arena: Region { base: 0xbfc3_0003, bytes: 0x10000 },
            image: Region { base: 0x8100_0000, bytes: 0x20000 },
            stack_bytes: 12001,
            dma_frames: 256,
            adc_mask: 3,
            dma_align: 32,
        };
        let mut layout = Layout::default();
        let layout_for = |request: &Request, layout: &mut Layout| {
            // SAFETY: the test owns separate live request and result records.
            unsafe { ats2851_reference_runtime_layout(request, layout) }
        };
        assert_eq!(layout_for(&request, &mut layout), 0);
        assert_eq!(layout.module.bytes as usize, size_of::<Module>());
        assert_eq!(layout.module.base as usize % align_of::<Module>(), 0);
        assert_eq!(layout.dma.bytes, 1024);
        assert_eq!(layout.dma.base % 32, 0);
        assert_eq!(layout.stack.bytes, 12016);
        assert_eq!(layout.stack_top, layout.stack.base + layout.stack.bytes);
        assert_eq!(layout.stack_top - request.arena.base, layout.bytes_needed);
        for pair in
            [layout.module, layout.inbox, layout.uart, layout.adc, layout.dma, layout.stack].windows(2)
        {
            assert!(pair[0].base + pair[0].bytes <= pair[1].base);
        }

        let needed = layout.bytes_needed;
        request.image = Region { base: request.arena.base - 0x2000_0000, bytes: 16 };
        assert_eq!(layout_for(&request, &mut layout), OVERLAP);
        request.image.base = layout.stack_top - 0x2000_0000;
        assert_eq!(layout_for(&request, &mut layout), 0);
        request.arena.bytes = needed - 1;
        assert_eq!(layout_for(&request, &mut layout), TOO_SMALL);
        assert_eq!(layout.bytes_needed, needed);

        request.dma_frames = 0;
        request.adc_mask = 0;
        request.dma_align = 0;
        assert_eq!(layout_for(&request, &mut layout), 0);
        assert_eq!(layout.adc, Region::default());
        assert_eq!(layout.dma, Region::default());

        request.image = Region { base: 0x9fff_fff8, bytes: 16 };
        layout.bytes_needed = 42;
        assert_eq!(layout_for(&request, &mut layout), INVALID);
        assert_eq!(layout.bytes_needed, 42);
    }

    #[test]
    fn checks_reservations_in_both_image_and_used_arena() {
        // The MIPS runtime harness checks the tighter slot with o32 state sizes.
        let image_base = 0xbfc3_7800;
        let mut request = Request {
            arena: Region { base: 0xbfc2_d200, bytes: 0xa000 },
            image: Region { base: image_base, bytes: 12 },
            stack_bytes: 12 * 1024,
            dma_frames: 256,
            adc_mask: 3,
            dma_align: 32,
        };
        let mut reserved = [
            Region { base: 0x9fc2_1000, bytes: 0x43bc },
            Region { base: 0x9fc2_53c0, bytes: 0x617c },
            Region { base: 0x9fc3_8000, bytes: 0x1190 },
            Region { base: 0x9fc4_0200, bytes: 0x4f50 },
        ];
        let (layout, status) = plan_checked(&request, &reserved, false).unwrap();
        assert_eq!(status, 0, "runtime needs {} bytes", layout.runtime.bytes_needed);

        request.image.base = 0xbfc4_50e4;
        assert_eq!(plan_checked(&request, &reserved, false).unwrap().1, RESERVED);
        request.image.base = image_base;

        reserved[2] = Region { base: layout.runtime.stack_top - 0x2000_0000, bytes: 1 };
        assert_eq!(plan_checked(&request, &reserved, false).unwrap().1, 0);
        reserved[2].base -= 1;
        assert_eq!(plan_checked(&request, &reserved, false).unwrap().1, RESERVED);
        reserved[2].bytes = 0;
        assert!(plan_checked(&request, &reserved, false).is_none());

        request.image.base = 0x8000_0000;
        assert_eq!(plan_checked(&request, &[Region { base: 0, bytes: 16 }], false).unwrap().1, RESERVED);
        request.image.base = 0;
        assert!(plan_checked(&request, &[], false).is_none());
    }

    #[test]
    fn timed_layout_protects_both_timer_states_and_counts_them_in_the_arena() {
        let mut request = Request {
            arena: Region { base: 0xa182_0003, bytes: 0x10000 },
            image: Region { base: 0x8180_0000, bytes: 0x20000 },
            stack_bytes: 4096,
            dma_frames: 256,
            adc_mask: 3,
            dma_align: 32,
        };
        let (plain, _) = plan_checked(&request, &[], false).unwrap();
        let (timed, status) = plan_checked(&request, &[], true).unwrap();
        assert_eq!(status, 0);
        assert_eq!(timed.runtime.dma, plain.runtime.dma);
        assert!(timed.runtime.dma.base + timed.runtime.dma.bytes <= timed.timer0.base);
        assert!(timed.timer0.base + timed.timer0.bytes <= timed.timer1.base);
        assert!(timed.timer1.base + timed.timer1.bytes <= timed.runtime.stack.base);
        assert_eq!(timed.timer0.bytes as usize, size_of::<Alarm>());
        assert_eq!(timed.timer1.bytes as usize, size_of::<timer_probe::State>());
        assert!(timed.runtime.bytes_needed > plain.runtime.bytes_needed);

        request.arena.bytes = timed.runtime.bytes_needed;
        for timer in [timed.timer0, timed.timer1] {
            let alias = Region { base: timer.base - 0x2000_0000, bytes: timer.bytes };
            assert_eq!(plan_checked(&request, &[alias], true).unwrap().1, RESERVED);
        }
        assert_eq!(plan_checked(&request, &[], true).unwrap().1, 0);
        request.arena.bytes -= 1;
        let (short, status) = plan_checked(&request, &[], true).unwrap();
        assert_eq!(status, TOO_SMALL);
        assert_eq!(short.runtime.bytes_needed, timed.runtime.bytes_needed);
    }
}
