//! Lyrics from a card image: found beside the file and in its tags, the
//! same page wherever the song is, a bounded piece of work in each step.

use std::task::{Context, Waker};

use orpheus_apps::lyrics::{Head, Kind, View};
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, Locator, MountOptions, OpenMode, Volume};
use orpheus_library::lyrics::{Ask, Desk, Did, MEM, SMALL};
use orpheus_meta::text::CodePage;

type Vol = Volume<'static, RamDisk>;

fn card() -> Vol {
    let mut d = RamDisk::new(64 * 2048);
    block_on(orpheus_fs::format::format(&mut d, None, 1, &mut [[0u8; 512]; 16])).unwrap();
    let cache: &'static mut [CacheSlot] = Box::leak(vec![CacheSlot::EMPTY; 8].into_boxed_slice());
    block_on(Volume::mount(d, cache, MountOptions::default())).unwrap()
}

fn put(vol: &mut Vol, path: &str, data: &[u8]) -> Locator {
    if let Some((dir, _)) = path.rsplit_once('/').filter(|(d, _)| !d.is_empty()) {
        let _ = block_on(vol.create_dir(dir));
    }
    let mut f = block_on(vol.open(path, OpenMode::Truncate)).unwrap();
    block_on(vol.write(&mut f, data)).unwrap();
    block_on(vol.close(f)).unwrap();
    let mut e = DirEntry::new();
    block_on(vol.stat(path, &mut e)).unwrap();
    e.locator()
}

struct Got {
    head: Head,
    rows: Vec<(u32, String)>,
    cur: usize,
    steps: u32,
}

const LONG: u32 = 200_000;

fn get(vol: &mut Vol, desk: &mut Desk, track: Locator, ms: u32) -> Got {
    desk.ask(Ask { track, ms, duration_ms: LONG });
    let mut cx = Context::from_waker(Waker::noop());
    let (mut e, mut mem) = (DirEntry::new(), [0xA5u8; MEM]);
    for steps in 1..2000 {
        assert!(desk.busy());
        match desk.step(vol, &mut cx, &mut e, &mut mem, CodePage::Windows1252, || true) {
            Did::More => {}
            Did::Page(head) => {
                assert!(!desk.busy());
                let v = View::new(head, &mem);
                assert!(v.covers(ms, LONG), "{head:?} at {ms}");
                let rows = v.iter().map(|(t, s)| (t, s.to_string())).collect();
                return Got { head, rows, cur: v.current(ms, LONG) as usize, steps };
            }
            Did::Idle => panic!("idle with a page wanted"),
        }
    }
    panic!("no end");
}

fn now(g: &Got) -> &str {
    &g.rows[g.cur].1
}

fn id3(frames: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut b = Vec::new();
    for (id, body) in frames {
        b.extend_from_slice(*id);
        b.extend_from_slice(&(body.len() as u32).to_be_bytes());
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(body);
    }
    let n = b.len() as u32;
    let mut f = b"ID3\x03\0\0".to_vec();
    f.extend([(n >> 21) as u8 & 0x7F, (n >> 14) as u8 & 0x7F, (n >> 7) as u8 & 0x7F, n as u8 & 0x7F]);
    f.extend(b);
    for _ in 0..200 {
        f.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        f.resize(f.len() + 413, 0);
    }
    f
}

