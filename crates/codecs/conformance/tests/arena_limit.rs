//! The largest streams the player's decoder arena takes (RAM-1, 02 §1.3).
//!
//! Since the DSP's piece buffer lies in the bytes the arena keeps free of
//! the decoder, two things must hold at the very limit: the limit is what it
//! was (62,368 bytes for one file), and a decoder that uses all of them
//! plays right while the pieces and the chores write all over the rest.
//! The split is the firmware's own (`pool::beside_decoder`).

use orpheus_audio::ContainerInfo;
use orpheus_audio::pool::{SPARE, beside_decoder};
use orpheus_codec_conformance::drive::{Cfg, Next, budget, decode_file, open, probe, source, step};

/// The firmware's: 64 KiB less the library's state.
const ARENA: usize = 64 * 1024 - 1120;
const LIMIT: usize = 62_368;

/// 0.4 s of two sines in blocks of 7,602 samples, the longest whose need
/// (62,365 bytes) is within the limit: `ffmpeg -c:a flac -frame_size 7602`.
const FLAC: &[u8] = include_bytes!("../../flac/tests/data/block_7602.flac");
/// 0.4 s of two sines, libvorbis quality 3.
const VORBIS: &[u8] = include_bytes!("../../vorbis/tests/data/sine_44100_2.ogg");

/// Play `file` as the firmware does: the arena split once, then after every
/// block its samples through the piece buffer, then a chore that overwrites
/// every spare byte. The decoder's need and the samples, or `None` if the
/// arena is too small.
fn play(file: &[u8], ext: &str) -> Option<(usize, Vec<i32>)> {
    let cfg = Cfg::device(ARENA);
    let mut src = source(file, &cfg);
    let (format, mp4) = probe(&mut src, &cfg, Some(ext)).unwrap();
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let need = need_of(file, ext);
    let mut mem = vec![0u64; ARENA / 8];
    let arena: &mut [u8] = bytemuck::cast_slice_mut(&mut mem);
    let (dec_mem, beside) = beside_decoder(arena, need)?;
    let (mut d, _, plan) = open(&mut src, &cfg, format, &hint, dec_mem).unwrap();
    assert_eq!(plan, need);
    let mut spare = beside.spare().unwrap();
    let (mut pcm, mut out) = (Vec::new(), Vec::new());
    let (mut corrupt, mut ns) = Default::default();
    for i in 0..budget(file.len()) {
        let end = step(&mut d, &mut src, &cfg, &mut pcm, &mut corrupt, &mut ns).unwrap();
        for part in pcm.chunks(512) {
            let piece = spare.piece32(512);
            assert_eq!(piece.len(), 512);
            piece[..part.len()].copy_from_slice(part);
            out.extend_from_slice(&piece[..part.len()]);
        }
        pcm.clear();
        spare.bytes().fill(i as u8 ^ 0xA5);
        if let Some(Next::End) = end {
            assert_eq!(corrupt, 0);
            return Some((need, out));
        }
    }
    panic!("no end");
}

/// What the stream's plan asks for.
fn need_of(file: &[u8], ext: &str) -> usize {
    let cfg = Cfg::whole(1 << 20);
    decode_file(file, &cfg, Some(ext)).unwrap().arena_plan
}

fn alone(file: &[u8], ext: &str) -> Vec<i32> {
    decode_file(file, &Cfg::whole(1 << 20), Some(ext)).unwrap().pcm
}

#[test]
fn the_limit_is_what_it_was() {
    // Until RAM-1: `plan.arena + SPARE > arena.len()` was refused.
    assert_eq!(ARENA - SPARE, LIMIT);
}

#[test]
fn flac_with_the_longest_blocks_plays() {
    let (need, pcm) = play(FLAC, "flac").unwrap();
    // (32-bit x86 aligns a `u64` to 4 bytes, the player to 8.)
    assert_eq!(need, 62_365 - (8 - align_of::<u64>()));
    assert!(pcm.len() == 2 * 17_640 && pcm == alone(FLAC, "flac"));
    // One sample more per block (STREAMINFO's maximum): over the limit.
    let mut f = FLAC.to_vec();
    assert_eq!(f[10..12], 7602u16.to_be_bytes());
    f[10..12].copy_from_slice(&7603u16.to_be_bytes());
    let cfg = Cfg::device(ARENA);
    let mut src = source(&f, &cfg);
    let (format, mp4) = probe(&mut src, &cfg, Some("flac")).unwrap();
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let need = orpheus_codecs::inspect(format, &src, &hint).unwrap().arena;
    assert_eq!(need, 62_373 - (8 - align_of::<u64>()));
    let mut mem = vec![0u8; ARENA];
    assert!(beside_decoder(&mut mem, need).is_none());
}

#[test]
fn vorbis_at_the_limit_plays() {
    let base = need_of(VORBIS, "ogg");
    let reference = alone(VORBIS, "ogg");
    // The need is odd whatever the tables: 62,367 is the largest within the
    // limit, 62,369 the smallest over it.
    assert_eq!(base % 2, 1);
    let largest = with_need(VORBIS, base, LIMIT - 1);
    let (need, pcm) = play(&largest, "ogg").unwrap();
    assert_eq!(need, 62_367);
    // The added codebooks are used by nothing: same sound.
    assert!(!pcm.is_empty() && pcm == reference);
    let over = with_need(VORBIS, base, LIMIT + 1);
    assert_eq!(need_of(&over, "ogg"), 62_369);
    assert!(play(&over, "ogg").is_none());
}

// ------------------------------------------- a Vorbis file that needs more

/// LSB-first bits of a packet.
struct Rd<'a>(&'a [u8], usize);

