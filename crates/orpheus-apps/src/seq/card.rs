//! The Sequencer's files on the card (SEQ-FW, 05 §7.16): `SEQnn.OSQ`, and
//! the exports `SEQnn.WAV` and `SEQnn.MID`, in `/.orpheus/seq/`. For any
//! card (`orpheus-fs`): host-tested here, used by the firmware's card task
//! and the simulator.
//!
//! **A save never loses the project.** It is written as `SEQnn.NEW` and
//! synced; the file of before becomes `SEQnn.OLD`, the new one `SEQnn.OSQ`,
//! and when that is synced the old one goes. Wherever a reset cuts this off,
//! one of the three is a whole project (its CRC says so): reading the list
//! or opening it takes the newest whole one and puts the names right
//! ([`mend`]), which may be cut off anywhere too. An export is written as
//! [`TMP`] and takes its name when it is complete.
//!
//! The open project is written in pieces
//! ([`orpheus_seq::file::Saver`]) while the screens may edit it and it may
//! play; between two pieces nothing is borrowed ([`OpenProject`]).

use orpheus_fs::{BlockDevice, DirEntry, File, OpenMode, Volume};
use orpheus_seq::file::{HEAD, Saver, clean, crc32, head_name};
use orpheus_seq::orpheus_synth::bank::Name;
use orpheus_seq::{DIR, MAX_FILE_NO, MAX_PROJECTS, Studio, file_name, parse_file_name};
use orpheus_ui::text::StrBuf;

/// An export being written.
pub const TMP: &str = "/.orpheus/seq/NEW.TMP";

/// The open project, shared with the screens: looked at between two waits
/// for the card, never over one.
#[allow(async_fn_in_trait)]
pub trait OpenProject {
    async fn with<R>(&mut self, f: impl FnOnce(&mut Studio) -> R) -> R;
}

/// Nobody else has it (tests, the simulator).
impl OpenProject for &mut Studio {
    async fn with<R>(&mut self, f: impl FnOnce(&mut Studio) -> R) -> R {
        f(self)
    }
}

/// The path of a file named by `file_name`, `wav_name` or `midi_name`.
#[must_use]
pub fn path(name: &[u8; 9]) -> StrBuf<24> {
    let mut p = StrBuf::new();
    p.push_str(DIR);
    p.push('/');
    p.push_str(core::str::from_utf8(name).unwrap_or(""));
    p
}

/// Project `no` while it is written, and the one of before until the new
/// one has its name.
const NEW: &[u8; 3] = b"NEW";
const OLD: &[u8; 3] = b"OLD";

fn other_name(no: u8, ext: &[u8; 3]) -> [u8; 9] {
    let mut n = file_name(no);
    n[6..].copy_from_slice(ext);
    n
}

/// The number of every project file, in the folder's order, and of every
/// one under one of its other names (`true`): a number may come twice.
async fn numbers<D: BlockDevice>(vol: &mut Volume<'_, D>, mut f: impl FnMut(u8, bool)) {
    let Ok(mut cur) = vol.open_dir(DIR).await else { return };
    let mut e = DirEntry::new();
    while let Ok(true) = vol.read_dir(&mut cur, &mut e).await {
        if e.is_dir() {
            continue;
        }
        if let Some(no) = parse_file_name(e.name()) {
            f(no, false);
        } else if let Some((stem, ext)) = e.name().split_at_checked(6)
            && (ext.as_bytes().eq_ignore_ascii_case(NEW) || ext.as_bytes().eq_ignore_ascii_case(OLD))
        {
            let mut n = StrBuf::<9>::new();
            n.push_str(stem);
            n.push_str("OSQ");
            if let Some(no) = parse_file_name(n.as_str()) {
                f(no, true);
            }
        }
    }
}

