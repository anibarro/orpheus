//! `block IMAGE flac|adpcm|wav`: a stereo recording fed as the firmware does
//! it, half a capture ring at a time; each half is one step (`rec`) between
//! two calls of [`orpheus_step_mark`], for `cargo xtask per-step`
//! (xtask/src/perstep.rs). IMAGE is not used.

use orpheus_rec::chain::ChainConfig;
use orpheus_rec::encoder::{BUF_SAMPLES, Format, MAX_BLOCK_BYTES, Params};
use orpheus_rec::fake::{FakeAdc, Signal};
use orpheus_rec::session::{Config, FILE_MAX, Session};

/// Samples in half of `firmware::rec`'s capture ring.
const HALF: usize = 4096;
const RING: usize = 64 << 10;

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

fn main() {
    let format = match std::env::args().nth(2).as_deref() {
        Some("flac") => Format::Flac,
        Some("adpcm") => Format::Adpcm,
        _ => Format::Wav,
    };
    let cfg = Config {
        params: Params { rate: 44_100, channels: 2, format, level: 1 },
        chain: ChainConfig { lowcut: true, agc: true, vox_db: 0 },
        limit_ms: None,
        split_ms: None,
        file_max: FILE_MAX,
        ring_bytes: RING,
        chunk: 8192,
        max_wait_ms: 500,
    };
    let mut ring = vec![0u8; RING];
    // Borrowed, as in the firmware: other types are other functions.
    let (mut buf, mut scratch) = (vec![0i16; BUF_SAMPLES], vec![0u8; MAX_BLOCK_BYTES]);
    let mut s = Session::new(cfg, 1 << 30, 0, &mut buf[..], &mut scratch[..]);
    s.begin(0, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
    let mut adc = FakeAdc::new(44_100, 2, Signal::Bursts { hz: 440, amp: 9000, on_ms: 150, off_ms: 90 }, 7);
    let mut half = vec![0i16; HALF];
    for n in 0..12u32 {
        let now = u64::from(n) * 46;
        adc.fill(&mut half);
        println!("{n} rec");
        orpheus_step_mark(n);
        s.feed(&mut half, now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        while s.next_write(now).is_some() {
            s.written(true, now);
        }
        orpheus_step_mark(u32::MAX);
    }
}
