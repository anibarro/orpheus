//! Playlists on real FAT and exFAT images: found, read, resolved, changed;
//! and every write cut at every sector (07 §3.6).

#[path = "../../orpheus-fs/tests/common/mod.rs"]
mod common;

use common::{Fmt, make_image, scratch};
use core::task::Waker;
use orpheus_fs::host::{FaultyDisk, RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, DirEntry, Error, File, MountOptions, OpenMode, Volume};
use orpheus_meta::text::CodePage;
use orpheus_playlist::card::Card;
use orpheus_playlist::edit::{self, Piece, Record};
use orpheus_playlist::scan::text;
use orpheus_playlist::{Entry, Format, Path, Scan, Tree, Visit, WINDOW, resolve, tree};

const FORMATS: [Fmt; 4] =
    [Fmt::Fat(16, 1, 16), Fmt::Fat(32, 1, 64), Fmt::ExFat(4096, 32), Fmt::ExFat(512, 8)];

fn image(test: &str, fmt: Fmt) -> RamDisk {
    let p = scratch(&format!("playlist-{test}-{}", fmt.label())).join("fs.img");
    make_image(&p, fmt);
    let d = RamDisk::load(&p).unwrap();
    std::fs::remove_file(&p).unwrap();
    d
}

fn mount<D: BlockDevice>(d: D, c: &mut [CacheSlot]) -> Volume<'_, D>
where
    D::Error: core::fmt::Debug,
{
    block_on(Volume::mount(d, c, MountOptions::default())).unwrap()
}

fn on<'a, 'c, D: BlockDevice>(vol: &'a mut Volume<'c, D>) -> Card<'a, 'c, 'static, D> {
    Card::new(vol, Waker::noop())
}

fn put<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str, data: &[u8])
where
    D::Error: core::fmt::Debug,
{
    block_on(async {
        let mut at = 0;
        while let Some(i) = path[at + 1..].find('/') {
            at += 1 + i;
            match vol.create_dir(&path[..at]).await {
                Ok(()) | Err(Error::AlreadyExists) => {}
                Err(e) => panic!("{path}: {e:?}"),
            }
        }
        let mut f = vol.open(path, OpenMode::Truncate).await.unwrap();
        vol.write(&mut f, data).await.unwrap();
        vol.close(f).await.unwrap();
    });
}

fn get<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str) -> Option<Vec<u8>>
where
    D::Error: core::fmt::Debug,
{
    block_on(async {
        let mut f = match vol.open(path, OpenMode::Read).await {
            Ok(f) => f,
            Err(Error::NotFound) => return None,
            Err(e) => panic!("{path}: {e:?}"),
        };
        let mut b = vec![0; f.size() as usize];
        assert_eq!(vol.read_exact_or_eof(&mut f, &mut b).await.unwrap(), b.len());
        Some(b)
    })
}

/// Entries with their titles and the paths they mean.
fn list<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str) -> Vec<(Entry, String, String)>
where
    D::Error: core::fmt::Debug,
{
    let folder = path.rsplit_once('/').unwrap().0;
    block_on(async {
        let mut f: File = vol.open(path, OpenMode::Read).await.unwrap();
        let mut s = Scan::new(Format::of(path).unwrap());
        let mut buf = [0; WINDOW];
        let mut out = Vec::new();
        loop {
            match edit::piece(&mut on(vol), &mut f, &mut s, &mut buf, |_| true).unwrap() {
                Piece::Entry(e) => {
                    let mut b = [0; WINDOW];
                    let t = edit::bytes(&mut on(vol), &mut f, e.title, &mut b).unwrap();
                    let t = text(t, CodePage::Windows1252).as_str().to_string();
                    let mut p = Path::new();
                    let raw = edit::bytes(&mut on(vol), &mut f, e.path, &mut b).unwrap();
                    resolve(folder, raw, CodePage::Windows1252, &mut p).unwrap();
                    out.push((e, t, p.as_str().to_string()));
                }
                Piece::More => {}
                Piece::End => return out,
            }
        }
    })
}

fn short(v: &[(Entry, String, String)]) -> Vec<(&str, &str)> {
    v.iter().map(|(_, t, p)| (t.as_str(), p.as_str())).collect()
}

