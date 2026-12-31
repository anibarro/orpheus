//! What a recording asks of the card, command by command: the player's
//! session, ring and small jobs (`keep`) over a real FAT16 volume laid out as
//! on the old card of 2026-12 (1.9 GB, clusters of 32 KB). On that card a
//! write of one sector somewhere else took 0.2 s, and so did the way back to
//! the sound; a write that goes on where the last one ended is quick.

use orpheus_fs::host::block_on;
use orpheus_fs::{BlockDevice, CacheSlot, MountOptions, OpenMode, Volume};
use orpheus_rec::chain::ChainConfig;
use orpheus_rec::encoder::{BUF_SAMPLES, MAX_BLOCK_BYTES, MAX_HEADER};
use orpheus_rec::fake::{FakeAdc, Signal};
use orpheus_rec::keep::{Job, Keep};
use orpheus_rec::session::{CHUNK, Config, FILE_MAX, RING_BYTES, Session};
use orpheus_rec::{Format, Params};
use std::cell::RefCell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::rc::Rc;

type Sector = [u8; 512];
const SECTORS: u32 = 3_900_000;
const FAT: u32 = 239;

/// The card's clock, and what it was asked.
#[derive(Default)]
struct Log {
    us: u64,
    /// The sector after the last write.
    next: u32,
    /// A write that does not begin there takes this long.
    jump_us: u64,
    /// Where each write began.
    writes: Vec<u32>,
}

struct Card(HashMap<u32, Sector>, Rc<RefCell<Log>>);

impl BlockDevice for Card {
    type Error = Infallible;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), Infallible> {
        for (i, s) in buf.iter_mut().enumerate() {
            *s = self.0.get(&(lba + i as u32)).copied().unwrap_or([0; 512]);
        }
        self.1.borrow_mut().us += 400 + 60 * buf.len() as u64;
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), Infallible> {
        self.0.extend(buf.iter().enumerate().map(|(i, s)| (lba + i as u32, *s)));
        let mut l = self.1.borrow_mut();
        l.us += if lba == l.next { 800 + 55 * buf.len() as u64 } else { l.jump_us };
        l.next = lba + buf.len() as u32;
        l.writes.push(lba);
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        SECTORS
    }
}