impl Rd<'_> {
    fn get(&mut self, n: usize) -> u64 {
        let v = (0..n).fold(0, |v, i| {
            let at = self.1 + i;
            v | u64::from(self.0[at / 8] >> (at % 8) & 1) << i
        });
        self.1 += n;
        v
    }
}

#[derive(Default)]
struct Wr(Vec<u8>, usize);

impl Wr {
    fn put(&mut self, v: u64, n: usize) {
        for i in 0..n {
            if self.1 % 8 == 0 {
                self.0.push(0);
            }
            *self.0.last_mut().unwrap() |= ((v >> i & 1) as u8) << (self.1 % 8);
            self.1 += 1;
        }
    }
}

fn ilog(v: u64) -> usize {
    (64 - v.leading_zeros()) as usize
}

/// Skip one codebook (Vorbis I §3.2.1).
fn skip_book(r: &mut Rd<'_>) {
    assert_eq!(r.get(24), 0x56_4342);
    let (dims, entries) = (r.get(16), r.get(24));
    if r.get(1) == 1 {
        r.get(5);
        let mut e = 0;
        while e < entries {
            e += r.get(ilog(entries - e));
        }
    } else {
        let sparse = r.get(1) == 1;
        for _ in 0..entries {
            if !sparse || r.get(1) == 1 {
                r.get(5);
            }
        }
    }
    let lookup = r.get(4);
    if lookup != 0 {
        r.get(32);
        r.get(32);
        let bits = r.get(4) as usize + 1;
        r.get(1);
        let n = if lookup == 1 {
            (1u64..).take_while(|v| v.checked_pow(dims as u32).is_some_and(|p| p <= entries)).last().unwrap()
        } else {
            entries * dims
        };
        r.1 += n as usize * bits;
    }
}

/// A codebook of `entries` codewords of two lengths that fill the code tree
/// (the decoder refuses an incomplete one); with `values` a table of one
/// 1-bit value per entry.
fn put_book(w: &mut Wr, entries: u64, values: bool) {
    let len = ilog(entries) - 1;
    let short = (2 << len) - entries;
    w.put(0x56_4342, 24);
    w.put(1, 16);
    w.put(entries, 24);
    w.put(1, 1);
    w.put(len as u64 - 1, 5);
    w.put(short, ilog(entries));
    if short < entries {
        w.put(entries - short, ilog(entries - short));
    }
    w.put(if values { 2 } else { 0 }, 4);
    if values {
        w.put(0, 32);
        w.put(0, 32);
        w.put(0, 4);
        w.put(0, 1);
        w.put(0, entries as usize);
    }
}

/// `file` (whose need is `base`) with two more codebooks that nothing uses,
/// so that it needs `want` bytes.
fn with_need(file: &[u8], base: usize, want: usize) -> Vec<u8> {
    // Pages: (flags, granule, serial, body), and the packets of the headers.
    let mut pages = Vec::new();
    let mut at = 0;
    while at < file.len() {
        let segs = usize::from(file[at + 26]);
        let lace = &file[at + 27..at + 27 + segs];
        let body = at + 27 + segs;
        let len: usize = lace.iter().map(|&l| usize::from(l)).sum();
        pages.push((at..body, lace.to_vec(), file[body..body + len].to_vec()));
        at = body + len;
    }
    // Page 0 is the identification header; the other two headers end a page.
    let (mut packets, mut cur, mut used) = (Vec::new(), Vec::new(), 0);
    for (_, lace, body) in &pages[1..] {
        let mut o = 0;
        for &l in lace {
            cur.extend_from_slice(&body[o..o + usize::from(l)]);
            o += usize::from(l);
            if l < 255 {
                packets.push(std::mem::take(&mut cur));
            }
        }
        used += 1;
        if packets.len() >= 2 {
            break;
        }
    }
    assert!(packets.len() == 2 && cur.is_empty() && packets[1][0] == 5);
    let setup = &packets[1];
    let mut r = Rd(setup, 56);
    let books = r.get(8) + 1;
    (0..books).for_each(|_| skip_book(&mut r));
    let cut = r.1;
    // A book is 36 bytes, a tree node 4 (one less than entries), a value 2.
    let more = (want - base) as u64 - 2 * (36 - 4);
    let small = if (more - 6 * 2) % 4 == 0 { 2 } else { 3 };
    let mut w = Wr::default();
    setup[..7].iter().for_each(|&b| w.put(u64::from(b), 8));
    w.put(books - 1 + 2, 8);
    let mut r = Rd(setup, 64);
    (64..cut).for_each(|_| w.put(r.get(1), 1));
    put_book(&mut w, small, true);
    put_book(&mut w, (more - 6 * small) / 4, false);
    (cut..8 * setup.len()).for_each(|_| w.put(r.get(1), 1));
    let headers = [packets[0].clone(), w.0];

    let mut out = file[..pages[1].0.start].to_vec();
    let mut lace = Vec::new();
    for p in &headers {
        lace.extend(std::iter::repeat_n(255u8, p.len() / 255));
        lace.push((p.len() % 255) as u8);
    }
    assert!(lace.len() <= 255);
    let mut put = |head: &[u8], seq: u32, lace: &[u8], body: &[u8]| {
        let start = out.len();
        out.extend_from_slice(&head[..18]);
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.push(lace.len() as u8);
        out.extend_from_slice(lace);
        out.extend_from_slice(body);
        let crc = orpheus_ogg::crc_update(0, &out[start..]);
        out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
    };
    // The first of their pages: not marked as continued, granule 0.
    put(&file[pages[1].0.clone()], 1, &lace, &headers.concat());
    for (i, (head, lace, body)) in pages[1 + used..].iter().enumerate() {
        put(&file[head.clone()], 2 + i as u32, lace, body);
    }
    out
}
