//! AU-14b, the rest of Pictures through the real screens: the thumbnail
//! grid and its cache, full size with panning, the remembered rotation, Set
//! as wallpaper, Delete, the slideshow's order. Most pictures here are of
//! one colour, so that a frame says which file it shows.

use orpheus_apps::photos::{CELLS, cell};
use orpheus_apps::services::{BrowseService, playlist_event};
use orpheus_fs::host::block_on;
use orpheus_fs::{DirEntry, OpenMode};
use orpheus_img::thumb::THUMBS;
use orpheus_sim::apps::HostServices;
use orpheus_sim::fallback::HexFont;
use orpheus_sim::media::Media;
use orpheus_sim::photos::Photos;
use orpheus_sim::{AppSim, Sim, photo_card, pictures};

/// Colour `i` of 64: far apart in RGB565.
fn colour(i: usize) -> [u8; 3] {
    [i % 4, i / 4 % 4, i / 16 % 4].map(|v| [24, 96, 168, 240][v])
}

/// The number of a pixel's colour.
fn number(px: u16) -> Option<usize> {
    let [r, g, b] = orpheus_ui::color::to_rgb888(px);
    (0..64).find(|&i| colour(i).iter().zip([r, g, b]).all(|(&a, b)| a.abs_diff(b) <= 8))
}

fn name(i: usize) -> String {
    format!("p{i:02}.bmp")
}

/// A card with `n` pictures `/Pictures/pNN.bmp` of colour NN.
fn sim(n: usize) -> AppSim {
    let files: Vec<(String, Vec<u8>)> = (0..n)
        .map(|i| (format!("/Pictures/{}", name(i)), pictures::bmp(16, 16, &[colour(i); 256])))
        .chain([("/Music/Podcasts/One.mp3".to_string(), Vec::new())])
        .collect();
    let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    let media = Media::with_card(photo_card::with(&files)).expect("the card mounts");
    Sim::with_sys(HostServices::with_media(media), Box::new(HexFont::subset()))
}

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

const GRID: &str = "next*5 ok wait:1500 expect-screen:Pictures";

/// The pictures on the card.
fn on_card(s: &mut AppSim) -> Vec<String> {
    let mut v: Vec<String> = s.sys.media.ls("/Pictures").expect("the folder");
    v.retain(|n| n.starts_with('p'));
    v.sort();
    v
}

/// The file the viewer shows.
fn shown(s: &mut AppSim) -> String {
    s.draw();
    assert_eq!(s.screen(), "PictureViewer");
    name(number(s.fb[64 * 128 + 64]).unwrap_or_else(|| panic!("{:04x}", s.fb[64 * 128 + 64])))
}

/// The files the grid shows, by cell.
fn cells(s: &mut AppSim) -> Vec<Option<String>> {
    s.draw();
    assert_eq!(s.screen(), "Pictures");
    (0..CELLS)
        .map(|i| {
            let r = cell(i);
            let at = usize::from((14 + r.y + 3).unsigned_abs()) * 128 + usize::from((r.x + 3).unsigned_abs());
            number(s.fb[at]).map(name)
        })
        .collect()
}

/// Move the menu's or a dialog's focus to its last entry and take it.
const DELETE: &str = "menu up ok wait:50 next ok wait:50";
const ASK: &str = "menu up ok wait:50";

/// Bug (wp/au12b, 2026-12-25; here in both views of Pictures and in the
/// viewer): Delete's question named one file, and the answer deleted the
/// one that was current by then.
#[test]
fn regress_delete_takes_the_file_it_asked_about() {
    for grid in [1, 0] {
        let mut s = sim(6);
        run(&mut s, &format!("set:0x0D04={grid} {GRID}"));
        run(&mut s, if grid == 1 { "next*3" } else { "down*3" });
        // Files' menu: Slideshow, Thumbnails, Properties, Rename…, Delete…
        run(&mut s, "menu down*4 ok wait:50");
        assert!(s.shell.dialog_open());
        // A file comes before it in the listing while the question is up.
        let v = s.sys.media.volume();
        let f = block_on(v.open("/Pictures/a.bmp", OpenMode::CreateNew)).unwrap();
        block_on(v.close(f)).unwrap();
        s.sys.refresh();
        run(&mut s, "wait:200 next ok wait:200");
        assert!(!s.shell.dialog_open());
        assert_eq!(on_card(&mut s), [0, 1, 2, 4, 5].map(name), "grid {grid}");
    }
}