/// Project `no` under its own name again, after a save that was cut off:
/// the newest of its files that is whole; the others go. True: no file has
/// another name of it any more. Nothing is removed before a whole one has
/// been read, and a cut leaves that one.
pub async fn mend<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8, buf: &mut [u8]) -> bool {
    let (new, own, old) = (path(&other_name(no, NEW)), path(&file_name(no)), path(&other_name(no, OLD)));
    let mut there = [false; 2];
    for (is, p) in there.iter_mut().zip([&new, &old]) {
        match vol.exists(p.as_str()).await {
            Ok(x) => *is = x,
            Err(_) => return false,
        }
    }
    if there == [false; 2] {
        return true;
    }
    let mut left = [there[0].then_some(&new), there[1].then_some(&old)];
    let from = if there[0] && complete(vol, new.as_str(), buf).await {
        left[0].take()
    } else if there[1] && !complete(vol, own.as_str(), buf).await && complete(vol, old.as_str(), buf).await {
        left[1].take()
    } else {
        None
    };
    let mut ok = match from {
        Some(p) => vol.rename(p.as_str(), own.as_str()).await.is_ok() && vol.flush().await.is_ok(),
        None => true,
    };
    for p in left.into_iter().flatten() {
        ok = ok && vol.remove(p.as_str()).await.is_ok();
    }
    vol.flush().await.is_ok() && ok
}

/// [`mend`] for every project that has a file under another name.
async fn mend_all<D: BlockDevice>(vol: &mut Volume<'_, D>, buf: &mut [u8]) {
    let mut after = 0;
    loop {
        let mut next = None;
        numbers(vol, |no, other| {
            if other && no > after && next.is_none_or(|n| no < n) {
                next = Some(no);
            }
        })
        .await;
        let Some(no) = next else { return };
        mend(vol, no, buf).await;
        after = no;
    }
}

/// The project file at `path` is whole: its last four bytes are the others'
/// CRC.
async fn complete<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str, buf: &mut [u8]) -> bool {
    let Ok(mut f) = vol.open(path, OpenMode::Read).await else { return false };
    let mut left = usize::try_from(f.size()).unwrap_or(0).saturating_sub(4);
    let mut crc = 0;
    while left > 0 {
        let n = left.min(buf.len());
        let Some(b) = buf.get_mut(..n) else { return false };
        if !vol.read_exact_or_eof(&mut f, b).await.is_ok_and(|k| k == n && k > 0) {
            return false;
        }
        crc = crc32(crc, b);
        left -= n;
    }
    let mut want = [0; 4];
    vol.read_exact_or_eof(&mut f, &mut want).await.is_ok_and(|n| n == 4) && u32::from_le_bytes(want) == crc
}

/// The project file with the lowest number above `after`, and its name;
/// one that is no project file is passed over. From 0, saves that were cut
/// off are put right first ([`mend`]). `buf`: [`HEAD`] bytes or more.
pub async fn find<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    mut after: u8,
    buf: &mut [u8],
) -> Option<(u8, Name)> {
    if after == 0 {
        mend_all(vol, buf).await;
    }
    loop {
        let mut next = None;
        numbers(vol, |no, other| {
            if !other && no > after && next.is_none_or(|n| no < n) {
                next = Some(no);
            }
        })
        .await;
        let no = next?;
        let n = start_of(vol, no, buf.get_mut(..HEAD)?).await;
        if let Some(name) = head_name(buf.get(..n)?) {
            return Some((no, name));
        }
        after = no;
    }
}

/// Project `no` into `buf`, after a save that was cut off too ([`mend`]):
/// the file's first bytes, as many as fit; 0: not readable.
pub async fn read<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8, buf: &mut [u8]) -> usize {
    mend(vol, no, buf).await;
    start_of(vol, no, buf).await
}

async fn start_of<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8, buf: &mut [u8]) -> usize {
    let Ok(mut f) = vol.open(path(&file_name(no)).as_str(), OpenMode::Read).await else { return 0 };
    let n = vol.read_exact_or_eof(&mut f, buf).await.unwrap_or(0);
    let _ = vol.close(f).await;
    n
}