fn boot() -> Sector {
    let mut b = [0; 512];
    b[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    b[3..11].copy_from_slice(b"MSDOS5.0");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 64;
    b[14] = 1;
    b[16] = 2;
    b[17..19].copy_from_slice(&512u16.to_le_bytes());
    b[21] = 0xF8;
    b[22..24].copy_from_slice(&(FAT as u16).to_le_bytes());
    b[32..36].copy_from_slice(&SECTORS.to_le_bytes());
    b[38] = 0x29;
    b[54..62].copy_from_slice(b"FAT16   ");
    b[510..].copy_from_slice(&[0x55, 0xAA]);
    b
}
fn fat() -> Sector {
    let mut s = [0; 512];
    s[..4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    s
}

/// What a recording cost.
#[derive(Debug)]
struct Cost {
    /// Between the file's creation and the first sound (ms).
    before: u64,
    /// Sound that the ring had no room for (ms).
    lost: u64,
    /// Writes outside the file while recording, and of its first sector.
    outside: usize,
    first: usize,
}

/// `secs` of `p` on a card that takes `jump_us` for a write somewhere else.
fn run(p: Params, secs: u64, jump_us: u64) -> Cost {
    let log = Rc::new(RefCell::new(Log { jump_us, ..Log::default() }));
    let card = Card(HashMap::from([(0, boot()), (1, fat()), (1 + FAT, fat())]), log.clone());
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(card, &mut cache, MountOptions::default())).unwrap();
    block_on(vol.create_dir("/Recordings")).unwrap();
    block_on(vol.flush()).unwrap();
    let mut f = block_on(vol.open("/Recordings/REC-20261230-180000.WAV", OpenMode::CreateNew)).unwrap();
    let cluster = vol.cluster_size();
    let cfg = Config {
        params: p,
        chain: ChainConfig { lowcut: false, agc: false, ..ChainConfig::default() },
        limit_ms: None,
        split_ms: None,
        file_max: FILE_MAX,
        ring_bytes: RING_BYTES,
        chunk: CHUNK,
        max_wait_ms: 1000,
    };
    let mut ring = vec![0u8; RING_BYTES];
    let mut s = Session::new(cfg, 1 << 30, vec![0i16; BUF_SAMPLES], vec![0u8; MAX_BLOCK_BYTES]);
    let start = log.borrow().us;
    s.begin(0, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
    let mut keep = Keep::new(p.bytes_per_second(), 1 << 30, cluster, 0).fixed_header(p.format.fixed_header());
    let ms = || (log.borrow().us - start) / 1000;
    while let Some(j) = keep.before(ms()) {
        let more = match j {
            Job::Room(len) => block_on(vol.reserve(&mut f, len)).is_ok(),
            Job::Entry => block_on(vol.write_entry(&mut f)).is_ok(),
            Job::Back => block_on(vol.write_back_one()).unwrap(),
            Job::Header => unreachable!(),
        };
        keep.done(j, more);
    }
    let before = ms();
    let start = log.borrow().us;
    log.borrow_mut().writes.clear();
    keep.go(0);
    let mut half = vec![0i16; 3072];
    let half_us = 1536 * 2 / u64::from(p.channels) * 1_000_000 / u64::from(p.rate);
    let mut adc = FakeAdc::new(p.rate, p.channels, Signal::Noise(500), 9);
    let mut next_half = start + half_us;
    loop {
        // What was captured while the card worked.
        let now = log.borrow().us;
        while next_half <= now {
            adc.fill(&mut half);
            let ms = (next_half - start) / 1000;
            s.feed(&mut half, ms, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
            next_half += half_us;
        }
        let ms = (now - start) / 1000;
        if ms >= secs * 1000 {
            break;
        }
        if let Some(w) = s.next_write(ms) {
            f.set_position(w.file_at);
            block_on(vol.write(&mut f, &ring[w.at..w.at + w.len])).unwrap();
            s.written(true, ms);
        } else if let Some(j) = keep.next(ms, s.status().written, s.header_ready()) {
            let more = match j {
                Job::Header => {
                    let mut h = [0; MAX_HEADER];
                    let n = s.header(&mut h);
                    let end = f.position();
                    f.set_position(0);
                    block_on(vol.write(&mut f, &h[..n])).unwrap();
                    f.set_position(end);
                    true
                }
                Job::Entry => block_on(vol.write_entry(&mut f)).is_ok(),
                Job::Back => block_on(vol.write_back_one()).unwrap(),
                Job::Room(len) => block_on(vol.reserve(&mut f, len)).is_ok(),
            };
            keep.done(j, more);
        } else {
            log.borrow_mut().us = next_half;
        }
    }
    let l = log.borrow();
    let sound = block_on(vol.first_run(&f)).unwrap().unwrap().0;
    Cost {
        before,
        lost: s.status().dropped_frames * 1000 / u64::from(p.rate),
        outside: l.writes.iter().filter(|w| **w < sound).count(),
        first: l.writes.iter().filter(|w| **w == sound).count(),
    }
}

const SLOW: u64 = 206_000;

/// REC-FIX, 2026-12-31: a WAV recording on the old card lost 1.5 to 6.9 s in
/// 10 s on the player. Part of it was the recorder's own doing: 5 s after the
/// start, and every 5 s then, the header, the entry and the card's table (two
/// copies, dirty again with each 256 KB of room) went out between the sound,
/// each 0.2 s and as long for the way back, with 0.33 s in the ring. In this
/// model: 7 such writes between 5.0 and 7.5 s, 391 ms lost in 12 s, 2,795 ms in 100 s.
/// (The same card's stops of 1.1 s inside the sound are not in it.)
#[test]
fn regress_small_writes_among_the_sound_lost_some_of_it() {
    let wav = Params { rate: 44_100, channels: 2, format: Format::Wav, level: 1 };
    let short = run(wav, 12, SLOW);
    assert!(short.lost == 0 && short.outside <= 1, "{short:?}");
    let long = run(wav, 100, SLOW);
    assert!(long.lost <= 420 && long.outside <= 20, "{long:?}");
    // The user waits for the first sound: five such writes, no more.
    assert!(short.before <= 1_100, "{short:?}");
    let quick = run(wav, 100, 2_000);
    assert!(quick.lost == 0 && quick.before <= 50, "{quick:?}");
}

/// REC-FIX, 2026-12-31: FLAC's header says nothing while the file grows (its
/// counts are 0 until the end), and it was written again every 10 s all the
/// same.
#[test]
fn regress_a_header_that_does_not_change_was_written_again() {
    let p = Params { rate: 44_100, channels: 2, format: Format::Flac, level: 1 };
    let c = run(p, 60, SLOW);
    assert!(c.first == 1 && c.lost == 0, "{c:?}");
}