/// The same with the slideshow, which goes on under the question.
#[test]
fn regress_delete_during_a_slideshow() {
    let mut s = sim(6);
    run(&mut s, &format!("{GRID} next*2 ok wait:100 menu ok back wait:50"));
    let asked = shown(&mut s);
    assert_eq!(asked, name(2));
    run(&mut s, ASK);
    assert!(s.shell.dialog_open());
    run(&mut s, "wait:12000 next ok wait:3000");
    let left = on_card(&mut s);
    assert_eq!(left, [0, 1, 3, 4, 5].map(name));
    // It goes on over the files there are.
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..80 {
        run(&mut s, "wait:1000");
        seen.insert(shown(&mut s));
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), left);
}

#[test]
fn delete_in_the_viewer_goes_to_a_neighbour() {
    let mut s = sim(4);
    run(&mut s, &format!("{GRID} next*1 ok wait:100"));
    assert_eq!(shown(&mut s), name(1));
    // No is no.
    run(&mut s, &format!("{ASK} ok wait:100"));
    assert_eq!((shown(&mut s), on_card(&mut s).len()), (name(1), 4));
    run(&mut s, &format!("{DELETE} wait:3000"));
    assert_eq!((shown(&mut s), on_card(&mut s).len()), (name(2), 3));
    run(&mut s, "next wait:100");
    assert_eq!(shown(&mut s), name(3));
    // The last one: the one before it.
    run(&mut s, &format!("{DELETE} wait:3000"));
    assert_eq!(shown(&mut s), name(2));
    run(&mut s, "prev wait:100");
    assert_eq!(shown(&mut s), name(0));
    // The grid shows what is left.
    run(&mut s, "back wait:500");
    let c = cells(&mut s);
    assert_eq!(c[..3], [Some(name(0)), Some(name(2)), None]);
    run(&mut s, &format!("prev ok wait:100 {DELETE} wait:3000"));
    assert_eq!(shown(&mut s), name(2));
    run(&mut s, &format!("{DELETE} wait:3000"));
    assert_eq!(s.screen(), "Pictures", "nothing is left to show");
    assert_eq!(on_card(&mut s).len(), 0);
}

/// A file that cannot be deleted: it stays, and that is said.
#[test]
fn a_failed_delete_is_said() {
    let mut s = sim(3);
    run(&mut s, &format!("{GRID} ok wait:100 {ASK}"));
    // Somebody else took it (a computer, the card reader).
    block_on(s.sys.media.volume().remove("/Pictures/p00.bmp")).unwrap();
    s.sys.media.log.clear();
    run(&mut s, "next ok wait:300");
    assert!(s.sys.media.log.iter().any(|l| *l == format!("playlist event {}", playlist_event::FAILED)));
    assert_eq!(on_card(&mut s), [1, 2].map(name), "nothing else was deleted");
    // The picture is not shown from memory: it cannot be read any more.
    run(&mut s, "wait:4000");
    assert_eq!(s.screen(), "PictureViewer");
    run(&mut s, "next wait:300");
    assert!([1, 2].map(name).contains(&shown(&mut s)));
}

