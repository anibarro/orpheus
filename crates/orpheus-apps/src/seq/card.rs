//! The Sequencer's files on the card (SEQ-FW, 05 §7.16): `SEQnn.OSQ`, and
//! the exports `SEQnn.WAV` and `SEQnn.MID`, in `/.orpheus/seq/`. For any
//! card (`orpheus-fs`): host-tested here, used by the firmware's card task
//! and the simulator.
//!
//! A file is written under another name (a project's is `SEQnn.NEW`, an
//! export's [`TMP`]) and takes its own when it is complete: a full card, an
//! export that is ended or a reset in the middle leaves the file of before.
//! A reset just between the two names leaves a complete `SEQnn.NEW` alone:
//! reading the list gives it its name ([`find`]). The open project is written in pieces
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

/// The name of project `no` while it is written.
fn new_name(no: u8) -> [u8; 9] {
    let mut n = file_name(no);
    n[6..].copy_from_slice(b"NEW");
    n
}

/// Every project file's number, in the folder's order; with `new`, of the
/// ones left half written.
async fn numbers<D: BlockDevice>(vol: &mut Volume<'_, D>, new: bool, mut f: impl FnMut(u8)) {
    let Ok(mut cur) = vol.open_dir(DIR).await else { return };
    let mut e = DirEntry::new();
    while let Ok(true) = vol.read_dir(&mut cur, &mut e).await {
        if e.is_dir() {
            continue;
        }
        let no = if new {
            (1..=MAX_FILE_NO).find(|&no| e.name().as_bytes().eq_ignore_ascii_case(&new_name(no)))
        } else {
            parse_file_name(e.name())
        };
        if let Some(no) = no {
            f(no);
        }
    }
}

/// A save that a reset cut off: complete and without its old file, it gets
/// its name; else it goes.
async fn rescue<D: BlockDevice>(vol: &mut Volume<'_, D>, buf: &mut [u8]) {
    let mut left = None;
    numbers(vol, true, |no| left = Some(no)).await;
    let Some(no) = left else { return };
    let (from, to) = (path(&new_name(no)), path(&file_name(no)));
    let keep = matches!(vol.exists(to.as_str()).await, Ok(false)) && complete(vol, from.as_str(), buf).await;
    let done = if keep {
        vol.rename(from.as_str(), to.as_str()).await.is_ok()
    } else {
        vol.remove(from.as_str()).await.is_ok()
    };
    if done {
        let _ = vol.flush().await;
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
/// one that is no project file is passed over. From 0, a save that a reset
/// cut off is put right first. `buf`: [`HEAD`] bytes or more.
pub async fn find<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    mut after: u8,
    buf: &mut [u8],
) -> Option<(u8, Name)> {
    if after == 0 {
        rescue(vol, buf).await;
    }
    loop {
        let mut next = None;
        numbers(vol, false, |no| {
            if no > after && next.is_none_or(|n| no < n) {
                next = Some(no);
            }
        })
        .await;
        let no = next?;
        let n = read(vol, no, buf.get_mut(..HEAD)?).await;
        if let Some(name) = head_name(buf.get(..n)?) {
            return Some((no, name));
        }
        after = no;
    }
}

/// Project file `no` into `buf`: its first bytes, as many as fit; 0: not
/// readable.
pub async fn read<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8, buf: &mut [u8]) -> usize {
    let Ok(mut f) = vol.open(path(&file_name(no)).as_str(), OpenMode::Read).await else { return 0 };
    let n = vol.read_exact_or_eof(&mut f, buf).await.unwrap_or(0);
    let _ = vol.close(f).await;
    n
}

/// Delete project file `no`.
pub async fn remove<D: BlockDevice>(vol: &mut Volume<'_, D>, no: u8) -> bool {
    vol.remove(path(&file_name(no)).as_str()).await.is_ok() && vol.flush().await.is_ok()
}

/// The lowest number no project file has; `None` when there are
/// [`MAX_PROJECTS`].
async fn free_no<D: BlockDevice>(vol: &mut Volume<'_, D>) -> Option<u8> {
    let (mut used, mut n) = (0u128, 0);
    numbers(vol, false, |no| {
        used |= 1 << no;
        n += 1;
    })
    .await;
    (n < MAX_PROJECTS).then(|| (1..=MAX_FILE_NO).find(|no| used & 1 << no == 0))?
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
/// `orpheus_seq::file::MAX_PIECE` bytes or more.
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
    let tmp = path(&new_name(no));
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
    if !end(vol, f, ok, tmp.as_str(), path(&file_name(no)).as_str()).await {
        return None;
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
    use orpheus_fs::host::{FaultyDisk, RamDisk, block_on};
    use orpheus_fs::{CacheSlot, FsKind, MountOptions, SECTOR_SIZE};
    use orpheus_seq::export::{MIDI_PIECE, MidiExport, MidiPiece, midi};
    use orpheus_seq::file::{MAX_FILE, MAX_PIECE, load_into};
    use orpheus_seq::{Project, StepLen, demo, midi_name};
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    type Vol<'c> = Volume<'c, FaultyDisk<RamDisk>>;

    const KINDS: [FsKind; 2] = [FsKind::Fat32, FsKind::ExFat];

    fn card(kind: FsKind) -> RamDisk {
        let mut d = RamDisk::new((300 << 20) / SECTOR_SIZE as u32);
        let mut buf = vec![[0u8; SECTOR_SIZE].into(); 64];
        block_on(orpheus_fs::format::format(&mut d, Some(kind), 7, &mut buf)).expect("format");
        d
    }

    fn mounted<R>(d: RamDisk, writes: Option<u64>, f: impl FnOnce(&mut Vol<'_>) -> R) -> (R, RamDisk) {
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
                assert!(!block_on(vol.exists("/.orpheus/seq/SEQ01.NEW")).unwrap());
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

    /// The card stops taking writes at any point of a save (a reset): it
    /// says so, the project stays edited, and afterwards the list has the
    /// project of before or the new one, whole. Only between the last two
    /// changes of the folder (the entry under one name gone, that under the
    /// other not written: a few sector writes) is there neither.
    #[test]
    fn a_save_cut_off_anywhere() {
        for kind in KINDS {
            let (_, base) = mounted(card(kind), None, |vol| save_it(vol, &mut studio("Old")).unwrap());
            for first in [false, true] {
                let base = if first { card(kind) } else { base.clone() };
                let (mut gone, mut cut) = (0, 0);
                loop {
                    let mut st = studio("New");
                    st.open = Some(1);
                    let (saved, disk) =
                        mounted(base.clone(), Some(cut), |vol| save_it(vol, &mut st).is_some());
                    assert_eq!(st.dirty(), !saved, "cut after {cut}");
                    mounted(disk, None, |vol| {
                        let l = list(vol);
                        assert_eq!(l.len(), usize::from(open(vol, 1).is_some()), "{kind:?} cut {cut}");
                        match l.first() {
                            Some((1, n)) => assert!(n == "New" || n == "Old" && !saved && !first),
                            _ => gone += u32::from(!first),
                        }
                        assert!(!block_on(vol.exists("/.orpheus/seq/SEQ01.NEW")).unwrap());
                    });
                    if saved {
                        break;
                    }
                    cut += 1;
                }
                std::println!("{kind:?}, first save {first}: {cut} writes, neither file after {gone}");
                // (The loop did cut a save at many places.)
                assert!(cut > 10, "{cut}");
                assert!(gone <= 3, "{kind:?}: {gone} of {cut}");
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