/// Delete project `no`: what a save left under another name first, or the
/// next list would bring it back.
pub async fn remove<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8) -> bool {
    for ext in [NEW, OLD] {
        let p = path(&other_name(no, ext));
        if !matches!(vol.exists(p.as_str()).await, Ok(false)) && vol.remove(p.as_str()).await.is_err() {
            return false;
        }
    }
    vol.remove(path(&file_name(no)).as_str()).await.is_ok() && vol.flush().await.is_ok()
}

/// The lowest number no project file has; `None` when there are
/// [`MAX_PROJECTS`].
async fn free_no<D: BlockDevice>(vol: &mut Volume<'_, D>) -> Option<u8> {
    let mut used = 0u128;
    numbers(vol, |no, _| used |= 1 << no).await;
    ((used.count_ones() as usize) < MAX_PROJECTS).then(|| (1..=MAX_FILE_NO).find(|no| used & 1 << no == 0))?
}

/// The file `tmp`, empty (and the folders).
async fn begin<D: BlockDevice>(vol: &mut Volume<'_, D>, tmp: &str) -> Option<File> {
    let _ = vol.create_dir("/.orpheus").await;
    let _ = vol.create_dir(DIR).await;
    vol.open(tmp, OpenMode::Truncate).await.ok()
}

/// The file `tmp` is complete (`ok`) and takes its name `to`, or goes.
async fn end<D: BlockDevice>(vol: &mut Volume<'_, D>, f: File, ok: bool, tmp: &str, to: &str) -> bool {
    let ok = vol.close(f).await.is_ok() && ok && vol.flush().await.is_ok();
    if ok && vol.rename(tmp, to).await.is_ok() && vol.flush().await.is_ok() {
        return true;
    }
    let _ = vol.remove(tmp).await;
    let _ = vol.flush().await;
    false
}

async fn put<D: BlockDevice>(vol: &mut Volume<'_, D>, f: &mut File, d: &[u8]) -> bool {
    vol.write(f, d).await.is_ok_and(|n| n == d.len())
}

/// Save the open project: under its number, or the lowest free one if it
/// is new. The number and the name it has now; `None`: it is not saved (and
/// stays edited). An edit made meanwhile leaves it edited. `buf`:
/// `orpheus_seq::file::MAX_PIECE` bytes or more. What is on the card at
/// every step: the module documentation.
pub async fn save<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    s: &mut impl OpenProject,
    buf: &mut [u8],
) -> Option<(u8, Name)> {
    let (open, rev) = s.with(|st| (st.open, st.project.rev())).await;
    let no = match open {
        Some(no) => no,
        None => free_no(vol).await?,
    };
    let (own, tmp, old) = (path(&file_name(no)), path(&other_name(no, NEW)), path(&other_name(no, OLD)));
    // A `NEW` from before may be the only whole one: not written over.
    if !mend(vol, no, buf).await {
        return None;
    }
    let mut f = begin(vol, tmp.as_str()).await?;
    let mut saver = Saver::new();
    let ok = loop {
        match s.with(|st| saver.next(&st.project, buf)).await {
            Ok(Some(n)) => {
                if !put(vol, &mut f, buf.get(..n).unwrap_or(&[])).await {
                    break false;
                }
            }
            Ok(None) => break true,
            Err(_) => break false,
        }
    };
    // Whole on the card under its first name, or the one of before stays.
    if !(vol.close(f).await.is_ok() && ok && vol.flush().await.is_ok()) {
        let _ = vol.remove(tmp.as_str()).await;
        let _ = vol.flush().await;
        return None;
    }
    let kept = match vol.exists(own.as_str()).await {
        Ok(false) => false,
        Ok(true) if vol.rename(own.as_str(), old.as_str()).await.is_ok() => true,
        _ => return None,
    };
    if vol.rename(tmp.as_str(), own.as_str()).await.is_err() || vol.flush().await.is_err() {
        return None;
    }
    // It is saved, whether or not the old one goes now.
    if kept {
        let _ = vol.remove(old.as_str()).await;
        let _ = vol.flush().await;
    }
    let name = s
        .with(|st| {
            st.open = Some(no);
            st.saved_rev = rev;
            clean(st.project.name().as_bytes())
        })
        .await;
    Some((no, name))
}

