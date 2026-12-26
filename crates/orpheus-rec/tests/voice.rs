//! Voice recordings (AU-13c): Speex in Ogg decoded by the project's own
//! decoder and, where `ffmpeg` has it, by libspeex; pre-record, a late card
//! and a split with the queue in front of the encoder.

use orpheus_audio::{ContainerInfo, Decoder, PcmBlock, SliceSource, Step};
use orpheus_codec_speex::SpeexDecoder;
use orpheus_codec_wav::WavDecoder;
use orpheus_rec::chain::{Chain, ChainConfig};
use orpheus_rec::encoder::{BUF_SAMPLES, Format, MAX_BLOCK_BYTES, MAX_HEADER, Params};
use orpheus_rec::fake::{FakeAdc, Signal};
use orpheus_rec::preroll::{BLOCK_SAMPLES, PreRoll, bytes_for, keep_samples};
use orpheus_rec::session::{Config, FILE_MAX, Session, State, StopReason};

fn decode<'a, D: Decoder<'a>>(file: &[u8], arena: &'a mut Vec<u8>) -> Vec<i16> {
    let mut src = SliceSource::new(file);
    let hint = ContainerInfo::default();
    let plan = D::inspect(&src, &hint).expect("inspect");
    arena.resize(plan.arena, 0);
    let (mut d, info) = D::open(&mut src, arena, &hint).expect("open");
    assert_eq!(info.channels, 1);
    let mut out = Vec::new();
    loop {
        match d.decode(&mut src) {
            Ok(Step::Pcm(PcmBlock::I16(s))) => out.extend_from_slice(s),
            Ok(Step::Pcm(PcmBlock::I32(s))) => out.extend(s.iter().map(|&x| (x >> 16) as i16)),
            Ok(Step::EndOfStream) => return out,
            Ok(Step::NeedData(_) | Step::Goto(_)) => panic!("all data was there"),
            Err(e) => panic!("{e:?}"),
        }
    }
}

fn spx(file: &[u8]) -> Vec<i16> {
    decode::<SpeexDecoder<'_>>(file, &mut Vec::new())
}

fn wav(file: &[u8]) -> Vec<i16> {
    decode::<WavDecoder<'_>>(file, &mut Vec::new())
}

type S = Session<Vec<i16>, Vec<u8>>;

/// A RAM card that can be late.
struct Rig {
    s: S,
    ring: Vec<u8>,
    file: Vec<u8>,
    now: u64,
    stalled: bool,
    /// Files that splits ended.
    files: Vec<Vec<u8>>,
}

fn config(p: Params, chain: ChainConfig, ring: usize) -> Config {
    Config {
        params: p,
        chain,
        limit_ms: None,
        split_ms: None,
        file_max: FILE_MAX,
        ring_bytes: ring,
        chunk: 4096,
        max_wait_ms: 500,
    }
}

fn session(cfg: Config, now: u64) -> S {
    Session::new(cfg, 1 << 30, now, vec![0; BUF_SAMPLES], vec![0; MAX_BLOCK_BYTES])
}

