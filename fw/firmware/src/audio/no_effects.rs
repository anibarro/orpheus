//! Without feature `game-sound`: no effects to mix or to sound alone.

use super::PcmOut;

#[inline(always)]
pub(super) fn wanted() -> bool {
    false
}
#[inline(always)]
pub(super) fn waiting() -> bool {
    false
}
pub(super) fn mix_i16(_s: &mut [i16], _n: usize, _ch: usize) {}
pub(super) fn mix_i32(_s: &mut [i32], _n: usize, _ch: usize) {}
#[inline(always)]
pub(super) fn alone(_out: &mut PcmOut) -> core::future::Ready<()> {
    core::future::ready(())
}