/// A piece of an export.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Piece<'a> {
    /// The next bytes of the file.
    Bytes(&'a [u8]),
    /// These four bytes, written already, are others now.
    Patch(u32, [u8; 4]),
    /// The file is complete.
    End,
    /// The export is ended without a file.
    Stop,
}

/// The file of an export being written, piece by piece: the card is free
/// for something else between two of them.
pub struct Export {
    f: File,
    name: [u8; 9],
}

impl Export {
    /// Begin the file `name` (`wav_name`, `midi_name`).
    pub async fn begin<D: BlockDevice>(vol: &mut Volume<'_, D>, name: [u8; 9]) -> Option<Export> {
        Some(Export { f: begin(vol, TMP).await?, name })
    }

    /// Write `p`. `Err`: the export is over; true: the file is there, false:
    /// there is no new one (one of before stays).
    ///
    /// # Errors
    ///
    /// As above: the end.
    pub async fn put<D: BlockDevice>(
        mut self,
        vol: &mut Volume<'_, D>,
        p: Piece<'_>,
    ) -> Result<Export, bool> {
        let went = match p {
            Piece::Bytes(d) => put(vol, &mut self.f, d).await,
            Piece::Patch(at, d) => {
                let end = self.f.position();
                self.f.set_position(u64::from(at));
                let ok = put(vol, &mut self.f, &d).await;
                self.f.set_position(end);
                ok
            }
            Piece::End | Piece::Stop => false,
        };
        if went {
            return Ok(self);
        }
        Err(end(vol, self.f, p == Piece::End, TMP, path(&self.name).as_str()).await)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use orpheus_fs::host::{CowDisk, FaultyDisk, RamDisk, block_on};
    use orpheus_fs::{CacheSlot, FsKind, MountOptions, SECTOR_SIZE};
    use orpheus_seq::export::{MIDI_PIECE, MidiExport, MidiPiece, midi};
    use orpheus_seq::file::{MAX_FILE, MAX_PIECE, load_into};
    use orpheus_seq::{Project, StepLen, demo, midi_name};
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    type Vol<'c> = Volume<'c, FaultyDisk<CowDisk>>;

    const KINDS: [FsKind; 2] = [FsKind::Fat32, FsKind::ExFat];

    fn card(kind: FsKind) -> CowDisk {
        let mut d = RamDisk::new((300 << 20) / SECTOR_SIZE as u32);
        let mut buf = vec![[0u8; SECTOR_SIZE]; 64];
        block_on(orpheus_fs::format::format(&mut d, Some(kind), 7, &mut buf)).expect("format");
        CowDisk::new(d)
    }

    fn mounted<R>(d: CowDisk, writes: Option<u64>, f: impl FnOnce(&mut Vol<'_>) -> R) -> (R, CowDisk) {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
        let mut vol = block_on(Volume::mount(FaultyDisk::new(d, writes), &mut cache, opts)).expect("mount");
        let r = f(&mut vol);
        (r, block_on(vol.unmount()).0.inner)
    }

    fn studio(name: &str) -> Box<Studio> {
        let mut st = Box::new(Studio::new(44_100));
        st.new_project(name);
        demo::song(&mut st.project);
        st.project.set_name(name);
        st
    }

    fn save_it(vol: &mut Vol<'_>, st: &mut Studio) -> Option<(u8, Name)> {
        let mut buf = [0u8; MAX_PIECE];
        let mut s = st;
        block_on(save(vol, &mut s, &mut buf))
    }

    fn open(vol: &mut Vol<'_>, no: u8) -> Option<Box<Project>> {
        let mut buf = vec![0u8; MAX_FILE + 1];
        let n = block_on(read(vol, no, &mut buf));
        let mut p = Box::new(Project::NEW);
        load_into(&mut p, &buf[..n]).ok().map(|()| p)
    }

    fn list(vol: &mut Vol<'_>) -> Vec<(u8, std::string::String)> {
        let (mut v, mut after) = (Vec::new(), 0);
        while let Some((no, name)) = block_on(find(vol, after, &mut [0u8; 64])) {
            v.push((no, name.as_str().into()));
            after = no;
        }
        v
    }

    fn whole(vol: &mut Vol<'_>, p: &str) -> Option<Vec<u8>> {
        let mut f = block_on(vol.open(p, OpenMode::Read)).ok()?;
        let mut v = vec![0; f.size() as usize];
        assert_eq!(block_on(vol.read_exact_or_eof(&mut f, &mut v)).unwrap(), v.len());
        Some(v)
    }

    /// Saved, listed with their names in order, opened, deleted; new ones
    /// fill the gap.
    #[test]
    fn projects_on_the_card() {
        for kind in KINDS {
            mounted(card(kind), None, |vol| {
                assert_eq!(list(vol), []);
                let mut a = studio("Alpha");
                assert!(a.dirty());
                assert_eq!(save_it(vol, &mut a).unwrap().0, 1);
                assert!(!a.dirty());
                assert_eq!(a.open, Some(1));
                for (k, n) in ["Beta", "Gamma"].iter().enumerate() {
                    assert_eq!(save_it(vol, &mut studio(n)).unwrap().0, k as u8 + 2);
                }
                // Not a project, whatever its name says.
                let mut f = block_on(vol.open("/.orpheus/seq/SEQ04.OSQ", OpenMode::Truncate)).unwrap();
                block_on(vol.write(&mut f, b"hello")).unwrap();
                block_on(vol.close(f)).unwrap();
                let names = |v: &[(u8, &str)]| v.iter().map(|&(n, s)| (n, s.into())).collect::<Vec<_>>();
                assert_eq!(list(vol), names(&[(1, "Alpha"), (2, "Beta"), (3, "Gamma")]));
                let p = open(vol, 1).unwrap();
                assert!(p.name() == "Alpha" && p.song == a.project.song);
                assert!(block_on(remove(vol, 2)));
                assert!(!block_on(remove(vol, 2)));
                assert_eq!(save_it(vol, &mut studio("Delta")).unwrap().0, 2);
                a.project.set_tempo(9_000);
                assert_eq!(save_it(vol, &mut a).unwrap().0, 1, "its own file again");
                assert_eq!(open(vol, 1).unwrap().tempo(), 9_000);
                assert_eq!(list(vol), names(&[(1, "Alpha"), (2, "Delta"), (3, "Gamma")]));
                for ext in [NEW, OLD] {
                    assert!(!block_on(vol.exists(path(&other_name(1, ext)).as_str())).unwrap());
                }
            });
        }
    }

    /// The screens edit it between two pieces: the file is a valid project,
    /// and the project still counts as edited.
    #[test]
    fn edited_while_it_is_saved() {
        struct Editing<'a>(&'a mut Studio, u16);
        impl OpenProject for Editing<'_> {
            async fn with<R>(&mut self, f: impl FnOnce(&mut Studio) -> R) -> R {
                self.1 += 1;
                self.0.project.set_tempo(8_000 + self.1 * 10);
                f(self.0)
            }
        }
        mounted(card(FsKind::Fat32), None, |vol| {
            let mut st = studio("Busy");
            let r = block_on(save(vol, &mut Editing(&mut st, 0), &mut [0u8; MAX_PIECE]));
            assert_eq!(r.unwrap().0, 1);
            assert!(st.dirty());
            assert!(open(vol, 1).is_some());
        });
    }

