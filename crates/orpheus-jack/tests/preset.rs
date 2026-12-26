//! The generator's presets: the built-in ones play, the file round-trips,
//! and no file content gives a configuration that may not play.

use orpheus_jack::generator::{Channels, Config, Sweep, Tone, Wave};
use orpheus_jack::limits::Limits;
use orpheus_jack::preset::{BuiltIn, FILE, RECORD, SLOTS, read, write};
use proptest::prelude::*;

#[test]
fn every_built_in_preset_may_play() {
    for b in BuiltIn::ALL {
        assert_eq!(b.config().check(&Limits::UNMEASURED), Ok(()), "{b:?}");
    }
    let r = BuiltIn::Reference.config();
    assert_eq!((r.left.wave, r.left.chz, r.left.db10), (Wave::Sine, 100_000, -200));
}

#[test]
fn the_file_round_trips() {
    let odd = Config {
        left: Tone { wave: Wave::Pulse, chz: 123_456, db10: -335 },
        right: Tone { wave: Wave::Triangle, chz: 1_900_001, db10: -5 },
        channels: Channels::Separate,
        phase: 359,
        invert: true,
        duty: 7,
        sweep: Sweep {
            from: 3_000,
            to: 1_900_000,
            secs: 120,
            log: false,
            repeat: false,
            steps: 31,
            lines: 8,
        },
        burst_on: 31,
        burst_off: 9,
        rate: 44_100,
        hard: true,
        timer: 3600,
    };
    let slots = [None, Some(odd), Some(Config::DEFAULT), None];
    let f = write(&slots);
    assert_eq!(f.len(), FILE);
    assert_eq!(read(&f), slots);
    for (i, b) in BuiltIn::ALL.iter().enumerate() {
        let mut s = [None; SLOTS];
        s[i % SLOTS] = Some(b.config());
        assert_eq!(read(&write(&s)), s, "{b:?}");
    }
}

#[test]
fn damaged_files_are_empty() {
    let f = write(&[Some(Config::DEFAULT); SLOTS]);
    assert_eq!(read(&[]), [None; SLOTS]);
    assert_eq!(read(&f[..FILE - 1]), [None; SLOTS]);
    for i in 0..FILE {
        let mut g = f;
        g[i] ^= 0x10;
        assert_eq!(read(&g), [None; SLOTS], "byte {i}");
    }
}

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, b| {
        (0..8).fold(c ^ u32::from(*b), |c, _| if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 })
    })
}

proptest! {
    /// Files with a right sign and CRC and any content.
    #[test]
    fn only_what_may_play_comes_out(
        body in proptest::collection::vec(any::<u8>(), SLOTS * RECORD),
        edit in proptest::collection::vec((0..SLOTS * RECORD, any::<u8>()), 0..4),
        from_valid in any::<bool>(),
    ) {
        let mut f = write(&[Some(Config::DEFAULT); SLOTS]).to_vec();
        if from_valid {
            for (i, v) in edit { f[4 + i] = v; }
        } else {
            f[4..FILE - 4].copy_from_slice(&body);
        }
        let c = crc(&f[..FILE - 4]).to_le_bytes();
        f[FILE - 4..].copy_from_slice(&c);
        for c in read(&f).iter().flatten() {
            prop_assert_eq!(c.check(&Limits::UNMEASURED), Ok(()));
        }
    }
}
