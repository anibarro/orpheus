//! MP4/M4A container reader (04 §4, WP AU-10), written from ISO/IEC
//! 14496-12 (boxes, sample tables), 14496-14 (`esds`) and Apple's QuickTime
//! File Format documentation (`wave`, `elst`, `ilst`).
//!
//! Bounded memory: a file's sample tables can be larger than the RAM (four
//! bytes per codec frame), so they are never read as a whole.
//!
//! * [`Head`] walks the boxes once, before the decoder opens, and finds the
//!   audio track: its codec configuration, where its tables are, its edit
//!   list and `iTunSMPB` ([`orpheus_audio::mp4::Mp4Track`], about 200
//!   bytes). `moov` may come before or after `mdat`.
//! * [`Track`] is the decoder's cursor over the samples: a window of chunk
//!   offsets and one of sample sizes, in the codec arena. When a window is
//!   used up it asks for a table ([`Go::Goto`]), then for the media again.
//!
//! Codec frames delimit themselves, so in a file whose first frames were as
//! long as their table entries say, the sizes are not read further: a song
//! then plays from one read position, without going back to its tables
//! (except once per [`CHUNKS`] chunks). The first damaged frame brings the
//! sizes back, and the decoder goes on at the exact next sample.
//!
//! Refused: fragmented files (`moof`), encrypted tracks, tracks whose media
//! is beyond 4 GiB in the file.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod head;
mod track;

pub use head::{Head, HeadStep, read_all};
pub use track::{CHUNKS, Go, SIZES, Track, arena_need, read_start};