/// Pictures that come after the frame, as on the player, and now and then
/// not at all: every journey ends in the same frame.
#[test]
fn pictures_after_the_frame_end_the_same() {
    let wall = "set:wallpaper=/Pictures/Lake.bmp set:0x0306=1";
    let open = format!("set:photocard=1 {GRID}");
    for script in [
        format!("{wall} wait:100"),
        format!("{wall} next down next wait:100"),
        format!("{wall} menu wait:300 back wait:300"),
        format!("{wall} vol+ wait:5000"),
        format!("{wall} set:playing=1 power down expect-screen:Lock wait:100"),
        format!("{wall} next ok wait:100 back wait:100"),
        open.clone(),
        format!("{open} next*2 down*3 wait:1000"),
        format!("{open} prev wait:1000"),
        format!("{open} menu wait:100 back wait:1000"),
        format!("{open} next*2 ok wait:100"),
        format!("{open} next*2 ok wait:100 ok wait:100"),
        format!("{open} next*2 ok wait:100 ok*2 wait:100"),
        format!("{open} next*2 ok wait:100 ok wait:100 ok wait:100 down wait:50 hold:next wait:200"),
        format!("{open} next*2 ok wait:100 down wait:100 back wait:1000"),
        format!("{open} next*2 ok wait:100 next wait:100 ok wait:100 ok wait:100 menu wait:50 back wait:100"),
        format!("{open} next*2 ok wait:100 {DELETE} wait:5000"),
        format!("{open} next*2 ok wait:100 menu down*7 ok wait:5000"),
    ] {
        let end = |pre: &str| {
            let mut s = AppSim::new();
            run(&mut s, &format!("{pre} {script}"));
            s.draw();
            s.fb
        };
        let want = end("");
        assert_eq!(end("set:picio=on"), want, "{script}");
        for n in [1, 2, 5] {
            assert_eq!(end(&format!("set:picio=on set:picdrop={n}")), want, "{n} dropped: {script}");
        }
    }
}

/// Any keys in the grid, the viewer, their menus and questions, with the
/// slideshow running: what is on the screen is on the card, a deletion takes
/// one file, a full redraw changes nothing.
#[test]
fn any_keys() {
    let mut x = 0x1234_5678u32;
    let mut next = |n: u32| {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (x >> 12) % n
    };
    let mut deleted = 0;
    for round in 0..40 {
        let mut s = sim(12);
        run(&mut s, &format!("set:picio={} {GRID}", if round % 2 == 0 { "on" } else { "off" }));
        let mut had = on_card(&mut s);
        for _ in 0..120 {
            let k = match next(20) {
                0..3 => "next",
                3..5 => "prev",
                5..7 => "down",
                7..9 => "up",
                9..12 => "ok",
                12..14 => "menu",
                14 => "back",
                15 => "hold:next",
                16 => "set:picdrop=1",
                17 | 18 => DELETE,
                _ => "wait:5000",
            };
            run(&mut s, &format!("{k} wait:40"));
            if !matches!(s.screen(), "Pictures" | "PictureViewer") {
                run(&mut s, "hold:back hold:back wait:100");
                if s.at_home() {
                    run(&mut s, "goto:Home wait:50");
                    break;
                }
            }
            let has = on_card(&mut s);
            assert!(has.len() + 1 >= had.len() && has.iter().all(|f| had.contains(f)));
            deleted += had.len() - has.len();
            had = has;
            if s.shell.overlay_shown() {
                continue;
            }
            // Long enough for a dropped picture.
            run(&mut s, "wait:200");
            if s.shell.overlay_shown() {
                continue;
            }
            s.draw();
            let frame = s.fb.clone();
            s.shell.invalidate();
            s.draw();
            assert!(frame == s.fb, "a full redraw differs on {}", s.screen());
            if s.screen() == "PictureViewer" {
                assert!(had.contains(&shown(&mut s)));
            } else {
                assert!(cells(&mut s).iter().flatten().all(|n| had.contains(n)));
            }
        }
    }
    assert!(deleted > 20, "{deleted} deleted");
}