fn utf16(s: &str, be: bool) -> Vec<u8> {
    let mut b = if be { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
    for u in s.encode_utf16() {
        b.extend(if be { u.to_be_bytes() } else { u.to_le_bytes() });
    }
    b
}

fn stamp(ms: u32) -> String {
    format!("[{:02}:{:02}.{:02}]", ms / 60_000, ms / 1000 % 60, ms / 10 % 100)
}

#[test]
fn beside_the_file() {
    let mut v = card();
    let t = put(&mut v, "/A/Song.mp3", b"x");
    put(&mut v, "/A/Other.lrc", b"[00:01.00]no\n");
    put(&mut v, "/A/song.LRC", "\u{feff}[ti:x]\r\n[offset:+500]\r\n[00:10.50]Eins\r\n[00:20.50]<00:20.50>Zw\u{f6}lf <00:21.00>drei\r\n".as_bytes());
    let mut d = Desk::new();
    let g = get(&mut v, &mut d, t, 21_000);
    assert_eq!(g.rows, [(10_000, "Eins".into()), (20_000, "Zwölf drei".into())]);
    assert_eq!((g.head.kind, g.cur), (Kind::Timed, 1));
    // The next page of the same song: one step.
    assert_eq!(get(&mut v, &mut d, t, 0).steps, 1);
}

/// A chorus carries several times on one line, long after or before them.
#[test]
fn lines_in_any_order() {
    let mut v = card();
    let t = put(&mut v, "/A/Song.flac", b"x");
    let mut lrc = String::new();
    for c in 0..4 {
        for i in (0..50).step_by(4) {
            lrc += &stamp((i + c) * 4000);
        }
        lrc += &format!("chorus {c}\n");
    }
    // (At most eight times are taken from one line: the later ones are lost.)
    put(&mut v, "/A/Song.lrc", lrc.as_bytes());
    let mut d = Desk::new();
    for i in [0u32, 5, 17, 30] {
        let g = get(&mut v, &mut d, t, i * 4000 + 1);
        assert_eq!(now(&g), format!("chorus {}", i % 4));
        assert!(g.rows.windows(2).all(|w| w[1].0 == w[0].0 + 4000));
    }
}

/// More lines than any index would hold: read on from near the place, also
/// after a jump forwards and back.
#[test]
fn a_very_long_song() {
    let mut v = card();
    let t = put(&mut v, "/A/Song.mp3", b"x");
    let mut lrc = String::from("[offset:-1000]\n");
    for i in 0..1500u32 {
        lrc += &format!("{}line number {i} of a very long song\n", stamp(i * 2000));
    }
    assert!(lrc.len() as u32 > 5 * SMALL);
    put(&mut v, "/A/Song.lrc", lrc.as_bytes());
    let mut d = Desk::new();
    for i in [0u32, 20, 45, 1200, 1230, 1499, 3, 700] {
        let g = get(&mut v, &mut d, t, i * 2000 + 1500);
        assert_eq!(now(&g), format!("line number {i} of a very long song"), "{i}");
        assert!(g.cur >= 4.min(i as usize), "{i}: {} rows above", g.cur);
        assert_eq!(g.head.before, g.rows[0].0 > 1000);
        assert_eq!(g.head.after, g.rows.last().unwrap().0 < 1499 * 2000);
        assert!(g.steps <= 9, "{i}: {} steps", g.steps);
    }
    // Followed from start to end: each page in one step.
    let mut ms = 0;
    get(&mut v, &mut d, t, 0);
    while ms < 2_900_000 {
        let g = get(&mut v, &mut d, t, ms);
        assert_eq!(g.steps, 1, "at {ms}");
        ms = g.rows[g.rows.len() - 5].0;
    }
}

#[test]
fn text_without_times() {
    let mut v = card();
    let t = put(&mut v, "/A/Song.mp3", b"x");
    let text: String = (0..100).map(|i| format!("plain line {i} with a few more words\r\n")).collect();
    put(&mut v, "/A/Song.lrc", (text + "\r\n\r\n").as_bytes());
    let mut d = Desk::new();
    for (ms, line) in [(0, 0), (LONG / 2, 50), (LONG, 99), (10_000, 5)] {
        let g = get(&mut v, &mut d, t, ms);
        assert_eq!((g.head.kind, g.head.total), (Kind::Plain, 100));
        assert_eq!(now(&g), format!("plain line {line} with a few more words"));
    }
}

#[test]
fn in_the_tags() {
    let mut v = card();
    let mut d = Desk::new();
    let words = "Première\nZweite Zeile\n\nТретья\n";
    // USLT in every encoding, after a large picture.
    let mut apic = b"\0image/jpeg\0\x03\0".to_vec();
    apic.resize(200_000, 0x55);
    for (i, (enc, desc, body)) in [
        (1u8, utf16("d", false), utf16(words, false)),
        (1, utf16("d", true), utf16(words, true)),
        (3, b"d".to_vec(), words.as_bytes().to_vec()),
    ]
    .into_iter()
    .enumerate()
    {
        let mut f = vec![enc, b'e', b'n', b'g'];
        f.extend(desc);
        f.extend(if enc == 1 { &[0u8, 0][..] } else { &[0u8][..] });
        f.extend(body);
        let t = put(&mut v, &format!("/T/{i}.mp3"), &id3(&[(b"APIC", apic.clone()), (b"USLT", f)]));
        let g = get(&mut v, &mut d, t, 0);
        let rows: Vec<_> = g.rows.iter().map(|r| r.1.as_str()).collect();
        assert_eq!(rows, ["Première", "Zweite Zeile", "", "Третья"], "{i}");
        assert_eq!(g.head.kind, Kind::Plain);
    }
    // SYLT with times goes before USLT; one in MPEG frames is not used.
    for (format, want) in [(2u8, "two"), (1, "plain")] {
        let mut s = vec![3, b'e', b'n', b'g', format, 1, 0];
        for (ms, w) in [(1000u32, "one"), (5000, "\ntwo")] {
            s.extend(w.as_bytes());
            s.push(0);
            s.extend(ms.to_be_bytes());
        }
        let u = b"\x03eng\0plain".to_vec();
        let t = put(&mut v, &format!("/T/s{format}.mp3"), &id3(&[(b"USLT", u), (b"SYLT", s)]));
        assert_eq!(now(&get(&mut v, &mut d, t, 6000)), want);
    }
    // FLAC: a Vorbis comment, here with LRC in it.
    let c = format!("LYRICS={}eins\n{}zwei\n", stamp(1000), stamp(3000));
    let mut vc = 0u32.to_le_bytes().to_vec();
    vc.extend(1u32.to_le_bytes());
    vc.extend((c.len() as u32).to_le_bytes());
    vc.extend(c.as_bytes());
    let mut f = b"fLaC\0\0\0\x22".to_vec();
    f.resize(8 + 34, 0);
    f.push(0x84);
    f.extend(&(vc.len() as u32).to_be_bytes()[1..]);
    f.extend(vc);
    f.resize(9000, 0);
    let t = put(&mut v, "/T/f.flac", &f);
    let g = get(&mut v, &mut d, t, 3500);
    assert_eq!((now(&g), g.head.kind), ("zwei", Kind::Timed));
}

/// A folder of 3,000 songs is looked through in small steps; an album
/// without any `.lrc` only once.
#[test]
fn folders_in_pieces() {
    let mut v = card();
    let mut last = put(&mut v, "/A/none 0.mp3", b"x");
    for i in 1..300 {
        last = put(&mut v, &format!("/A/none {i}.mp3"), b"x");
    }
    let mut d = Desk::new();
    let g = get(&mut v, &mut d, last, 0);
    assert_eq!(g.head.kind, Kind::None);
    assert!(g.steps >= 300 / 16, "{}", g.steps);
    let mut e = DirEntry::new();
    block_on(v.stat("/A/none 7.mp3", &mut e)).unwrap();
    assert!(get(&mut v, &mut d, e.locator(), 0).steps <= 3);
    // The card was elsewhere: a new `.lrc` is seen.
    put(&mut v, "/A/none 7.lrc", b"[00:00.00]here\n");
    d.forget();
    assert_eq!(now(&get(&mut v, &mut d, e.locator(), 0)), "here");
}

/// Whatever the bytes are, there is an end and a page in order.
#[test]
fn hostile_bytes() {
    let mut v = card();
    let mut seed = 0x1234_5678_9ABC_DEF1u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let parts: [&[u8]; 14] = [
        b"[",
        b"]",
        b"00:01.00",
        b"[99:59.99]",
        b"<",
        b">",
        b"\n",
        b"\r",
        b"[offset:-99999999]",
        b"\0",
        b"abc ",
        &[0xFF, 0xFE],
        &[0xE2, 0x82],
        b"[00:00.00][00:00.00]",
    ];
    for i in 0..300 {
        let mut b = Vec::new();
        let n = [40, 700, 12_000][i % 3];
        while b.len() < n {
            b.extend_from_slice(parts[(rnd() % 14) as usize]);
        }
        if i % 7 == 0 {
            b.retain(|c| *c != b'\n' && *c != b'\r');
        }
        let mut u = vec![(i % 4) as u8, b'e', b'n', b'g', 0, 0];
        u.extend(&b);
        let t = put(&mut v, &format!("/H/{i}.mp3"), &id3(&[(if i % 5 == 0 { b"SYLT" } else { b"USLT" }, u)]));
        if i % 2 == 0 {
            put(&mut v, &format!("/H/{i}.lrc"), &b);
        }
        let mut d = Desk::new();
        for _ in 0..4 {
            let ms = (rnd() % 7_000_000) as u32;
            d.ask(Ask { track: t, ms, duration_ms: LONG });
            let mut cx = Context::from_waker(Waker::noop());
            let (mut e, mut mem) = (DirEntry::new(), [0u8; MEM]);
            let mut steps = 0;
            let h = loop {
                steps += 1;
                assert!(steps < 200, "{i} does not end");
                if let Did::Page(h) =
                    d.step(&mut v, &mut cx, &mut e, &mut mem, CodePage::Windows1251, || true)
                {
                    break h;
                }
            };
            let v = View::new(h, &mem);
            let times: Vec<_> = v.iter().map(|r| r.0).collect();
            assert!(times.is_sorted());
        }
    }
}