impl Rig {
    fn new(s: S, now: u64) -> Rig {
        let mut r = Rig {
            ring: vec![0; s.config().ring_bytes],
            s,
            file: Vec::new(),
            now,
            stalled: false,
            files: vec![],
        };
        let ring = &mut r.ring;
        r.s.begin(now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        r
    }

    fn write(&mut self) {
        while !self.stalled
            && let Some(w) = self.s.next_write(self.now)
        {
            assert_eq!(w.file_at % 512, 0);
            let end = w.file_at as usize + w.len;
            self.file.resize(self.file.len().max(end), 0);
            self.file[w.file_at as usize..end].copy_from_slice(&self.ring[w.at..w.at + w.len]);
            self.s.written(true, self.now);
        }
        if !self.stalled
            && let Some(e) = self.s.ended()
        {
            let mut f = std::mem::take(&mut self.file);
            assert_eq!(f.len() as u64, e.status.produced);
            f[..e.header().len()].copy_from_slice(e.header());
            self.files.push(f);
            self.s.next_file(Some(1 << 30));
            self.write();
        }
    }

    fn feed(&mut self, pcm: &[i16]) {
        self.feed_by(pcm, 320);
    }

    fn feed_by(&mut self, pcm: &[i16], block: usize) {
        for b in pcm.chunks(block * usize::from(self.s.params().channels)) {
            let mut b = b.to_vec();
            self.now += block as u64 / 16;
            let ring = &mut self.ring;
            self.s.feed(&mut b, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
            self.write();
        }
    }

    fn finish(&mut self) -> &[u8] {
        let ring = &mut self.ring;
        self.s.finish(StopReason::User, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        self.stalled = false;
        for _ in 0..10_000 {
            self.write();
            if self.s.drained() {
                break;
            }
            self.now += 5;
            let ring = &mut self.ring;
            self.s.work(2000, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        }
        assert!(self.s.drained() && self.s.state() == State::Closing);
        let mut h = [0u8; MAX_HEADER];
        let n = self.s.final_header(&mut h);
        self.file[..n].copy_from_slice(&h[..n]);
        &self.file
    }
}

fn voice(level: u8) -> Params {
    Params { rate: 16_000, channels: 1, format: Format::Speex, level }
}

fn mono(rate: u32) -> Params {
    Params { rate, channels: 1, format: Format::Wav, level: 0 }
}

fn bursts(n: usize) -> Vec<i16> {
    let mut x = vec![0; n];
    FakeAdc::new(16_000, 1, Signal::Bursts { hz: 220, amp: 14_000, on_ms: 700, off_ms: 500 }, 7).fill(&mut x);
    x
}

/// A ramp whose place in the file says when it was heard (steps small
/// enough for ADPCM to follow).
fn ramp(from: usize, n: usize) -> Vec<i16> {
    (from..from + n).map(|i| ((i % 60_000) as i32 - 30_000) as i16).collect()
}

fn snr(x: &[i16], y: &[i16]) -> f64 {
    let s: f64 = x.iter().map(|&a| f64::from(a).powi(2)).sum();
    let e: f64 = x.iter().zip(y).map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2)).sum();
    10.0 * (s / e.max(1.0)).log10()
}

/// [`snr`] at the codec's delay (222 samples; the filters' phase shifts a
/// steady tone by a few).
fn voice_snr(x: &[i16], y: &[i16]) -> f64 {
    (205..240).map(|d| snr(x, &y[d..])).fold(-99.0, f64::max)
}

#[test]
fn speex_files_play_with_the_projects_own_decoder() {
    let x = bursts(16_000 * 7 + 123);
    for level in 0..3 {
        let mut r = Rig::new(session(config(voice(level), ChainConfig::default(), 32 * 1024), 0), 0);
        r.feed(&x);
        assert_eq!(r.s.status().frames, x.len() as u64);
        let f = r.finish().to_vec();
        let y = spx(&f);
        // Whole frames, all of the sound and the codec's delay in them.
        assert_eq!(y.len() % 320, 0);
        assert!(y.len() >= x.len() + 143 && y.len() < x.len() + 143 + 640, "{} of {}", y.len(), x.len());
        // Measured 2026-12-25: 11.6, 13.2, 14.1 dB (libspeex 12.5, 14.1, 14.9).
        let db = voice_snr(&x[..100_000], &y);
        assert!(db > [10.5, 12.0, 13.0][usize::from(level)], "{level}: {db:.1} dB");
        let bps = f.len() as f64 / 7.0;
        let said = f64::from(voice(level).bytes_per_second());
        assert!((bps - said).abs() < said * 0.05, "{bps} B/s, {said} said");
        // Pages in order, the end marked, and the length in the last one.
        let (mut at, mut n, mut last) = (0, 0u32, (0, 0));
        while at < f.len() {
            assert_eq!(&f[at..at + 4], b"OggS");
            assert_eq!(f[at + 18..at + 22], n.to_le_bytes());
            assert_eq!(f[at + 5], if n == 0 { 2 } else { f[at + 5] & 4 });
            last = (f[at + 5], u64::from_le_bytes(f[at + 6..at + 14].try_into().unwrap()));
            let segs = usize::from(f[at + 26]);
            at += 27 + segs + f[at + 27..at + 27 + segs].iter().map(|&s| usize::from(s)).sum::<usize>();
            n += 1;
        }
        assert_eq!((at, last), (f.len(), (4, x.len() as u64)));
    }
}

/// The independent decoder: libspeex through `ffmpeg`, if this machine has
/// it (skipped, saying so, if not).
#[test]
fn speex_files_play_with_libspeex() {
    use std::process::Command;
    let has = Command::new("ffmpeg")
        .args(["-hide_banner", "-decoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libspeex"));
    if !has {
        eprintln!("skipped: no ffmpeg with libspeex");
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let x = bursts(16_000 * 5 + 77);
    for level in 0..3 {
        let mut r = Rig::new(session(config(voice(level), ChainConfig::default(), 32 * 1024), 0), 0);
        r.feed(&x);
        let f = r.finish().to_vec();
        let p = dir.join(format!("voice{level}.spx"));
        std::fs::write(&p, &f).unwrap();
        let o = Command::new("ffmpeg")
            .args(["-v", "warning", "-c:a", "libspeex", "-i"])
            .arg(&p)
            .args(["-f", "s16le", "-"])
            .output()
            .unwrap();
        assert!(o.status.success() && o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
        let lib: Vec<i16> = o.stdout.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let own = spx(&f);
        let n = lib.len().min(own.len());
        assert!(n >= x.len(), "{n} samples of {}", x.len());
        assert!(snr(&lib[..n], &own[..n]) > 40.0, "{level}: {:.1} dB apart", snr(&lib[..n], &own[..n]));
    }
}

#[test]
fn a_cut_speex_file_plays_to_its_last_whole_page() {
    let x = bursts(16_000 * 4);
    let mut r = Rig::new(session(config(voice(1), ChainConfig::default(), 32 * 1024), 0), 0);
    r.feed(&x);
    let whole = r.finish().to_vec();
    let y = spx(&whole);
    for cut in [whole.len() - 1, whole.len() / 2, 1700, 600, 300] {
        let part = spx(&whole[..cut]);
        assert!(y.starts_with(&part), "cut at {cut}");
        assert!(
            part.len() + 8000 + 640 >= (cut * y.len() / whole.len()).saturating_sub(320),
            "cut at {cut}: {}",
            part.len()
        );
    }
}

#[test]
fn a_stereo_source_is_mixed_for_speex_and_an_empty_one_is_a_file() {
    let x = bursts(48_000);
    let both: Vec<i16> = x.iter().flat_map(|&s| [s, 0]).collect();
    let p = Params { channels: 2, ..voice(2) };
    let mut r = Rig::new(session(config(p, ChainConfig::default(), 32 * 1024), 0), 0);
    r.feed(&both);
    assert_eq!(r.s.status().frames, 48_000);
    let y = spx(r.finish());
    let half: Vec<i16> = x.iter().map(|s| s / 2).collect();
    assert!(voice_snr(&half[..40_000], &y) > 12.0);
    let mut r = Rig::new(session(config(voice(0), ChainConfig::default(), 32 * 1024), 0), 0);
    assert_eq!(spx(r.finish()).len(), 320);
}

fn armed(p: Params, chain: ChainConfig) -> (PreRoll<Vec<u8>>, Chain) {
    (PreRoll::new(vec![0; bytes_for(p.rate)]), Chain::new(chain, p.rate, p.channels))
}

fn hear(pre: &mut PreRoll<Vec<u8>>, chain: &mut Chain, x: &[i16], rate: u32) {
    for b in x.chunks(320) {
        let mut b = b.to_vec();
        chain.process(&mut b);
        pre.hold(&b, keep_samples(rate));
    }
}

/// OK while armed: the file starts two seconds before it, without a seam.
#[test]
fn the_two_seconds_before_the_start_are_in_the_file() {
    for rate in [16_000, 44_100, 48_000] {
        let p = mono(rate);
        let (mut pre, mut chain) = armed(p, ChainConfig::default());
        let r5 = rate as usize * 5 / 320 * 320;
        hear(&mut pre, &mut chain, &ramp(0, r5), rate);
        let mut r =
            Rig::new(session(config(p, ChainConfig::default(), 12 * 1024), 0).with_pre(pre, chain), 0);
        r.feed(&ramp(r5, rate as usize * 3));
        assert_eq!(r.s.status().dropouts, 0);
        r.s.mark();
        let y = wav(r.finish());
        let kept = y.len() - rate as usize * 3;
        let keep = keep_samples(rate);
        assert!((keep..keep + BLOCK_SAMPLES).contains(&kept), "{rate}: {kept} of {keep}");
        assert_eq!(r.s.elapsed_ms(), y.len() as u64 * 1000 / u64::from(rate));
        let want = ramp(r5 - kept, y.len());
        let off =
            want.iter().zip(&y).skip(200).filter(|(a, b)| (i32::from(**a) - i32::from(**b)).abs() > 400);
        // The ramp's own jumps take ADPCM a few samples.
        assert!(off.count() < 200, "{rate}");
        // Once the queue is empty the samples are exact again.
        assert_eq!(want[want.len() - 1000..], y[y.len() - 1000..], "{rate}");
    }
}

/// The capture hands over blocks of any size (the firmware's: 2,048 and
/// 4,096 samples) while the queue is still full of what was held: nothing
/// is dropped in any format.
#[test]
fn the_start_makes_room_before_it_queues() {
    for (p, block) in [
        (mono(48_000), 882),
        (mono(48_000), 2_048),
        (mono(16_000), 4_096),
        (voice(0), 4_096),
        (voice(2), 4_096),
        (Params { format: Format::Flac, ..mono(44_100) }, 2_048),
        (Params { format: Format::Adpcm, ..mono(44_100) }, 2_048),
    ] {
        let (mut pre, mut chain) = armed(p, ChainConfig::default());
        hear(&mut pre, &mut chain, &ramp(0, 200_000), p.rate);
        let held = pre.len() as u64;
        let mut r =
            Rig::new(session(config(p, ChainConfig::default(), 16 * 1024), 0).with_pre(pre, chain), 0);
        r.feed_by(&ramp(200_000, 40 * block), block);
        let st = r.s.status();
        assert_eq!((st.dropouts, st.frames), (0, held + 40 * block as u64), "{p:?}");
    }
}

/// Voice activation: what was said before the threshold was crossed is
/// there, each time it opens, and nothing older.
#[test]
fn voice_activation_keeps_the_onset() {
    let vox = ChainConfig { vox_db: -30, ..ChainConfig::default() };
    for p in [mono(16_000), voice(2)] {
        let quiet =
            |n: usize, k: i16| (0..n).map(|i| if i / 40 % 2 == 0 { k } else { -k }).collect::<Vec<i16>>();
        let (mut pre, mut chain) = armed(p, vox);
        hear(&mut pre, &mut chain, &quiet(16_000, 100), 16_000);
        let mut r = Rig::new(session(config(p, vox, 16 * 1024), 0).with_pre(pre, chain), 0);
        for _ in 0..2 {
            r.feed(&quiet(80_000, 100));
            let before = r.s.elapsed_ms();
            assert!(r.s.status().waiting);
            r.feed(&quiet(16_000, 9_000));
            let grown = r.s.elapsed_ms() - before;
            assert!((3_000..3_050).contains(&grown), "{grown} ms");
        }
        let y = if p.format == Format::Wav { wav(r.finish()) } else { spx(r.finish()) };
        let loud = y.iter().position(|s| s.unsigned_abs() > 4_000).unwrap();
        assert!((31_900..33_000).contains(&loud), "first loud sample at {loud}");
    }
}

/// A late card with pre-record on: the queue takes the audio, nothing is
/// lost for two seconds and more; then drops are counted.
#[test]
fn a_late_card_costs_quality_before_audio() {
    let p = mono(44_100);
    let run = |stall_blocks: usize| {
        let (pre, chain) = armed(p, ChainConfig::default());
        let mut r =
            Rig::new(session(config(p, ChainConfig::default(), 12 * 1024), 0).with_pre(pre, chain), 0);
        r.feed(&ramp(0, 32_000));
        r.stalled = true;
        r.feed(&ramp(32_000, stall_blocks * 320));
        r.stalled = false;
        let at = 32_000 + stall_blocks * 320;
        r.feed(&ramp(at, 132_300));
        let st = r.s.status();
        let y = wav(r.finish());
        assert_eq!(y.len() as u64, st.frames);
        assert_eq!(st.frames + st.dropped_frames, (at + 132_300) as u64);
        (st, y)
    };
    let (st, y) = run(260); // 1.9 s
    assert_eq!((st.dropouts, st.dropped_frames), (0, 0));
    assert_eq!(y[y.len() - 5000..], ramp(y.len() - 5000, 5000));
    let (st, _) = run(500); // 3.6 s
    assert!(st.dropouts >= 1 && st.dropped_frames > 40_000, "{st:?}");
}

/// Stop while the card is late: the file still gets everything.
#[test]
fn stop_with_a_full_queue_loses_nothing() {
    for p in [mono(16_000), voice(1)] {
        let (mut pre, mut chain) = armed(p, ChainConfig::default());
        hear(&mut pre, &mut chain, &ramp(0, 32_000), 16_000);
        let held = pre.len();
        let mut r = Rig::new(session(config(p, ChainConfig::default(), 8 * 1024), 0).with_pre(pre, chain), 0);
        r.stalled = true;
        let n = if p.format == Format::Wav { 320 } else { 8_000 };
        r.feed(&ramp(32_000, n));
        let frames = r.s.status().frames;
        assert_eq!(frames, (held + n) as u64);
        let f = r.finish().to_vec();
        if p.format == Format::Wav {
            assert_eq!(wav(&f).len(), held + n);
        } else {
            assert!(spx(&f).len() >= held + n + 143);
        }
    }
}

/// A split: the next file goes on with the next sample, also when the card
/// is late with it.
#[test]
fn a_split_has_no_gap() {
    let p = mono(16_000);
    let cfg = Config { split_ms: Some(3_000), ..config(p, ChainConfig::default(), 12 * 1024) };
    let (pre, chain) = armed(p, ChainConfig::default());
    let mut r = Rig::new(session(cfg, 0).with_pre(pre, chain), 0);
    let mut at = 0;
    while r.files.is_empty() && r.s.ended().is_none() {
        r.feed(&ramp(at, 320));
        at += 320;
        // The next file is late by 0.4 s of audio.
        r.stalled = r.s.elapsed_ms() < 100;
    }
    r.stalled = true;
    r.feed(&ramp(at, 6_400));
    at += 6_400;
    r.stalled = false;
    r.feed(&ramp(at, 16_000));
    at += 16_000;
    let two = wav(r.finish());
    let one = wav(&r.files[0]);
    assert_eq!(one.len() + two.len(), at);
    assert_eq!(one, ramp(0, one.len()));
    let want = ramp(one.len(), two.len());
    let far = want.iter().zip(&two).map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs()).max().unwrap();
    assert!(far < 400, "{far}");
}

/// While paused nothing is kept: neither the pause nor what was held.
#[test]
fn a_pause_is_not_recorded() {
    let p = mono(16_000);
    let (pre, chain) = armed(p, ChainConfig::default());
    let mut r = Rig::new(session(config(p, ChainConfig::default(), 12 * 1024), 0).with_pre(pre, chain), 0);
    r.feed(&ramp(0, 3_200));
    r.s.pause();
    r.feed(&vec![12_345; 48_000]);
    r.s.resume();
    r.feed(&ramp(3_200, 3_200));
    assert_eq!(wav(r.finish()), ramp(0, 6_400));
}