/// The cache: made while nothing plays, only for the page on the screen,
/// under `/.orpheus/` only; found again at the next start; gone with Clear
/// caches, but not the wallpaper.
#[test]
fn thumbnails_are_cached_on_the_card() {
    let mut s = sim(30);
    run(&mut s, "set:queue=podcast next*5 ok wait:3000 expect-screen:Pictures");
    assert_eq!(cells(&mut s), vec![None; 9], "the decoder has the memory");
    assert_eq!(s.sys.media.photos.borrow().made, (0, 0));
    assert!(s.sys.media.ls(THUMBS.dir).is_none_or(|v| v.is_empty()));
    // The music stops while the grid is open.
    s.sys.media.set_resume("/Music/Podcasts/One.mp3");
    run(&mut s, "wait:2000");
    let page: Vec<_> = (0..9).map(|i| Some(name(i))).collect();
    assert_eq!(cells(&mut s), page);
    let made = s.sys.media.photos.borrow().made.0;
    assert!(made <= 18, "{made}: more than the pages looked at");
    // On the card, and found by the next start.
    assert!(s.sys.media.ls(THUMBS.dir).unwrap().len() > 1);
    let mut p = Photos::default();
    p.load(s.sys.media.volume());
    s.sys.media.photos.replace(p);
    run(&mut s, "back wait:50 ok wait:20");
    assert_eq!(cells(&mut s), page);
    assert_eq!(s.sys.media.photos.borrow().made.0, 0);
    // With music, what is in the cache is shown.
    run(&mut s, "back wait:50 set:queue=podcast ok wait:200");
    assert_eq!(cells(&mut s), page);
    run(&mut s, "set:wallpaper=/Pictures/p03.bmp wait:50");
    assert!(s.sys.media.clear_caches());
    assert!(s.sys.media.ls(THUMBS.dir).is_none_or(|v| v.is_empty()));
    assert!(s.sys.media.ls("/.orpheus").unwrap().iter().any(|n| n == "wallpaper.ywp"));
}

/// Thousands of pictures: a held key reaches the end, and only pages that
/// were looked at get thumbnails; the cache stays under its limit.
#[test]
fn a_folder_of_thousands() {
    let one = pictures::bmp(2, 2, &[[200, 40, 40]; 4]);
    let files: Vec<(String, Vec<u8>)> =
        (0..3000).map(|i| (format!("/Pictures/{i:04}.bmp"), one.clone())).collect();
    let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    let media = Media::with_card(photo_card::with(&files)).expect("mounts");
    let mut s = Sim::with_sys(HostServices::with_media(media), Box::new(HexFont::subset()));
    run(&mut s, &format!("{GRID} hold:down:9000 wait:1500"));
    assert_eq!(cells(&mut s).iter().filter(|c| c.is_none()).count(), 9, "(not a test colour)");
    let made = s.sys.media.photos.borrow().made.0;
    assert!((9..400).contains(&made), "{made} made");
    run(&mut s, "ok wait:200 expect-screen:PictureViewer");
    let mut total = 0;
    let v = s.sys.media.volume();
    let mut cur = block_on(v.open_dir(THUMBS.dir)).unwrap();
    let mut e = DirEntry::new();
    while block_on(v.read_dir(&mut cur, &mut e)).unwrap() {
        if !e.is_dir() {
            total += e.size();
        }
    }
    let slot = u64::from(THUMBS.w) * u64::from(THUMBS.h) * 2 + 64;
    let limit = u64::from(THUMBS.buckets) * (u64::from(THUMBS.slots) * slot + 4096);
    assert!(total > 0 && total <= limit, "{total} of {limit}");
    println!("cache limit {limit} B");
}

/// An EXIF thumbnail is used, turned as the photo is; so is the rotation
/// chosen in the viewer, which is remembered.
#[test]
fn orientation_and_the_remembered_rotation() {
    let mut s = AppSim::new();
    run(&mut s, &format!("set:photocard=1 {GRID}"));
    let (made, exif) = s.sys.media.photos.borrow().made;
    assert_eq!((made, exif), (8, 1));
    let part = |s: &mut AppSim, i: u32| {
        s.draw();
        let r = cell(i);
        let mut v = Vec::new();
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                v.push(orpheus_ui::color::to_rgb888(
                    s.fb[(usize::from((y + 14).unsigned_abs())) * 128 + usize::from(x.unsigned_abs())],
                ));
            }
        }
        v
    };
    // Cells 2 and 3: the same picture, one stored on its side.
    let apart = |a: &[[u8; 3]], b: &[[u8; 3]]| {
        a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>()
            / (3 * a.len() as u64)
    };
    let (a, b) = (part(&mut s, 2), part(&mut s, 3));
    assert!(apart(&a, &b) < 14, "{}", apart(&a, &b));
    // Turned in the viewer: so is the thumbnail, and the picture next time.
    run(&mut s, "next*2 ok wait:100");
    let plain = s.fb.clone();
    run(&mut s, "down wait:100");
    let turned = s.fb.clone();
    assert_ne!(plain, turned);
    run(&mut s, "back wait:500");
    let c = part(&mut s, 2);
    assert!(apart(&a, &c) > 20, "{}", apart(&a, &c));
    assert!(apart(&b, &part(&mut s, 3)) == 0, "no other");
    run(&mut s, "ok wait:100");
    assert_eq!(s.fb, turned);
    let mut p = Photos::default();
    p.load(s.sys.media.volume());
    s.sys.media.photos.replace(p);
    run(&mut s, "next wait:100 prev wait:100");
    assert_eq!(s.fb, turned, "from the card");
    run(&mut s, "up wait:100 next wait:100 prev wait:100");
    assert_eq!(s.fb, plain, "turned back");
}

