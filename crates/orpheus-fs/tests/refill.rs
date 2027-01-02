//! A file read as the player's stream ring reads it, beside music: what one
//! refill costs in card commands.

mod common;

use common::*;
use orpheus_fs::host::{RamDisk, TimedDisk, block_on, stream_as_read};
use orpheus_fs::{CacheSlot, DirEntry, File, MountOptions, OpenMode, Volume};

type Timed<'c> = Volume<'c, TimedDisk<RamDisk>>;

/// (Commands of all refills, of the longest.)
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cost {
    all: u32,
    most: u32,
}

/// `len` bytes of `/a` on `fmt`, broken at each of `breaks`.
fn with_file<'c>(
    name: &str,
    fmt: Fmt,
    len: usize,
    breaks: &[usize],
    cache: &'c mut [CacheSlot],
) -> Timed<'c> {
    let img = scratch(name).join("fs.img");
    make_image(&img, fmt);
    let disk = TimedDisk::new(RamDisk::load(&img).unwrap(), TimedDisk::<RamDisk>::FAST_US);
    std::fs::remove_file(&img).unwrap();
    let mut vol = block_on(Volume::mount(disk, cache, MountOptions::default())).unwrap();
    let data: Vec<u8> = (0..len).map(|i| (i / 512 * 7 + i) as u8).collect();
    block_on(async {
        let mut a = vol.open("/a", OpenMode::CreateNew).await.unwrap();
        let mut b = vol.open("/b", OpenMode::CreateNew).await.unwrap();
        let mut from = 0;
        for &to in breaks.iter().chain([&len]) {
            vol.write(&mut a, &data[from..to]).await.unwrap();
            vol.write(&mut b, &[1; 40_000]).await.unwrap();
            from = to;
        }
        vol.close(a).await.unwrap();
        vol.close(b).await.unwrap();
        vol.flush().await.unwrap();
    });
    vol
}

/// All of `/a` in refills of `n`; `whole`: by `read` alone, as it was.
/// Between two refills others use the cache.
fn play(vol: &mut Timed<'_>, n: usize, whole: bool) -> Cost {
    let mut cost = Cost { all: 0, most: 0 };
    let mut buf = vec![0u8; n];
    block_on(async {
        let mut f: File = vol.open("/a", OpenMode::Read).await.unwrap();
        let mut other = vol.open("/b", OpenMode::Read).await.unwrap();
        loop {
            for i in 0..8 {
                other.set_position(i * 1_024);
                vol.read(&mut other, &mut [0; 32]).await.unwrap();
            }
            let c = vol.device().commands;
            let mut got = 0;
            while got < n {
                let mut m = n - got;
                if !whole && vol.known(&f, m) < m {
                    m = vol.find_on(&mut f, m).await.unwrap();
                }
                match vol.read(&mut f, &mut buf[got..got + m]).await.unwrap() {
                    0 => break,
                    k => got += k,
                }
            }
            let c = vol.device().commands - c;
            cost.all += c;
            cost.most = cost.most.max(c);
            if got == 0 {
                return cost;
            }
        }
    })
}

/// Bug (the player, 8a4c4e5b, 2026-12-31): a dense FLAC of 65 MB lost 17 ms
/// of sound at the same place, 33.4 s into it, in every run: one refill of
/// the stream ring took 36 ms. An older, shorter file of the same name had
/// ended there (and in two more songs where they lost sound), so the file
/// goes on elsewhere on the card; a read looked up the whole piece it came
/// to, 29 card commands for 57 MB, and the first read of a file as much. Now
/// a refill looks up what it reads, and uses the sector of the FAT up.
#[test]
fn regress_a_break_in_a_long_file_held_a_refill_up() {
    const LEN: usize = 65_500_000;
    let many: Vec<usize> = (1..200).map(|i| i * 327_680).collect();
    for fmt in [
        Fmt::Fat(16, 8, 200),
        Fmt::Fat(16, 64, 300),
        Fmt::Fat(32, 8, 300),
        Fmt::Fat(32, 32, 1_200),
        Fmt::ExFat(4_096, 200),
        Fmt::ExFat(32_768, 200),
    ] {
        for (pieces, breaks) in [("one", &[][..]), ("two", &[8_110_080]), ("many", &many)] {
            for n in [8_192, 16_384] {
                let mut c = vec![CacheSlot::EMPTY; 8];
                let mut vol = with_file("refill", fmt, LEN, breaks, &mut c);
                let (was, is) = (play(&mut vol, n, true), play(&mut vol, n, false));
                let what = format!("{}, {pieces}, {n}: was {was:?}, is {is:?}", fmt.label());
                println!("{what}");
                assert!(is.all <= was.all && is.most <= 3, "{what}");
                if pieces == "two" && fmt == Fmt::Fat(32, 32, 1_200) {
                    assert!(was.most > 25, "{what}");
                }
            }
        }
    }
}

#[test]
fn the_same_bytes_as_read() {
    for fmt in matrix() {
        for breaks in [&[][..], &[40_960], &[4_096, 12_288, 65_536, 131_072]] {
            let mut c = cache();
            let mut vol = with_file(&format!("stream-{}", fmt.label()), fmt, 200_001, breaks, &mut c);
            block_on(async {
                let (mut cur, mut e) = (vol.root(), DirEntry::new());
                while vol.read_dir(&mut cur, &mut e).await.unwrap() {
                    for n in [100, 8_192, 16_384] {
                        stream_as_read(&mut vol, &e, &mut vec![0; n]).await.unwrap();
                    }
                }
            });
        }
    }
}