    /// The one project of the list, opened: whole, and as the list says.
    fn the_one(vol: &mut Vol<'_>, what: &str) -> Option<std::string::String> {
        // Opened without the list first, as after a restart in the project.
        let direct = open(vol, 1).map(|p| std::string::String::from(p.name()));
        let l = list(vol);
        assert_eq!(l.first().map(|x| &x.1), direct.as_ref(), "{what}");
        assert!(l.len() < 2 && l.first().is_none_or(|x| x.0 == 1), "{what}");
        for ext in [NEW, OLD] {
            assert!(!block_on(vol.exists(path(&other_name(1, ext)).as_str())).unwrap(), "{what}: left over");
        }
        direct
    }

    /// Bug (2026-12-26, before the Sequencer was on a player): a save cut
    /// off between two writes of the folder (2 of 27 places on FAT32, 1 of
    /// 19 on exFAT) left the project under no name. The card stops taking
    /// writes at every point of a save (a reset), and at every point of the
    /// recovery after it, through the list and through opening: a whole
    /// project is there each time, the old or the new one; new for certain
    /// once the save has said so.
    #[test]
    fn regress_a_save_cut_off_loses_the_project() {
        for kind in KINDS {
            let (_, base) = mounted(card(kind), None, |vol| save_it(vol, &mut studio("Old")).unwrap());
            for first in [false, true] {
                let base = if first { card(kind) } else { base.clone() };
                let (mut olds, mut news, mut again) = (0, 0, 0);
                for cut in 0.. {
                    let mut st = studio("New");
                    st.open = Some(1);
                    let ((saved, whole_cut), disk) = mounted(base.clone(), Some(cut), |vol| {
                        let saved = save_it(vol, &mut st).is_some();
                        (saved, block_on(vol.flush()).is_ok())
                    });
                    assert_eq!(st.dirty(), !saved, "cut after {cut}");
                    let check = |what: &str, got: Option<std::string::String>| {
                        match got.as_deref() {
                            Some("New") => {}
                            Some("Old") => assert!(!saved && !first, "{what}"),
                            None => assert!(first && !saved, "{what}: the project is lost"),
                            Some(n) => panic!("{what}: {n}"),
                        }
                        got
                    };
                    let what = std::format!("{kind:?}, first save {first}, cut at {cut}");
                    let want = mounted(disk.clone(), None, |vol| check(&what, the_one(vol, &what))).0;
                    news += u32::from(want.as_deref() == Some("New"));
                    olds += u32::from(want.as_deref() == Some("Old"));
                    // The recovery cut off, by the list and by opening it.
                    for by_list in [false, true] {
                        for cut2 in 0.. {
                            let (done, disk2) = mounted(disk.clone(), Some(cut2), |vol| {
                                if by_list {
                                    let _ = list(vol);
                                } else {
                                    let _ = open(vol, 1);
                                }
                                block_on(vol.flush()).is_ok() && block_on(mend(vol, 1, &mut [0; 64]))
                            });
                            let what = std::format!("{what}, recovery (list {by_list}) at {cut2}");
                            let got = mounted(disk2, None, |vol| check(&what, the_one(vol, &what))).0;
                            assert_eq!(got, want, "{what}: another one");
                            again += 1;
                            if done {
                                break;
                            }
                        }
                    }
                    if saved && whole_cut {
                        assert!(cut > 10, "{cut}");
                        break;
                    }
                }
                std::println!("{kind:?}, first save {first}: old {olds}, new {news}, recoveries {again}");
                assert!(news > 0 && (first || olds > 0));
            }
        }
    }