/// Full size: the pixels of the picture, one to one; the keys move the
/// part; at an edge Prev and Next leave; OK is the whole picture again.
#[test]
fn full_size_pans() {
    // Every pixel says where it is.
    let (w, h) = (400u32, 300u32);
    let px: Vec<[u8; 3]> = (0..w * h).map(|i| [(i % w / 16 * 8) as u8, (i / w / 16 * 8) as u8, 0]).collect();
    let files = [
        ("/Pictures/a.bmp", pictures::bmp(w, h, &px)),
        ("/Pictures/p05.bmp", pictures::bmp(16, 16, &[colour(5); 256])),
    ];
    let media = Media::with_card(photo_card::with(&files)).expect("mounts");
    let mut s = Sim::with_sys(HostServices::with_media(media), Box::new(HexFont::subset()));
    run(&mut s, &format!("{GRID} ok wait:100 ok*2 wait:100"));
    let at = |s: &mut AppSim| {
        s.draw();
        // The part that is nearest to the frame's first row and column.
        let c = |x: usize, y: usize| orpheus_ui::color::to_rgb888(s.fb[y * 128 + x]);
        let d =
            |x: usize, k: usize, at: u32| u32::from(c(x * (1 - k), x * k)[k].abs_diff((at / 16 * 8) as u8));
        let near = |k: usize, most: u32| {
            (0..=most).min_by_key(|&o| (0..128).map(|i| d(i, k, o + i as u32)).sum::<u32>()).unwrap()
        };
        (near(0, w - 128), near(1, h - 128))
    };
    // (Within a pixel: the frame is dithered.)
    let is = |s: &mut AppSim, want: (u32, u32)| {
        let v = at(s);
        assert!(v.0.abs_diff(want.0) <= 1 && v.1.abs_diff(want.1) <= 1, "{v:?}, not {want:?}");
    };
    is(&mut s, (136, 86));
    run(&mut s, "next wait:100");
    is(&mut s, (200, 86));
    run(&mut s, "down*2 wait:100");
    is(&mut s, (200, 172));
    run(&mut s, "prev*3 up*2 wait:100");
    is(&mut s, (8, 44));
    run(&mut s, "hold:up:2000 hold:prev:2000 wait:100");
    is(&mut s, (0, 0));
    run(&mut s, "ok wait:100");
    let v = at(&mut s);
    assert!(v.1 > 9, "whole again: {v:?}");
    run(&mut s, "ok*2 wait:100 hold:next:2500 wait:100");
    is(&mut s, (272, 86));
    run(&mut s, "next wait:100");
    assert_eq!(shown(&mut s), name(5), "a press there goes on");
}