#[test]
fn playlists_are_found_and_folders_spelled() {
    for fmt in FORMATS {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(image("tree", fmt), &mut c);
        let files = [
            "/top.m3u",
            "/Music/Ann/Älbum/one.mp3",
            "/Music/Ann/Älbum/list.M3U8",
            "/Music/Bob/two.mp3",
            "/Playlists/a.pls",
            "/a/b/c/d/e/f/g/h/i/deep.m3u",
            "/a/b/c/d/e/f/g/h/i/j/too deep.m3u",
        ];
        for f in files {
            put(&mut vol, f, b"x");
        }
        put(&mut vol, "/.orpheus/hidden.m3u", b"x");
        let mut e = DirEntry::new();
        let mut p = Path::new();
        let mut found = Vec::new();
        let mut t = Tree::files(&vol);
        block_on(async {
            loop {
                match t.step(&mut on(&mut vol), &mut e, 3).unwrap() {
                    Visit::More => {}
                    Visit::End => break,
                    Visit::Found => panic!("nothing was looked for"),
                    Visit::File => {
                        let l = e.locator();
                        let mut chain = t.chain().to_vec();
                        chain.push(l);
                        assert!(tree::spell(&mut on(&mut vol), &chain, &mut e, &mut p).unwrap());
                        found.push((l, p.as_str().to_string()));
                    }
                }
            }
        });
        let mut names: Vec<_> = found.iter().map(|x| x.1.as_str()).collect();
        names.sort_unstable();
        let mut want = files.to_vec();
        want.sort_unstable();
        assert_eq!(names, want[..].iter().copied().filter(|n| Path::len_ok(n)).collect::<Vec<_>>());
        // And back: the folder of each, by its cluster alone.
        for (l, path) in &found {
            let mut t = Tree::to(&vol, l.dir);
            block_on(async {
                loop {
                    match t.step(&mut on(&mut vol), &mut e, 5).unwrap() {
                        Visit::More => {}
                        Visit::Found => break,
                        x => panic!("{path}: {x:?}"),
                    }
                }
                assert!(tree::spell(&mut on(&mut vol), t.chain(), &mut e, &mut p).unwrap());
            });
            assert_eq!(p.as_str(), path.rsplit_once('/').unwrap().0);
        }
        // A folder that is not there.
        let mut t = Tree::to(&vol, 0x00FF_FFF0);
        let end = block_on(async {
            loop {
                match t.step(&mut on(&mut vol), &mut e, 64).unwrap() {
                    Visit::More => {}
                    x => break x,
                }
            }
        });
        assert_eq!(end, Visit::End);
    }
}

trait LenOk {
    fn len_ok(n: &str) -> bool;
}
impl LenOk for Path {
    /// Files at most [`tree::DEPTH`] folders down are found.
    fn len_ok(n: &str) -> bool {
        n.matches('/').count() <= tree::DEPTH
    }
}

fn record<'b>(b: &'b mut [u8], items: &[(&str, &str)], folder: &str) -> Record<'b> {
    let mut r = Record::new(b);
    for (t, target) in items {
        assert!(r.push_from(t, 61, folder, target));
    }
    r
}

const FAV: &str = "/Playlists/Favourites.m3u8";
const A: (&str, &str) = ("Ann – Öne", "/Music/Ann/one.mp3");
const B: (&str, &str) = ("Two", "/Music/two.mp3");
const C: (&str, &str) = ("", "/Playlists/#three.mp3");

async fn add<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    path: &str,
    items: &[(&str, &str)],
) -> Result<(), Error<D::Error>> {
    let mut f = edit::open_append(&mut on(vol), path)?;
    let mut b = [0; WINDOW];
    edit::append(&mut on(vol), &mut f, &record(&mut b, items, path.rsplit_once('/').unwrap().0))?;
    vol.flush_file(&mut f).await
}

async fn take<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str, e: &Entry) -> Result<(), Error<D::Error>> {
    let mut f = vol.open(path, OpenMode::ReadWrite).await?;
    edit::remove(&mut on(vol), &mut f, e)
}

#[test]
fn append_and_remove() {
    for fmt in FORMATS {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(image("edit", fmt), &mut c);
        block_on(add(&mut vol, FAV, &[A])).unwrap();
        assert!(get(&mut vol, FAV).unwrap().starts_with(b"#EXTM3U\n#EXTINF:61,Ann"));
        block_on(add(&mut vol, FAV, &[B, C])).unwrap();
        let l = list(&mut vol, FAV);
        assert_eq!(short(&l), [A, B, C]);
        let size = get(&mut vol, FAV).unwrap().len();
        block_on(take(&mut vol, FAV, &l[1].0)).unwrap();
        assert_eq!(short(&list(&mut vol, FAV)), [A, C]);
        block_on(take(&mut vol, FAV, &l[0].0)).unwrap();
        assert_eq!(short(&list(&mut vol, FAV)), [C]);
        assert_eq!(get(&mut vol, FAV).unwrap().len(), size, "nothing moves");
        block_on(add(&mut vol, FAV, &[A])).unwrap();
        assert_eq!(short(&list(&mut vol, FAV)), [C, A]);
        // Someone else's list, without an end to its last line, whose first
        // character is several bytes.
        put(&mut vol, "/x.m3u", "one.mp3\r\nÖ.mp3".as_bytes());
        block_on(add(&mut vol, "/x.m3u", &[B])).unwrap();
        let l = list(&mut vol, "/x.m3u");
        assert_eq!(short(&l), [("", "/one.mp3"), ("", "/Ö.mp3"), B]);
        block_on(take(&mut vol, "/x.m3u", &l[1].0)).unwrap();
        assert_eq!(short(&list(&mut vol, "/x.m3u")), [("", "/one.mp3"), B]);
        assert!(core::str::from_utf8(&get(&mut vol, "/x.m3u").unwrap()).is_ok());
    }
}