    /// The newest whole file counts, whatever the others are: a project
    /// whose own file is damaged comes back from the one of before.
    #[test]
    fn the_newest_whole_file_counts() {
        // Per name (NEW, own, OLD): not there, whole (its name), damaged.
        let files = [None, Some(true), Some(false)];
        let (_, base) = mounted(card(FsKind::Fat32), None, |vol| {
            for (no, n) in ["N", "P", "O"].iter().enumerate() {
                assert_eq!(save_it(vol, &mut studio(n)).unwrap().0, no as u8 + 1);
            }
        });
        for new in files {
            for own in files {
                for old in files {
                    mounted(base.clone(), None, |vol| {
                        let data: Vec<_> =
                            (1..4).map(|no| whole(vol, path(&file_name(no)).as_str()).unwrap()).collect();
                        for no in 1..4 {
                            assert!(block_on(remove(vol, no)));
                        }
                        let names = [other_name(1, NEW), file_name(1), other_name(1, OLD)];
                        for ((is, d), n) in [new, own, old].iter().zip(&data).zip(names) {
                            let Some(good) = is else { continue };
                            let mut d = d.clone();
                            if !good {
                                d[100] ^= 1;
                            }
                            let mut f = block_on(vol.open(path(&n).as_str(), OpenMode::CreateNew)).unwrap();
                            block_on(vol.write(&mut f, &d)).unwrap();
                            block_on(vol.close(f)).unwrap();
                        }
                        let want = [(new, "N"), (own, "P"), (old, "O")];
                        let want = want.iter().find(|x| x.0 == Some(true)).map(|x| x.1);
                        let got = open(vol, 1).map(|p| std::string::String::from(p.name()));
                        assert_eq!(got.as_deref(), want, "{new:?} {own:?} {old:?}");
                        // Deleted, nothing comes back.
                        assert_eq!(block_on(remove(vol, 1)), want.is_some() || own.is_some());
                        assert_eq!(list(vol), []);
                    });
                }
            }
        }
    }