/// The slideshow: shuffled, every picture once a round; without Repeat it
/// stops at the end.
#[test]
fn slideshow_shuffle_and_repeat() {
    let show = |keys: &str, n: usize| {
        let mut s = sim(8);
        run(&mut s, &format!("{GRID} ok wait:100 {keys} wait:50"));
        let mut v = vec![shown(&mut s)];
        for _ in 0..n * 10 {
            run(&mut s, "wait:500");
            let f = shown(&mut s);
            if v.last() != Some(&f) {
                v.push(f);
            }
        }
        v
    };
    let all: Vec<String> = (0..8).map(name).collect();
    // The menu: Slideshow, Slideshow interval, Shuffle, Repeat.
    let v = show("menu ok back", 20);
    assert!(v.len() > 10 && v[..8] == all[..] && v[8] == all[0], "{v:?}");
    let v = show("menu ok down*3 ok back", 30);
    assert_eq!(v, all, "stops at the end");
    let v = show("menu ok down*2 ok back", 40);
    // (The picture on the screen when it began is not of the first round.)
    let mut round = v[1..9].to_vec();
    assert_ne!(round, all);
    round.sort();
    assert!(round == all || v[1..8].iter().collect::<std::collections::BTreeSet<_>>().len() == 7, "{v:?}");
}

/// GAPS-1: with music, the pictures looked at before, as they were turned,
/// and the slideshow over them alone; the others say why not. Without any,
/// it stops asking until the music ends.
#[test]
fn slideshow_over_music() {
    for io in ["", "set:picio=on "] {
        let mut s = sim(8);
        // Three of them are looked at, the last one turned.
        run(&mut s, &format!("{io}{GRID} next*2 ok wait:100 next wait:100 next wait:100 up wait:200"));
        run(&mut s, "set:queue=podcast wait:100 back wait:100 back wait:100");
        run(&mut s, "ok wait:100 next*2 ok wait:100");
        let frame = |s: &mut AppSim| {
            s.draw();
            // (A text is of no picture's colour.)
            number(s.fb[64 * 128 + 64]).filter(|&n| n < 8)
        };
        assert_eq!(frame(&mut s), Some(2), "{io}");
        run(&mut s, "next wait:100");
        assert_eq!(frame(&mut s), Some(3));
        run(&mut s, "next wait:100 next wait:100");
        assert_eq!(frame(&mut s), None, "never looked at");
        run(&mut s, "menu ok back wait:200");
        let mut v = Vec::new();
        for _ in 0..60 {
            run(&mut s, "wait:500");
            let n = frame(&mut s);
            if n.is_some() && v.last() != Some(&n) {
                v.push(n);
            }
        }
        assert!(v.len() >= 5 && v.windows(4).all(|w| w[0] == w[3]), "{v:?}");
        let set: std::collections::BTreeSet<_> = v.into_iter().flatten().collect();
        assert_eq!(set.into_iter().collect::<Vec<_>>(), [2, 3, 4]);
        // Found again at the next start.
        let mut p = Photos::default();
        p.load(s.sys.media.volume());
        s.sys.media.photos.replace(p);
        run(&mut s, "wait:10000");
        assert!(frame(&mut s).is_some());
        // None left: the reason, and it stays.
        assert!(s.sys.media.clear_caches());
        run(&mut s, "wait:12000");
        assert_eq!(frame(&mut s), None);
        let still = s.panel();
        run(&mut s, "wait:12000");
        assert_eq!(frame(&mut s), None);
        assert!(s.panel() == still);
    }
}

/// Set as wallpaper: what is shown, also a part at full size; stored on the
/// card, found at the next start; not offered for what could not be shown.
#[test]
fn set_as_wallpaper() {
    let mut s = sim(6);
    run(&mut s, &format!("set:picio=on {GRID} next*4 ok wait:100 menu down*7 ok wait:3000"));
    assert_eq!(s.sys.media.photos.get_mut().wallpaper().map(|p| number(p[5000])), Some(Some(4)));
    let mut p = Photos::default();
    p.load(s.sys.media.volume());
    assert_eq!(p.wallpaper().map(|p| number(p[5000])), Some(Some(4)), "on the card");
    run(&mut s, "hold:back wait:200 expect-screen:Home");
    let mixed = |s: &AppSim| s.fb[14 * 128 + 33];
    let with = mixed(&s);
    run(&mut s, "set:0x0306=0 wait:100");
    assert_ne!(mixed(&s), with, "Home shows it");
    // The picture's file goes: the wallpaper stays.
    block_on(s.sys.media.volume().remove("/Pictures/p04.bmp")).unwrap();
    run(&mut s, "set:0x0306=1 wait:100");
    assert_eq!(mixed(&s), with);
}
