//! Mode and sub-mode descriptions (libspeex `modes.c`, `modes_wb.c`),
//! decoder fields only.

use crate::tables;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspKind {
    Nb,
    Lbr,
    High,
}

#[derive(Debug, Clone, Copy)]
pub struct SplitCb {
    pub subvect_size: usize,
    pub nb_subvect: usize,
    pub shape_cb: &'static [i8],
    pub shape_bits: u32,
    pub have_sign: bool,
}

/// `pitch_unquant_3tap`: gain codebook, gain bits, pitch bits.
pub type ThreeTap = (&'static [i8], u32, u32);

#[derive(Debug, Clone, Copy)]
pub struct Submode {
    /// The pitch is that of the whole frame (libspeex's `lbr_pitch` 0, else
    /// −1: no sub-mode has a margin around it).
    pub open_pitch: bool,
    pub forced_pitch_gain: bool,
    pub have_subframe_gain: u8,
    pub double_codebook: bool,
    pub lsp: LspKind,
    /// `None`: `forced_pitch_unquant` (and no pitch in the high band).
    pub ltp: Option<ThreeTap>,
    /// `None`: noise; in the high band the low one's innovation, folded.
    pub innov: Option<SplitCb>,
    /// Enhancer comb gain (≤ 0: enhancer off for this sub-mode) and the
    /// two constants `multicomb` derives from it, rounded as libspeex
    /// rounds them (`c1 = .4·g + .07`, `c2 = .5 + 1.72·(c1 − .07)`, double
    /// precision, stored in `float`).
    pub comb_gain: f32,
    pub comb_c1: f32,
    pub comb_c2: f32,
}

const fn split(
    subvect_size: usize,
    nb_subvect: usize,
    shape_cb: &'static [i8],
    shape_bits: u32,
    have_sign: bool,
) -> SplitCb {
    SplitCb { subvect_size, nb_subvect, shape_cb, shape_bits, have_sign }
}

const CB_NB_VLBR: SplitCb = split(10, 4, &tables::EXC_10_16_TABLE, 4, false);
const CB_NB_ULBR: SplitCb = split(20, 2, &tables::EXC_20_32_TABLE, 5, false);
const CB_NB_LBR: SplitCb = split(10, 4, &tables::EXC_10_32_TABLE, 5, false);
const CB_NB: SplitCb = split(5, 8, &tables::EXC_5_64_TABLE, 6, false);
const CB_NB_MED: SplitCb = split(8, 5, &tables::EXC_8_128_TABLE, 7, false);
const CB_SB: SplitCb = split(5, 8, &tables::EXC_5_256_TABLE, 8, false);
const CB_HIGH: SplitCb = split(8, 5, &tables::HEXC_TABLE, 7, true);
const CB_HIGH_LBR: SplitCb = split(10, 4, &tables::HEXC_10_32_TABLE, 5, false);

const LTP_NB: Option<ThreeTap> = Some((&tables::GAIN_CDBK_NB, 7, 7));
const LTP_VLBR: Option<ThreeTap> = Some((&tables::GAIN_CDBK_LBR, 5, 0));
const LTP_LBR: Option<ThreeTap> = Some((&tables::GAIN_CDBK_LBR, 5, 7));

#[allow(clippy::too_many_arguments)]
const fn sm(
    open_pitch: bool,
    forced_pitch_gain: bool,
    have_subframe_gain: u8,
    double_codebook: bool,
    lsp: LspKind,
    ltp: Option<ThreeTap>,
    innov: Option<SplitCb>,
    comb: (f32, f32, f32),
) -> Submode {
    Submode {
        open_pitch,
        forced_pitch_gain,
        have_subframe_gain,
        double_codebook,
        lsp,
        ltp,
        innov,
        comb_gain: comb.0,
        comb_c1: comb.1,
        comb_c2: comb.2,
    }
}

const NO_COMB: (f32, f32, f32) = (-1.0, 0.0, 0.0);

/// Narrowband sub-modes 0–15 (`None`: null mode 0 and the invalid ones).
pub static NB_SUBMODES: [Option<Submode>; 16] = [
    None,
    // 1: 2150 bps vocoder-like comfort noise.
    Some(sm(true, true, 0, false, LspKind::Lbr, None, None, NO_COMB)),
    // 2: 5.95 kbps.
    Some(sm(true, false, 0, false, LspKind::Lbr, LTP_VLBR, Some(CB_NB_VLBR), (0.6, 3.1e-1, 9.128e-1))),
    // 3: 8 kbps.
    Some(sm(false, false, 1, false, LspKind::Lbr, LTP_LBR, Some(CB_NB_LBR), (0.55, 2.9e-1, 8.783_999_7e-1))),
    // 4: 11 kbps.
    Some(sm(false, false, 1, false, LspKind::Lbr, LTP_LBR, Some(CB_NB_MED), (0.45, 2.5e-1, 8.096e-1))),
    // 5: 15 kbps.
    Some(sm(false, false, 3, false, LspKind::Nb, LTP_NB, Some(CB_NB), (0.25, 1.7e-1, 6.72e-1))),
    // 6: 18.2 kbps.
    Some(sm(false, false, 3, false, LspKind::Nb, LTP_NB, Some(CB_SB), (0.15, 1.3e-1, 6.032e-1))),
    // 7: 24.6 kbps.
    Some(sm(false, false, 3, true, LspKind::Nb, LTP_NB, Some(CB_NB), (0.05, 9.0e-2, 5.344e-1))),
    // 8: 3.95 kbps.
    Some(sm(true, true, 0, false, LspKind::Lbr, None, Some(CB_NB_ULBR), (0.5, 2.7e-1, 8.440_000_4e-1))),
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];

/// The default narrowband sub-mode of a fresh decoder.
pub const NB_DEFAULT_SUBMODE: u32 = 5;

/// Wideband high-band sub-modes 0–7.
pub static WB_SUBMODES: [Option<Submode>; 8] = [
    None,
    Some(sm(true, false, 1, false, LspKind::High, None, None, NO_COMB)),
    Some(sm(true, false, 1, false, LspKind::High, None, Some(CB_HIGH_LBR), NO_COMB)),
    Some(sm(true, false, 1, false, LspKind::High, None, Some(CB_HIGH), NO_COMB)),
    Some(sm(true, false, 1, true, LspKind::High, None, Some(CB_HIGH), NO_COMB)),
    None,
    None,
    None,
];

/// Ultra-wideband (third layer) sub-modes 0–7: only the folding mode 1.
pub static UWB_SUBMODES: [Option<Submode>; 8] = [
    None,
    Some(sm(true, false, 1, false, LspKind::High, None, None, NO_COMB)),
    None,
    None,
    None,
    None,
    None,
    None,
];

/// A sub-band layer (`SpeexSBMode`, decoder fields).
#[derive(Debug)]
pub struct SbMode {
    /// High-band frame size (= the low layer's full frame).
    pub frame_size: usize,
    pub subframe_size: usize,
    pub nb_subframes: usize,
    pub folding_gain: f32,
    pub submodes: &'static [Option<Submode>; 8],
    pub default_submode: u32,
}

pub static WB_MODE: SbMode = SbMode {
    frame_size: 160,
    subframe_size: 40,
    nb_subframes: 4,
    folding_gain: 0.9,
    submodes: &WB_SUBMODES,
    default_submode: 3,
};

pub static UWB_MODE: SbMode = SbMode {
    frame_size: 320,
    subframe_size: 80,
    nb_subframes: 4,
    folding_gain: 0.7,
    submodes: &UWB_SUBMODES,
    default_submode: 1,
};

/// Bits of a wideband layer by sub-mode behind its 4 header bits, for
/// skipping layers a decoder does not use. (There are no sub-modes 5 to 7.)
pub const WB_SKIP: [u32; 5] = [0, 32, 108, 188, 348];