    /// The MIDI export of `p` as file 1, stopped at piece `stop`.
    fn export_midi(vol: &mut Vol<'_>, p: &Project, stop: usize) -> bool {
        let mut seq = orpheus_seq::Sequencer::new(44_100);
        let mut x = MidiExport::new(p, StepLen::Sixteenth);
        let mut f = block_on(Export::begin(vol, midi_name(1))).unwrap();
        let mut buf = [0; MIDI_PIECE];
        for k in 0.. {
            let piece = match x.next(p, &mut seq, &mut buf).unwrap() {
                _ if k == stop => Piece::Stop,
                MidiPiece::Append(n) => Piece::Bytes(&buf[..n]),
                MidiPiece::Patch(at, d) => Piece::Patch(at, d),
                MidiPiece::Done => Piece::End,
            };
            f = match block_on(f.put(vol, piece)) {
                Ok(f) => f,
                Err(done) => return done,
            };
        }
        false
    }

    /// An export is the file it is in one piece; one that is stopped leaves
    /// the file of before.
    #[test]
    fn exports() {
        let st = studio("Song");
        let p = &st.project;
        let mut want = vec![0; 1 << 20];
        let n = midi(p, StepLen::Sixteenth, &mut want).unwrap();
        for kind in KINDS {
            mounted(card(kind), None, |vol| {
                assert!(!export_midi(vol, p, 4));
                assert!(whole(vol, "/.orpheus/seq/SEQ01.MID").is_none());
                assert!(export_midi(vol, p, usize::MAX));
                assert!(whole(vol, "/.orpheus/seq/SEQ01.MID").unwrap() == want[..n]);
                assert!(!export_midi(vol, p, 4));
                assert!(whole(vol, "/.orpheus/seq/SEQ01.MID").unwrap() == want[..n]);
                assert!(whole(vol, TMP).is_none());
                assert_eq!(list(vol), []);
            });
        }
    }

    /// No number is left after [`MAX_PROJECTS`] files.
    #[test]
    fn as_many_as_the_list_holds() {
        mounted(card(FsKind::Fat32), None, |vol| {
            for k in 1..=MAX_PROJECTS as u8 {
                assert_eq!(save_it(vol, &mut studio("P")).unwrap().0, k);
            }
            let mut one_more = studio("Q");
            assert!(save_it(vol, &mut one_more).is_none() && one_more.dirty());
            assert_eq!(list(vol).len(), MAX_PROJECTS);
        });
    }
}
