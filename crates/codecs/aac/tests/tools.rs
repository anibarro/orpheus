//! What the comparison with ffmpeg cannot show: the level and the stereo
//! correlation of noise bands, frames in every packaging, damaged streams.

use orpheus_audio::probe::adts_chain;
use orpheus_codec_conformance::aacgen::{self, Bits, Tools};
use orpheus_codec_conformance::drive::{Cfg, decode_file};
use orpheus_codec_conformance::mp4gen::Mp4;
use orpheus_codec_conformance::rng::Rng;
use orpheus_codecs::aac_tables::SF;

const T: Tools = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };

fn pcm(file: &[u8], ext: &str) -> Vec<i32> {
    let d = decode_file(file, &Cfg::device(40 * 1024), Some(ext)).unwrap();
    assert_eq!(d.corrupt, 0);
    d.pcm
}

/// A frame of long windows, all 49 bands noise of one energy in each
/// channel (44.1 kHz), with every mask bit `same`.
fn noise_frame(energy: [i32; 2], same: bool) -> Vec<u8> {
    noise_after(Bits::default(), energy, same)
}

/// [`noise_frame`] behind the elements in `b`.
fn noise_after(mut b: Bits, energy: [i32; 2], same: bool) -> Vec<u8> {
    b.put(1, 3);
    b.put(0, 4);
    b.put(1, 1);
    // Long, sine, 49 bands, no prediction.
    b.put(0, 4);
    b.put(49, 6);
    b.put(0, 1);
    b.put(if same { 2 } else { 0 }, 2);
    for e in energy {
        let gain = 150;
        b.put(gain, 8);
        // One section of book 13.
        b.put(13, 4);
        b.put(31, 5);
        b.put(18, 5);
        b.put((e - (gain as i32 - 90) + 256) as u32, 9);
        for _ in 1..49 {
            b.code(&SF, 60);
        }
        b.put(0, 3);
    }
    b.put(7, 3);
    b.finish()
}

/// Noise energy `e` means 2^(e/2) per band (ISO 14496-3 §4.6.13); the
/// inverse transform turns a spectrum of energy E into samples of E/2048.
#[test]
fn noise_bands_have_their_energy() {
    for same in [false, true] {
        let frames = vec![noise_frame([60, 52], same); 60];
        let x = pcm(&aacgen::adts(T, &frames, 1), "aac");
        let steady = &x[4 * 2048..56 * 2048];
        for (c, e) in [60, 52].into_iter().enumerate() {
            let sum: f64 = steady.iter().skip(c).step_by(2).map(|&v| f64::from(v).powi(2)).sum();
            let want = 49.0 * (f64::from(e) / 2.0).exp2() / 2048.0;
            let db = 10.0 * (sum / 52.0 / want).log10();
            assert!(db.abs() < 0.3, "channel {c}, same {same}: {db:.2} dB off");
        }
        // The mask makes both channels the same noise, 2^(8/4) apart.
        let near = steady.chunks_exact(2).filter(|s| (s[0] - 4 * s[1]).abs() <= 3).count();
        let share = near as f64 / (steady.len() / 2) as f64;
        assert_eq!(share > 0.999, same, "{share}");
    }
}

/// The same frames in MP4, in ADTS, several to an ADTS frame: the same
/// samples.
#[test]
fn packaging_makes_no_difference() {
    for channels in [1, 2] {
        let t = Tools { channels, ..T };
        // Small enough for three in a 13-bit length.
        let blocks: Vec<_> =
            aacgen::blocks(t, 200, &mut Rng::new(5)).into_iter().map(|b| (b.len(), b)).collect();
        assert!(blocks.iter().all(|b| b.0 < 2700), "{:?}", blocks.iter().map(|b| b.0).max());
        let blocks: Vec<_> = blocks.into_iter().map(|b| b.1).collect();
        let one = pcm(&aacgen::adts(t, &blocks, 1), "aac");
        assert_eq!(one.len(), 200 * 1024 * usize::from(channels));
        assert!(one == pcm(&aacgen::adts(t, &blocks, 3), "aac"));
        for gap in [0, 500] {
            let m = Mp4 { config: aacgen::config(t), samples: blocks.clone(), gap, ..Mp4::default() };
            assert!(one == pcm(&m.write(), "m4a"));
        }
    }
}