#[test]
fn new_lists_get_free_names() {
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(image("create", Fmt::Fat(32, 1, 64)), &mut c);
    put(&mut vol, "/Playlists/playlist 2.M3U8", b"mine");
    let (mut e, mut p) = (DirEntry::new(), Path::new());
    for want in ["/Playlists/Playlist 1.m3u8", "/Playlists/Playlist 3.m3u8"] {
        edit::create(&mut on(&mut vol), "/Playlists", "Playlist", &mut e, &mut p).unwrap();
        assert_eq!(p.as_str(), want);
    }
    assert_eq!(get(&mut vol, "/Playlists/playlist 2.M3U8").unwrap(), b"mine");
}

#[test]
fn a_record_takes_whole_entries_only() {
    let mut b = [0; WINDOW];
    let mut r = Record::new(&mut b);
    let long = "x".repeat(300);
    assert!(
        r.push_from("t", 0, "", &long) && r.push_from("t", 0, "", &long) && r.push_from("t", 0, "", &long)
    );
    let full = r.as_bytes().to_vec();
    assert!(!r.push_from("t", 0, "", &long));
    assert_eq!(r.as_bytes(), full);
    assert!(!r.push_from("t", 0, "", "a\nb"));
    assert!(r.push_from("a\nb", 7, "", "c"), "a title that breaks the line is left out");
    assert!(r.as_bytes().ends_with(b"\nc\n"));
}

/// Run `op` with the power cut after every number of sector writes: the
/// card mounts, and the list is one of `states`.
fn cut_everywhere(
    name: &str,
    prepare: impl Fn(&mut Volume<'_, RamDisk>),
    op: impl AsyncFn(&mut Volume<'_, FaultyDisk<RamDisk>>) -> Result<(), Error<orpheus_fs::host::HostError>>,
    path: &str,
    states: &[&[(&str, &str)]],
) {
    for fmt in FORMATS {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(image(name, fmt), &mut c);
        prepare(&mut vol);
        block_on(vol.flush()).unwrap();
        let base = vol.into_device();
        let mut seen = vec![false; states.len()];
        let mut cuts = 0;
        loop {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(FaultyDisk::new(base.clone(), Some(cuts)), &mut c);
            let done = block_on(op(&mut vol)).is_ok();
            let disk = vol.into_device().inner;
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(disk, &mut c);
            // No list yet, or an empty one, reads as no entries.
            let l = if get(&mut vol, path).is_some() { list(&mut vol, path) } else { Vec::new() };
            let l = short(&l);
            let i = states.iter().position(|s| *s == l.as_slice());
            let i = i.unwrap_or_else(|| panic!("{name} {}: cut after {cuts} writes: {l:?}", fmt.label()));
            seen[i] = true;
            if done {
                assert_eq!(i, states.len() - 1, "{name}: finished, but not changed");
                break;
            }
            cuts += 1;
            assert!(cuts < 500);
        }
        assert!(cuts > 0 && seen[0], "{name}: the cuts reached the write");
    }
}

#[test]
fn power_cut_while_appending() {
    cut_everywhere(
        "cut-append",
        |v| block_on(add(v, FAV, &[A])).unwrap(),
        async |v| add(v, FAV, &[B, C]).await,
        FAV,
        &[&[A], &[A, B, C]],
    );
}

#[test]
fn power_cut_while_appending_across_sectors() {
    // Twelve entries first, so that the record crosses a sector.
    let many = [B; 12];
    let after: Vec<_> = many.iter().copied().chain([A; 8]).collect();
    cut_everywhere(
        "cut-append-long",
        |v| block_on(add(v, FAV, &many)).unwrap(),
        async |v| add(v, FAV, &[A; 8]).await,
        FAV,
        &[&many, &after],
    );
}

#[test]
fn power_cut_while_making_favourites() {
    cut_everywhere("cut-first", |_| {}, async |v| add(v, FAV, &[A]).await, FAV, &[&[], &[A]]);
}

#[test]
fn power_cut_while_removing() {
    // Between the two marks an entry may stand without its title.
    let prepare = |v: &mut Volume<'_, RamDisk>| block_on(add(v, FAV, &[B, A, B])).unwrap();
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(image("cut-remove-spans", FORMATS[0]), &mut c);
    prepare(&mut vol);
    let e = list(&mut vol, FAV)[1].0;
    cut_everywhere(
        "cut-remove",
        prepare,
        async |v| take(v, FAV, &e).await,
        FAV,
        &[&[B, A, B], &[B, ("", A.1), B], &[B, B]],
    );
}