/// The edit list's start and length, exactly.
#[test]
fn edits_trim_exactly() {
    let blocks = aacgen::blocks(T, 50, &mut Rng::new(6));
    let all = pcm(&aacgen::adts(T, &blocks, 1), "aac");
    let m = Mp4 { samples: blocks, smpb: Some((2112, 1000, 50 * 1024 - 3112)), ..Mp4::default() };
    let d = decode_file(&m.write(), &Cfg::device(40 * 1024), Some("m4a")).unwrap();
    assert_eq!((d.info.delay, d.info.padding, d.info.frames), (2112, 1000, Some(50 * 1024 - 3112)));
    assert!(d.pcm == all[2 * 2112..2 * (50 * 1024 - 1000)]);
}

/// Junk between ADTS frames and a frame that does not decode: the rest
/// plays, in step.
#[test]
fn damage_costs_its_frame_only() {
    let blocks = aacgen::blocks(T, 40, &mut Rng::new(7));
    let good = pcm(&aacgen::adts(T, &blocks, 1), "aac");
    let mut file = aacgen::adts(T, &blocks[..20], 1);
    file.extend([0xFF, 0x00, 0xFF, 0xF1, 0x11]);
    file.extend(aacgen::adts(T, &blocks[20..], 1));
    assert!(pcm(&file, "aac") == good);

    // A coupling channel in frame 20: not decodable.
    let mut bad = blocks.clone();
    bad[20] = vec![2 << 5; 200];
    let m = Mp4 { samples: bad.clone(), ..Mp4::default() };
    for (file, ext) in [(aacgen::adts(T, &bad, 1), "aac"), (m.write(), "m4a")] {
        let d = decode_file(&file, &Cfg::device(40 * 1024), Some(ext)).unwrap();
        assert_eq!(d.corrupt, 1, "{ext}");
        let n = 2 * 1024;
        assert_eq!(d.pcm.len(), 39 * n);
        assert!(d.pcm[..20 * n] == good[..20 * n], "{ext}: before");
        assert!(d.pcm[21 * n..] == good[22 * n..], "{ext}: after");
    }
}

/// ID3v1 behind the last frame does not cost that frame.
#[test]
fn tags_behind_the_last_frame() {
    let blocks = aacgen::blocks(T, 10, &mut Rng::new(8));
    let mut file = aacgen::adts(T, &blocks, 1);
    assert!(matches!(
        adts_chain(&orpheus_audio::View::new(&file, &[]), true, 3),
        orpheus_audio::probe::Sync::Found(0)
    ));
    let good = pcm(&file, "aac");
    let mut tag = b"TAGTitle".to_vec();
    tag.resize(128, 0);
    file.extend(tag);
    assert!(pcm(&file, "aac") == good);
}

/// A single channel in a stereo stream plays on both sides.
#[test]
fn mono_frame_in_a_stereo_stream() {
    let t = Tools { channels: 1, ..T };
    let blocks = aacgen::blocks(t, 30, &mut Rng::new(9));
    let mono = pcm(&aacgen::adts(t, &blocks, 1), "aac");
    let m = Mp4 { samples: blocks, config: aacgen::config(T), ..Mp4::default() };
    let both = pcm(&m.write(), "m4a");
    assert!(both.chunks_exact(2).zip(&mono).all(|(s, &m)| s[0] == m && s[1] == m));
}

/// `regress_`: 2026-12-25, a fill element with the escape byte 0 (14 bytes)
/// overflowed the length: a panic with overflow checks, else a frame lost.
/// Found by the robustness check of the conformance harness.
#[test]
fn regress_fill_element_with_escape_zero() {
    let plain = vec![noise_frame([60, 52], false); 20];
    let filled: Vec<_> = (0..20)
        .map(|_| {
            let mut b = Bits::default();
            b.put(6, 3);
            b.put(15, 4);
            b.put(0, 8);
            for _ in 0..14 {
                b.put(0xA5, 8);
            }
            noise_after(b, [60, 52], false)
        })
        .collect();
    assert_eq!(pcm(&aacgen::adts(T, &filled, 1), "aac"), pcm(&aacgen::adts(T, &plain, 1), "aac"));
}
