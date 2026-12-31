//! The card side of the tape (05 §7.3.1): the ring file, extracting and
//! encoding finished songs, their tags, the tape's playlist, the library's
//! journal — async over `orpheus-fs`, shared by the firmware's card task
//! and the simulator.
//!
//! [`Card::step`] does one bounded piece of card work, in this order:
//!
//! 1. the stage's next chunk to the ring file (the live capture first,
//!    always);
//! 2. a step of the song being extracted (one read of the ring, its
//!    encoding, the encoded bytes written);
//! 3. the next finished piece: the deck's rules, the library's answer
//!    ([`Catalog`]), the file begun.
//!
//! The card is one sequential stream for the ring (whole chunks at
//! increasing offsets, wrapping) and one for the song being written; the
//! reads of the ring are 8 KiB pieces behind the writes.

use core::borrow::{Borrow, BorrowMut};
use core::cell::{Ref, RefCell, RefMut};

use orpheus_fs::{BlockDevice, DirEntry, File, Locator, OpenMode, Removal, Volume};
use orpheus_library::journal;
use orpheus_library::{Song, flags};
use orpheus_rec::encoder::{Encoder, MAX_BLOCK_BYTES, MAX_HEADER};
use orpheus_rec::{Format, flac};

use crate::deck::{CHANNELS, Config, Deck, Note, Plan, Save};
use crate::gate::{Doing, Gate};
use crate::live::{Live, RingView};
use crate::name::{self, FileName, Path, RADIO_DIR, RING_DIR, RING_PATH, SPARE_DIR};
use crate::split::{Kind, Piece};
use crate::tags::{self, Tags};

/// A future polled in a function of its own: its state machine's locals
/// do not join the caller's poll frame (the player's stack is small; the
/// firmware's card task polls the whole card side). The future is pinned
/// in the caller's state (`pin!`), so no `unsafe` is needed.
struct Own<'a, F>(core::pin::Pin<&'a mut F>);

impl<F: core::future::Future> core::future::Future for Own<'_, F> {
    type Output = F::Output;

    #[inline(never)]
    fn poll(
        mut self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<F::Output> {
        self.0.as_mut().poll(cx)
    }
}

/// `own!(fut)`: await `fut` through [`Own`].
macro_rules! own {
    ($e:expr) => {
        Own(core::pin::pin!($e)).await
    };
}

/// The live side, owned (`RefCell<Live>`) or borrowed from where the
/// caller keeps it (`RefCell<&mut Live>`: the firmware's arena).
fn lv<L: BorrowMut<Live>>(c: &RefCell<L>) -> RefMut<'_, Live> {
    RefMut::map(c.borrow_mut(), |l| l.borrow_mut())
}

fn lr<L: Borrow<Live>>(c: &RefCell<L>) -> Ref<'_, Live> {
    Ref::map(c.borrow(), |l| l.borrow())
}

/// The file-system result on `D`.
pub type FsResult<T, D> = orpheus_fs::Result<T, <D as BlockDevice>::Error>;

/// The tape stops with this much card left (05 §7.5's rule, with the
/// recorder's allowance).
pub const LOW_SPACE: u64 = (1 << 20) + (64 << 10);
/// Frames read from the ring per extraction step (8 KiB of PCM).
pub const READ_FRAMES: usize = 2048;
/// The output buffer [`Card::step`] needs: a block of the encoder behind less
/// than a sector that waits for its rest. Between the steps of a song those
/// bytes are the song's: nothing else may use the buffer.
pub const OUT_BYTES: usize = MAX_BLOCK_BYTES + SECTOR;
const SECTOR: usize = 512;
/// Clusters for the ring file are found so many bytes at a time, ahead of its
/// writes. A growing file changes the same sector of the FAT with every
/// cluster; found ahead, each of those sectors is written once, one between
/// two chunks of the ring, and not eight in a row when the cache is full (3 s
/// on an old card).
const ROOM: u64 = 2 << 20;
/// The same for a song.
const SONG_ROOM: u64 = 512 << 10;

/// What is found of it in one go: it waits for nothing, and the capture has a
/// half due every 35 ms ([`orpheus_rec::reserve::PIECE`]).
fn piece<D: BlockDevice>(vol: &Volume<'_, D>) -> u64 {
    u64::from(vol.cluster_size()) * u64::from(orpheus_rec::reserve::PIECE)
}
/// The read buffer [`Card::step`] needs.
pub const READ_BYTES: usize = READ_FRAMES * 2 * CHANNELS as usize;
/// Fades at a cut without a gap.
pub const FADE_MS: u64 = 1000;
/// The write prefix while a song is written (`orpheus-fs` refuses
/// anything outside it), and the volume's usual one.
#[cfg(not(feature = "test-folder"))]
pub const SONG_PREFIX: &str = "/Recordings";
#[cfg(feature = "test-folder")]
pub const SONG_PREFIX: &str = "/.orpheus";
pub const HOME_PREFIX: &str = "/.orpheus";

/// The stage's bytes (the caller's RAM; on the device a slice of the card
/// task's arena that the capture fills elsewhere).
pub trait Stage {
    /// `len` bytes at `at` (a range [`Live::next_write`] handed out).
    fn bytes(&self, at: usize, len: usize) -> &[u8];
}

/// The canonical song index as the deck asks it (the library and its
/// journal: `orpheus_library::find_song`).
#[allow(async_fn_in_trait)]
pub trait Catalog<'c, D: BlockDevice> {
    /// A library has been built (else the answer covers the journal only,
    /// and the deck also looks in the tapes' own folders).
    fn has_library(&self) -> bool;
    /// The song on the card, if it is there.
    async fn find(&mut self, vol: &mut Volume<'c, D>, artist: &str, title: &str) -> Option<Song>;
}

/// Why the tape ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// Stopped (the user, a station change of the deck, power-off).
    Stopped,
    /// 1 MiB left on the card.
    CardFull,
    /// The card could not be written.
    CardError,
    /// Both sides full.
    TapeFull,
}

/// What failed when the tape ends with [`End::CardError`] (the firmware's
/// log line).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fail {
    /// Three writes of the ring in a row.
    RingWrite,
    /// A read of the ring for a song.
    RingRead,
    /// A write of a song's file.
    SongWrite,
}

impl Fail {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Fail::RingWrite => "ring-write",
            Fail::RingRead => "ring-read",
            Fail::SongWrite => "song-write",
        }
    }
}

/// What [`Card::step`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Activity {
    /// Wrote a chunk of the ring.
    Ring,
    /// Worked on a song.
    Song,
    /// Nothing to do now (wait for the capture).
    Idle,
    /// The tape is over: everything finished is saved.
    Finished(End),
}

/// The next song on its way to a file.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::large_enum_variant)]
enum Next {
    None,
    /// Looked up, waiting for its file ([`Card::open_step`]): the piece, the
    /// library's answer, whether there is a library.
    Found(Piece, Option<Song>, bool),
    /// Decided on, its folder known: its file is begun next
    /// ([`Card::begin_step`]).
    Opening(Opening),
}

#[derive(Clone, Copy, Debug)]
struct Opening {
    piece: Piece,
    save: Save,
    dir: Path,
    target: Option<Path>,
}

/// What the card loop does next ([`Card::work`]): the firmware awaits
/// one small future per step ([`Card::ring_step`], [`Card::extract_step`],
/// [`Card::finish_step`], [`Card::abort_step`], [`Card::look_step`],
/// [`Card::open_step`], [`Card::begin_step`]); [`Card::step`] does the
/// same for the host.
///
/// A step's future never awaits another step's: each is a separate
/// [`Work`] (UI-5e's first run on the player, 2026-11-28: the ring step
/// awaited the card-full abort inside it, 6.4 KB, and the extraction step
/// the song's end and abort, 10.5 KB, against the firmware's 4 KiB slot —
/// the tape ended at its first chunk).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Work {
    /// A chunk of the stage to the ring.
    Ring,
    /// A step of the song being extracted.
    Extract,
    /// The song extracted: its last block, tags and header.
    Finish,
    /// The song's file in place of the incomplete copy.
    Rename,
    /// Its row in the library's journal.
    Enter,
    /// Its line in the tape's playlist.
    List,
    /// Clusters for the ring file ahead of its writes.
    Room,
    /// One sector of the file system written back.
    Back,
    /// The song given up (lost, card full, card error): its file removed.
    Abort,
    /// The next finished piece: the deck's rules and the library.
    Look,
    /// Decide on the piece looked up and find its folder.
    Open,
    /// Begin its file.
    Begin,
    /// Nothing now.
    Idle,
    /// The tape is over.
    Finished(End),
}

async fn make_dirs<D: BlockDevice>(vol: &mut Volume<'_, D>, dir: &str) {
    for (i, _) in dir.match_indices('/').skip(1) {
        let _ = vol.create_dir(&dir[..i]).await;
    }
    let _ = vol.create_dir(dir).await;
}

fn join(dir: &str, name: &str) -> Path {
    let mut p = Path::of(dir);
    p.push("/");
    p.push(name);
    p
}

/// Read frames `from..from + buf.len()/4` of the ring (two reads across
/// its end).
async fn ring_read<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    f: &mut File,
    view: &RingView,
    from: u64,
    buf: &mut [u8],
) -> bool {
    let fb = 2 * u64::from(CHANNELS);
    let n = buf.len() as u64 / fb;
    let first = (view.frames - from % view.frames).min(n);
    let (a, b) = buf.split_at_mut((first * fb) as usize);
    f.set_position(view.offset(from));
    if vol.read_exact_or_eof(f, a).await.ok() != Some(a.len()) {
        return false;
    }
    if !b.is_empty() {
        f.set_position(0);
        if vol.read_exact_or_eof(f, b).await.ok() != Some(b.len()) {
            return false;
        }
    }
    true
}

/// The extraction's next step ([`Work::Extract`], [`Work::Finish`],
/// [`Work::Abort`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JobNext {
    Extract,
    Finish,
    Rename,
    Enter,
    List,
    /// Given up; the deck has already been told (`unsave`).
    Abort,
}

/// A step of an extraction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    More,
    /// All frames encoded: finish.
    Ready,
    /// The ring overtook it.
    Lost,
    /// The card failed.
    Failed(Fail),
}

/// A song being extracted from the ring and encoded into its file.
struct Extract<B> {
    enc: Encoder<B>,
    file: File,
    /// The file being written; the final name when it replaces another.
    path: Path,
    target: Option<Path>,
    piece: Piece,
    save: Save,
    album: FileName,
    next: u64,
    header_len: u64,
    bytes: u64,
    /// Bytes at the start of the output buffer that are not written yet.
    fill: usize,
    /// Bytes of the file that have clusters.
    room: u64,
    fade: u64,
    /// Given up: how far its file is removed.
    gone: Removal,
}

impl<B: AsRef<[i16]> + AsMut<[i16]>> Extract<B> {
    #[allow(clippy::too_many_arguments)]
    async fn begin<D: BlockDevice>(
        slot: &mut Option<Extract<B>>,
        vol: &mut Volume<'_, D>,
        cfg: &Config,
        piece: &Piece,
        save: &Save,
        dir: &str,
        target: Option<Path>,
        album: &FileName,
        buf: B,
        out: &mut [u8],
        scratch: &mut [u8],
    ) -> Result<(), B> {
        let path = match target {
            Some(t) => {
                let mut p = t;
                p.push(".part");
                p
            }
            None => join(dir, save.file.as_str()),
        };
        vol.set_write_prefix(Some(SONG_PREFIX));
        make_dirs(vol, dir).await;
        let opened = vol.open(path.as_str(), OpenMode::Truncate).await;
        vol.set_write_prefix(Some(HOME_PREFIX));
        let Ok(file) = opened else { return Err(buf) };
        let enc = Encoder::new(cfg.params(), buf);
        let mut h = [0u8; MAX_HEADER];
        let n = enc.header(&mut h, 0);
        if cfg.format == Format::Flac {
            // STREAMINFO is not the last block: the comments follow.
            if let Some(b) = h.get_mut(4) {
                *b &= 0x7F;
            }
        }
        // In its place at once: this future holds no second copy.
        let x = slot.insert(Extract {
            enc,
            file,
            path,
            target,
            piece: *piece,
            save: *save,
            album: *album,
            next: piece.start,
            header_len: n as u64,
            bytes: 0,
            fill: 0,
            room: 0,
            fade: cfg.frames(FADE_MS),
            gone: Removal::START,
        });
        let mut ok = x.put(vol, out, &h[..n]).await;
        if cfg.format == Format::Flac {
            let k = tags::vorbis_block(&song_tags(piece, save, album, cfg).tags(), scratch);
            ok &= x.put(vol, out, &scratch[..k]).await;
            x.header_len += k as u64;
        }
        if !ok {
            let _ = remove(vol, path.as_str()).await;
            if let Some(x) = slot.take() {
                return Err(x.into_buf());
            }
        }
        Ok(())
    }

    /// The whole sectors that wait, to the card. A song is written in whole
    /// sectors from the file's first byte on: a write that ends inside a
    /// sector leaves it to the file system's cache, which writes it alone
    /// (0.2 s on an old card; there were one or two for each block).
    async fn put_sectors<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>, out: &mut [u8]) -> bool {
        let n = self.fill / SECTOR * SECTOR;
        if n == 0 {
            return true;
        }
        // Clusters ahead, as the ring's: else each write that comes to the
        // end of a cluster is cut in two there.
        if self.file.position() + n as u64 > self.room {
            let to = self.room + SONG_ROOM;
            while self.room < to {
                self.room = (self.room + piece(vol)).min(to);
                if vol.reserve(&mut self.file, self.room).await.is_err() {
                    self.room = to;
                }
                // (It waited for nothing: the capture's turn.)
                embassy_futures::yield_now().await;
            }
        }
        let ok = vol.write(&mut self.file, &out[..n]).await.is_ok();
        out.copy_within(n..self.fill, 0);
        self.fill -= n;
        ok
    }

    /// `bytes` behind what waits.
    async fn put<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        out: &mut [u8],
        mut bytes: &[u8],
    ) -> bool {
        while !bytes.is_empty() {
            if self.fill == out.len() && !self.put_sectors(vol, out).await {
                return false;
            }
            let k = bytes.len().min(out.len() - self.fill);
            out[self.fill..self.fill + k].copy_from_slice(&bytes[..k]);
            self.fill += k;
            bytes = &bytes[k..];
        }
        true
    }

    async fn write_out<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>, out: &mut [u8]) -> bool {
        if out.len() - self.fill < MAX_BLOCK_BYTES && !self.put_sectors(vol, out).await {
            return false;
        }
        let k = self.enc.encode(&mut out[self.fill..]);
        self.fill += k;
        self.bytes += k as u64;
        true
    }

    async fn step<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        ring: &mut File,
        live: &RefCell<impl BorrowMut<Live>>,
        read: &mut [u8],
        out: &mut [u8],
    ) -> Step {
        let view = lr(live).view();
        let p = &self.piece;
        if self.next >= p.end {
            return Step::Ready;
        }
        // Whole sectors of the ring from the second read on: parts of one go
        // through the file system's cache and push its dirty sectors out.
        let off = view.offset(self.next) % SECTOR as u64 / 4;
        let n = (p.end - self.next).min((read.len() / SECTOR * SECTOR / 4) as u64 - off);
        if self.next < view.oldest() {
            return Step::Lost;
        }
        // Frames that are on the card: all, or, when the tape stopped while the
        // card stood still, all but the last ones (a hole).
        let have = view.on_card.saturating_sub(self.next).min(n);
        if have < n && !view.last {
            // Not on the card yet (the stage is behind): later.
            return Step::More;
        }
        let bytes = &mut read[..(n * 4) as usize];
        bytes[(have * 4) as usize..].fill(0);
        if have > 0 && !ring_read(vol, ring, &view, self.next, &mut bytes[..(have * 4) as usize]).await {
            return Step::Failed(Fail::RingRead);
        }
        for (a, b) in lr(live).holes_in(self.next, self.next + n) {
            bytes[(a * 4) as usize..(b * 4) as usize].fill(0);
        }
        // Samples with the fades, into the encoder.
        let (start, end, fade) = (p.start, p.end, self.fade.max(1));
        let (fade_in, fade_out) = (p.fade_in, p.fade_out);
        let mut s = [0i16; 256];
        let mut frame = self.next;
        for chunk in bytes.chunks(512) {
            let k = chunk.len() / 2;
            for (i, d) in s[..k].iter_mut().enumerate() {
                let v = i16::from_le_bytes([chunk[2 * i], chunk[2 * i + 1]]);
                let f = frame + (i / 2) as u64;
                let mut g = fade;
                if fade_in && f - start < fade {
                    g = f - start;
                }
                if fade_out && end - f <= fade {
                    g = g.min(end - f - 1);
                }
                *d = if g >= fade { v } else { (i64::from(v) * g as i64 / fade as i64) as i16 };
            }
            frame += (k / 2) as u64;
            let mut pcm = &s[..k];
            while !pcm.is_empty() {
                let took = self.enc.push(pcm);
                pcm = &pcm[took..];
                if self.enc.ready() && !self.write_out(vol, out).await {
                    return Step::Failed(Fail::SongWrite);
                }
            }
        }
        self.next += n;
        Step::More
    }

    /// The last block, the tags, the header, and the file's entry: all but
    /// the last block stays in the file system's cache ([`Work::Back`]). In
    /// place (`&mut self`; [`Extract::into_buf`] after): a future taking the
    /// extraction by value holds a second copy of it (1.3 KB) — UI-5e's
    /// first run on the player had a 10.5 KB step future.
    async fn finish<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        cfg: &Config,
        out: &mut [u8],
        scratch: &mut [u8],
    ) -> bool {
        let mut ok = self.write_out(vol, out).await;
        let mut h = [0u8; MAX_HEADER];
        let n = if cfg.format == Format::Flac {
            let n = self.enc.header(&mut h, 0);
            if let Some(b) = h.get_mut(4) {
                *b &= 0x7F;
            }
            n.min(flac::HEADER_LEN)
        } else {
            // The tags (0.7 KB) only while the trailer is built, not
            // across the writes.
            let k = tags::wav_trailer(&song_tags(&self.piece, &self.save, &self.album, cfg).tags(), scratch);
            ok &= self.put(vol, out, &scratch[..k]).await;
            self.enc.header(&mut h, k as u32)
        };
        ok &= self.put_sectors(vol, out).await;
        ok &= vol.write(&mut self.file, &out[..self.fill]).await.is_ok();
        self.file.set_position(0);
        ok &= vol.write(&mut self.file, &h[..n]).await.is_ok();
        let size = self.file.size();
        ok &= vol.set_len(&mut self.file, size).await.is_ok();
        ok &= vol.write_entry(&mut self.file).await.is_ok();
        ok
    }

    /// In place of the incomplete copy: a power cut leaves one of them.
    async fn rename<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) -> bool {
        let Some(target) = self.target else { return true };
        vol.set_write_prefix(Some(SONG_PREFIX));
        let r = vol.rename(self.path.as_str(), target.as_str()).await;
        vol.set_write_prefix(Some(HOME_PREFIX));
        self.path = target;
        r.is_ok()
    }

    /// Given up: the file closed and removed (in place, as
    /// [`Extract::finish`]), a step at a time; `true` when it is gone. A
    /// song can be 15 minutes long: 170 MB as WAV.
    async fn abort<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) -> bool {
        if self.gone == Removal::START {
            let size = self.file.size();
            let _ = vol.set_len(&mut self.file, size).await;
            let _ = vol.write_entry(&mut self.file).await;
        }
        vol.set_write_prefix(Some(SONG_PREFIX));
        let r = vol.remove_step(&mut self.gone, self.path.as_str()).await;
        vol.set_write_prefix(Some(HOME_PREFIX));
        !matches!(r, Ok(false))
    }

    fn into_buf(self) -> B {
        self.enc.into_buf()
    }
}

async fn remove<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str) -> FsResult<(), D> {
    vol.set_write_prefix(Some(SONG_PREFIX));
    let r = vol.remove(path).await;
    vol.set_write_prefix(Some(HOME_PREFIX));
    r
}

/// The tag values of a song (owned, so the extraction can rebuild them).
struct SongTags {
    title: crate::split::Name,
    artist: crate::split::Name,
    album: FileName,
    track: u16,
    date: crate::text::Text<10>,
    genre: &'static str,
    comment: crate::text::Text<320>,
    partial: bool,
}

impl SongTags {
    fn tags(&self) -> Tags<'_> {
        Tags {
            title: self.title.as_str(),
            artist: self.artist.as_str(),
            album: self.album.as_str(),
            track: self.track,
            date: self.date.as_str(),
            genre: self.genre,
            comment: self.comment.as_str(),
            album_artist: name::ALBUM_ARTIST,
            partial: self.partial,
        }
    }
}

/// The PTY's name for the genre tag (RDS's table; the RBDS names of a US
/// station come with the firmware's `pty_name` — the deck uses the RDS
/// one, as most of the world).
fn pty_name(pty: u8) -> &'static str {
    const RDS: [&str; 32] = [
        "",
        "News",
        "Current affairs",
        "Information",
        "Sport",
        "Education",
        "Drama",
        "Culture",
        "Science",
        "Varied",
        "Pop music",
        "Rock music",
        "Easy listening",
        "Light classical",
        "Serious classical",
        "Other music",
        "Weather",
        "Finance",
        "Children's programmes",
        "Social affairs",
        "Religion",
        "Phone-in",
        "Travel",
        "Leisure",
        "Jazz music",
        "Country music",
        "National music",
        "Oldies music",
        "Folk music",
        "Documentary",
        "Alarm test",
        "Alarm",
    ];
    RDS.get(usize::from(pty)).copied().unwrap_or("")
}

fn song_tags(p: &Piece, s: &Save, album: &FileName, _cfg: &Config) -> SongTags {
    let mut date = crate::text::Text::new();
    if let Some(w) = s.when.as_ref() {
        name::push_date(w, &mut date);
    }
    let mut comment = crate::text::Text::new();
    comment.push("Recorded from FM ");
    name::push_mhz(p.khz, &mut comment);
    if !p.ps.as_str().trim().is_empty() {
        comment.push(" ");
        comment.push(p.ps.as_str().trim());
    }
    if let Some(w) = s.when.as_ref() {
        comment.push(" on ");
        name::push_date(w, &mut comment);
        comment.push(" ");
        name::push_hm(w, ":", &mut comment);
    }
    if s.replace.is_none() && !s.file.as_str().contains(s.title.as_str()) {
        comment.push(" (");
        comment.push(s.artist.as_str());
        comment.push(" – ");
        comment.push(s.title.as_str());
        comment.push(")");
    }
    SongTags {
        title: s.title,
        artist: s.artist,
        album: *album,
        track: s.no,
        date,
        genre: pty_name(p.pty),
        comment,
        partial: s.partial,
    }
}

/// The tape's state on the card side. Plain data (a `File` is a value):
/// the firmware keeps it in the card task's arena.
pub struct Card<B> {
    pub deck: Deck,
    ring: File,
    ring_len: u64,
    job: Option<Extract<B>>,
    /// What [`Card::job`]'s next step is.
    job_next: JobNext,
    /// Why the tape ended with [`End::CardError`].
    pub fail: Option<Fail>,
    spare: Option<B>,
    /// Card space left (an estimate kept from the free count at the
    /// start).
    free: u64,
    /// The tape's folder path once made.
    dir: Option<Path>,
    /// The side of the last playlist line.
    side: Option<u8>,
    end: Option<End>,
    /// The song after the one being extracted.
    next: Next,
    /// When songs may be worked on while the radio goes on.
    pub gate: Gate,
    /// Sectors may wait in the file system's cache.
    back: bool,
    /// They belong to the ring: they do not wait for the gate.
    tidy: bool,
    /// Bytes of the ring file that have clusters, and that it can grow to.
    room: u64,
    /// Where the finding that has begun ends.
    room_to: u64,
    ring_max: u64,
    /// The folder [`SPARE_DIR`] was used.
    spare_used: bool,
    /// Bytes written to songs.
    pub song_bytes: u64,
}

impl<B: AsRef<[i16]> + AsMut<[i16]>> Card<B> {
    /// Open the ring file (made under `/.orpheus/radio/`; an older one is
    /// reused) and size the ring: `want` frames, fewer when the card has
    /// no room for them (`None`: not even a minute fits). Returns the
    /// card side and the ring's frames.
    pub async fn start<D: BlockDevice>(
        vol: &mut Volume<'_, D>,
        deck: Deck,
        want: u64,
        enc_buf: B,
    ) -> Result<(Card<B>, u64), (End, B)> {
        let mut slot = None;
        let frames = Self::start_in(&mut slot, vol, deck, want, enc_buf).await?;
        let Some(c) = slot else { unreachable!("start_in fills the slot when it succeeds") };
        Ok((c, frames))
    }

    /// [`Card::start`] into `slot` (the firmware keeps the card side in its
    /// arena: no 3 KB value passes through a stack frame).
    pub async fn start_in<D: BlockDevice>(
        slot: &mut Option<Card<B>>,
        vol: &mut Volume<'_, D>,
        deck: Deck,
        want: u64,
        enc_buf: B,
    ) -> Result<u64, (End, B)> {
        make_dirs(vol, RING_DIR).await;
        // The tapes' folder now, before the capture, and one that becomes this
        // tape's: a new folder takes over a second on the player's card (its
        // cluster zeroed one sector per write), a hole in the radio once the
        // tape runs.
        vol.set_write_prefix(Some(SONG_PREFIX));
        make_dirs(vol, SPARE_DIR).await;
        vol.set_write_prefix(Some(HOME_PREFIX));
        let Ok(mut ring) = vol.open(RING_PATH, OpenMode::Create).await else {
            return Err((End::CardError, enc_buf));
        };
        let free = vol.free_bytes().await.unwrap_or(0);
        let have = ring.size();
        let fb = u64::from(deck.cfg.frame_bytes());
        let chunk = crate::live::CHUNK_FRAMES;
        // The ring may grow into at most half of the free space.
        let room = have + free.saturating_sub(LOW_SPACE) / 2;
        let frames = (want.min(room / fb)) / chunk * chunk;
        if deck.cfg.ms(frames) < 60_000 {
            let _ = vol.close(ring).await;
            return Err((End::CardFull, enc_buf));
        }
        // The volume's "in use" mark and all that waits in the file system's
        // cache: on the card before the capture starts.
        let room = have.max((2 * ROOM).min(frames * fb));
        let _ = vol.reserve(&mut ring, room).await;
        while vol.write_back_one().await.unwrap_or(false) {}
        *slot = Some(Card {
            deck,
            ring,
            ring_len: have,
            job: None,
            job_next: JobNext::Extract,
            fail: None,
            spare: Some(enc_buf),
            free,
            dir: None,
            side: None,
            end: None,
            song_bytes: 0,
            next: Next::None,
            gate: Gate::default(),
            back: false,
            tidy: false,
            room,
            room_to: room,
            ring_max: frames * fb,
            spare_used: false,
        });
        Ok(frames)
    }

    /// Card space left, as estimated.
    #[must_use]
    pub fn free(&self) -> u64 {
        self.free
    }

    /// A song is being extracted.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn spend(&mut self, bytes: u64) {
        self.free = self.free.saturating_sub(bytes);
    }

    fn low(&self) -> bool {
        self.free < LOW_SPACE
    }

    /// What to do next (no card access). Called between any two steps: it
    /// measures them ([`Gate`]).
    pub fn work<L: BorrowMut<Live>>(&mut self, live: &RefCell<L>) -> Work {
        let l = lr(live);
        let open = self.gate.look(l.captured(), l.bridged(), l.cfg.rate) || l.stopping() || l.paused();
        if l.given_up() && self.end.is_none() {
            // (A piece that comes now is not looked at: `look_step`.)
            self.end = Some(End::Stopped);
            self.next = Next::None;
            if self.job_next == JobNext::Extract {
                self.give_up();
            }
        }
        let w = self.pick(&l, open);
        self.gate.begin(match w {
            Work::Ring | Work::Room => Doing::Ring,
            Work::Idle | Work::Finished(_) => Doing::Nothing,
            _ => Doing::Song,
        });
        w
    }

    /// `open`: songs may be written now. Looking is reading, and always may.
    fn pick(&self, l: &Live, open: bool) -> Work {
        if l.write_due() {
            return Work::Ring;
        }
        // (All of it before its table goes to the card.)
        if self.room < self.room_to && !l.stopping() {
            return Work::Room;
        }
        if self.back && (open || self.tidy) {
            return Work::Back;
        }
        if self.room < self.ring_max && self.ring_len + ROOM > self.room && !l.stopping() {
            return Work::Room;
        }
        // The next piece looked at while a song is extracted or waits (talk
        // is dropped at once, a song waits): an extraction slower than the
        // radio otherwise lets short talk pieces push the next songs out of
        // the splitter's queue (UI-5e on the player, 2026-11-28: 2 songs
        // saved of 5).
        if matches!(self.next, Next::None) && l.piece_ready() {
            return Work::Look;
        }
        if self.job.is_some() {
            return match self.job_next {
                _ if !open => Work::Idle,
                JobNext::Extract => Work::Extract,
                JobNext::Finish => Work::Finish,
                JobNext::Rename => Work::Rename,
                JobNext::Enter => Work::Enter,
                JobNext::List => Work::List,
                JobNext::Abort => Work::Abort,
            };
        }
        match &self.next {
            Next::Opening(_) if open => return Work::Begin,
            // (One that is lost by now goes without a write.)
            Next::Found(p, ..) if open || p.start < l.view().oldest() => return Work::Open,
            Next::None if l.stopping() && l.drained() => {
                return Work::Finished(self.end.unwrap_or(if self.deck.full {
                    End::TapeFull
                } else {
                    End::Stopped
                }));
            }
            _ => {}
        }
        Work::Idle
    }

    /// One bounded piece of card work (see the module documentation).
    pub async fn step<'c, L: BorrowMut<Live>, D: BlockDevice, C: Catalog<'c, D>, S: Stage>(
        &mut self,
        vol: &mut Volume<'c, D>,
        live: &RefCell<L>,
        stage: &S,
        cat: &mut C,
        read: &mut [u8],
        out: &mut [u8],
    ) -> Activity {
        match self.work(live) {
            Work::Ring => {
                own!(self.ring_step(vol, live, stage, read));
                Activity::Ring
            }
            Work::Extract => {
                own!(self.extract_step(vol, live, read, out));
                Activity::Song
            }
            Work::Finish => {
                own!(self.finish_step(vol, out, read));
                Activity::Song
            }
            Work::Rename => {
                own!(self.rename_step(vol));
                Activity::Song
            }
            Work::Enter => {
                own!(self.enter_step(vol));
                Activity::Song
            }
            Work::List => {
                own!(self.list_step(vol));
                Activity::Song
            }
            Work::Room => {
                own!(self.room_step(vol));
                Activity::Ring
            }
            Work::Back => {
                own!(self.back_step(vol));
                Activity::Song
            }
            Work::Abort => {
                own!(self.abort_step(vol));
                Activity::Song
            }
            Work::Look => {
                own!(self.look_step(vol, live, cat));
                Activity::Song
            }
            Work::Open => {
                own!(self.open_step(vol, live));
                Activity::Song
            }
            Work::Begin => {
                own!(self.begin_step(vol, out, read));
                Activity::Song
            }
            Work::Idle => Activity::Idle,
            Work::Finished(e) => Activity::Finished(e),
        }
    }

    /// The stage's next chunk to the ring, if one is due; whether one was.
    ///
    /// A hole in the ring's first pass (the stage overflowed before the
    /// file reached that far) is first filled up to the chunk with zeros
    /// from `zeros` (any scratch buffer; it is cleared), a piece of at most
    /// `zeros.len()` per step: writing past the file's end would have the
    /// file system zero-fill the whole gap one sector per write, which on
    /// the player's card (≈ 6 ms a single-sector write: a new folder, 256
    /// of them, took 1.6 s) took longer than the hole and made a longer
    /// one — UI-5e's first WAV tape lost 140 s of radio in holes, one ring
    /// step 59 s (2026-11-28).
    pub async fn ring_step<L: BorrowMut<Live>, D: BlockDevice, S: Stage>(
        &mut self,
        vol: &mut Volume<'_, D>,
        live: &RefCell<L>,
        stage: &S,
        zeros: &mut [u8],
    ) -> bool {
        let w = lv(live).next_write();
        if let Some(w) = w {
            let filling = w.file_at > self.ring_len && !zeros.is_empty();
            let (at, ok) = if filling {
                let n = (w.file_at - self.ring_len).min(zeros.len() as u64) as usize;
                zeros[..n].fill(0);
                self.ring.set_position(self.ring_len);
                (self.ring_len + n as u64, vol.write(&mut self.ring, &zeros[..n]).await.is_ok())
            } else {
                self.ring.set_position(w.file_at);
                let ok = vol.write(&mut self.ring, stage.bytes(w.at, w.len)).await.is_ok();
                (w.file_at + w.len as u64, ok)
            };
            if ok && at > self.ring_len {
                self.spend(at - self.ring_len);
                self.ring_len = at;
            }
            let failed = {
                let mut l = lv(live);
                if filling && ok {
                    // The chunk itself is written once the file reaches it.
                    l.put_back();
                } else {
                    l.written(ok);
                }
                l.failed()
            };
            if failed && self.end.is_none() {
                self.end = Some(End::CardError);
                self.fail = Some(Fail::RingWrite);
                self.deck.tell(Note::CardError, "", "");
            }
            if self.low() && self.end.is_none() {
                self.card_full(live);
            }
            return true;
        }
        false
    }

    /// A step of the song being extracted (its end and its abort are
    /// steps of their own: [`Card::finish_step`], [`Card::abort_step`]).
    pub async fn extract_step<L: BorrowMut<Live>, D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        live: &RefCell<L>,
        read: &mut [u8],
        out: &mut [u8],
    ) {
        // In place: a copy of the extraction in this future would be 1.3 KB.
        let Some(job) = self.job.as_mut() else { return };
        let before = job.bytes;
        let st = own!(job.step(vol, &mut self.ring, live, read, out));
        let added = job.bytes - before;
        let save = job.save;
        self.spend(added);
        self.song_bytes += added;
        match st {
            Step::More => {
                if self.low() && self.end.is_none() {
                    self.card_full(live);
                }
            }
            Step::Ready => self.job_next = JobNext::Finish,
            Step::Lost => {
                self.deck.unsave(&save);
                if let Some(job) = self.job.as_ref() {
                    self.deck.lost(&job.piece);
                }
                self.job_next = JobNext::Abort;
            }
            Step::Failed(why) => {
                self.fail = Some(why);
                self.deck.unsave(&save);
                self.job_next = JobNext::Abort;
                if self.end.is_none() {
                    self.end = Some(End::CardError);
                    self.deck.tell(Note::CardError, "", "");
                    lv(live).stop();
                }
            }
        }
    }

    /// The song extracted: its last block, tags, header and entry.
    pub async fn finish_step<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        out: &mut [u8],
        scratch: &mut [u8],
    ) {
        let cfg = self.deck.cfg;
        let Some(job) = self.job.as_mut() else { return };
        self.back = true;
        if own!(job.finish(vol, &cfg, out, scratch)) {
            self.job_next = if job.target.is_some() { JobNext::Rename } else { JobNext::Enter };
        } else {
            self.give_up();
        }
    }

    /// The song's file in place of the incomplete copy.
    pub async fn rename_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        let Some(job) = self.job.as_mut() else { return };
        self.back = true;
        if own!(job.rename(vol)) {
            self.job_next = JobNext::Enter;
        } else {
            self.deck.unsave(&job.save);
            self.release();
        }
    }

    /// The song is in its file: the library's journal learns it.
    pub async fn enter_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        let mut b = [0u8; journal::MAX_ROW * 2];
        let Some(job) = self.job.as_ref() else { return };
        let Some(loc) = own!(locator(vol, job.path.as_str())) else {
            self.deck.unsave(&job.save);
            self.release();
            return;
        };
        let rows = self.rows(loc, &mut b);
        self.back = true;
        own!(append(vol, journal::PATH, &b[..rows]));
        self.job_next = JobNext::List;
    }

    /// The song's line in the tape's playlist (none for one that replaced
    /// another in its place); the song is done.
    pub async fn list_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        let mut t = crate::text::Text::<384>::new();
        let path = self.playlist(&mut t);
        self.release();
        if let Some(path) = path {
            self.back = true;
            vol.set_write_prefix(Some(SONG_PREFIX));
            own!(append(vol, path.as_str(), t.as_str().as_bytes()));
            vol.set_write_prefix(Some(HOME_PREFIX));
        }
    }

    /// Clusters for the next [`ROOM`] of the ring file, a [`piece`] at a time.
    pub async fn room_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        if self.room >= self.room_to {
            self.room_to = (self.room + ROOM).min(self.ring_max);
        }
        self.room = (self.room + piece(vol)).min(self.room_to);
        // (Full: the ring's own write says so.)
        if vol.reserve(&mut self.ring, self.room).await.is_err() {
            self.room = self.room_to;
        }
        if self.room == self.room_to {
            (self.back, self.tidy) = (true, true);
        }
    }

    /// One sector of the file system's cache written back. (A flush would
    /// also take the volume's "in use" mark off for the ring's next write to
    /// set again: two more single sectors, `orpheus_rec::keep`.)
    pub async fn back_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        self.back = vol.write_back_one().await.unwrap_or(false);
        self.tidy &= self.back;
    }

    /// The song given up: its file closed and removed, in several calls
    /// ([`Card::work`] says [`Work::Abort`] until it is gone).
    pub async fn abort_step<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        if let Some(job) = self.job.as_mut()
            && !own!(job.abort(vol))
        {
            return;
        }
        self.back = true;
        self.release();
    }

    /// The extraction's buffer back to the spare; the next song starts
    /// with [`JobNext::Extract`].
    #[inline(never)]
    fn release(&mut self) {
        if let Some(j) = self.job.take() {
            self.spare = Some(j.into_buf());
        }
        self.job_next = JobNext::Extract;
    }

    /// The next finished piece: the deck's first look and, for a song, the
    /// library's answer; it then waits for [`Card::open_step`].
    pub async fn look_step<'c, L: BorrowMut<Live>, D: BlockDevice, C: Catalog<'c, D>>(
        &mut self,
        vol: &mut Volume<'c, D>,
        live: &RefCell<L>,
        cat: &mut C,
    ) {
        let piece = lv(live).pop();
        let Some(p) = piece else { return };
        if self.end.is_some() {
            return;
        }
        let lost = p.start < lr(live).view().oldest();
        let found = match self.deck.plan(&p, lost) {
            Plan::Drop(_) => return,
            Plan::Keep => None,
            Plan::Check => {
                let (title, artist) = self.deck.names(&p);
                let mut f = own!(cat.find(vol, artist.as_str(), title.as_str()));
                if f.is_none() && !cat.has_library() {
                    f = own!(folder_find(vol, artist.as_str(), title.as_str()));
                }
                f
            }
        };
        self.next = Next::Found(p, found, cat.has_library());
    }

    /// The piece looked up: the deck's decision, then its file begun (in
    /// the tape's folder, or in place of the incomplete copy).
    pub async fn open_step<L: BorrowMut<Live>, D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        live: &RefCell<L>,
    ) {
        let Next::Found(p, found, library) = core::mem::replace(&mut self.next, Next::None) else { return };
        if p.start < lr(live).view().oldest() {
            // The ring went over it while it waited.
            self.deck.lost(&p);
            return;
        }
        self.back = true;
        let Ok(mut save) = self.deck.decide(&p, found, library) else {
            if self.deck.full {
                lv(live).stop();
                self.end = Some(End::TapeFull);
            }
            return;
        };
        // Where it goes.
        let located = match save.replace {
            Some(r) => own!(locate(vol, r.loc)),
            None => None,
        };
        let mut target = None;
        let dir = match (save.replace, located) {
            (Some(_), Some((dir, name))) => {
                save.file = name;
                target = Some(join(dir.as_str(), name.as_str()));
                Some(dir)
            }
            (Some(_), None) => {
                // Gone since the scan: a new song of this tape.
                match self.deck.decide(&p, None, true) {
                    Ok(s) => save = s,
                    Err(_) => return,
                }
                own!(self.tape_dir(vol, &p))
            }
            (None, _) => own!(self.tape_dir(vol, &p)),
        };
        let Some(dir) = dir else {
            self.deck.unsave(&save);
            return;
        };
        self.next = Next::Opening(Opening { piece: p, save, dir, target });
    }

    /// Begin the file of the piece decided on (its header and, for FLAC,
    /// its comments).
    pub async fn begin_step<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        out: &mut [u8],
        scratch: &mut [u8],
    ) {
        let Next::Opening(o) = &self.next else { return };
        let Some(buf) = self.spare.take() else {
            self.next = Next::None;
            return;
        };
        self.back = true;
        let cfg = self.deck.cfg;
        let album = FileName::of(o.dir.as_str().rsplit('/').next().unwrap_or(""));
        let r = Extract::begin(
            &mut self.job,
            vol,
            &cfg,
            &o.piece,
            &o.save,
            o.dir.as_str(),
            o.target,
            &album,
            buf,
            out,
            scratch,
        )
        .await;
        if let Err(buf) = r {
            self.spare = Some(buf);
            let save = o.save;
            self.deck.unsave(&save);
        }
        self.next = Next::None;
    }

    /// 1 MiB left: the tape stops; a song being extracted is given up
    /// (its file removed by [`Card::abort_step`]), one extracted is
    /// finished.
    fn card_full<L: BorrowMut<Live>>(&mut self, live: &RefCell<L>) {
        self.end = Some(End::CardFull);
        self.deck.tell(Note::CardFull, "", "");
        lv(live).stop();
        if self.job_next == JobNext::Extract {
            self.give_up();
        }
    }

    /// The song being extracted given up (the deck told); its file is
    /// removed by the next [`Card::abort_step`].
    fn give_up(&mut self) {
        if self.job_next != JobNext::Abort
            && let Some(job) = self.job.as_ref()
        {
            self.deck.unsave(&job.save);
        }
        self.job_next = JobNext::Abort;
    }

    /// The tape's folder: made with the first song (named after the
    /// station then; ` 2`, ` 3`… when a tape of that name exists).
    async fn tape_dir<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>, p: &Piece) -> Option<Path> {
        if let Some(d) = self.dir {
            return Some(d);
        }
        let base = self.deck.folder_name(p.ps.as_str(), p.khz);
        for k in 1..100u32 {
            let mut f = base;
            if k > 1 {
                f.push(" ");
                f.push_num(k, 1);
            }
            let d = join(RADIO_DIR, f.as_str());
            if vol.exists(d.as_str()).await.unwrap_or(true) {
                continue;
            }
            vol.set_write_prefix(Some(SONG_PREFIX));
            self.spare_used = vol.rename(SPARE_DIR, d.as_str()).await.is_ok();
            if !self.spare_used {
                make_dirs(vol, d.as_str()).await;
            }
            vol.set_write_prefix(Some(HOME_PREFIX));
            if vol.exists(d.as_str()).await.unwrap_or(false) {
                self.deck.folder = Some(f);
                self.dir = Some(d);
                return Some(d);
            }
            return None;
        }
        None
    }

    /// The journal's rows for the song of [`Card::enter_step`]: it is on the
    /// card now, and the copy it replaced is not; the deck told.
    #[inline(never)]
    fn rows(&mut self, loc: Locator, b: &mut [u8; journal::MAX_ROW * 2]) -> usize {
        let Some(job) = self.job.as_ref() else { return 0 };
        let (save, cfg) = (&job.save, &self.deck.cfg);
        let mut rows = 0;
        if let Some(r) = save.replace {
            rows += journal::Row::remove(r.loc, r.name_hash).encode(b);
        }
        let row = journal::Row {
            flags: if save.partial { flags::PARTIAL } else { 0 },
            track: save.no,
            duration_ms: cfg.ms(job.enc.frames()) as u32,
            ..journal::Row::add(
                loc,
                orpheus_player::name_hash(file_name(&job.path)),
                save.artist.as_str(),
                save.title.as_str(),
                job.album.as_str(),
            )
        };
        rows += row.encode(&mut b[rows..]);
        if job.piece.kind == Kind::Song {
            self.deck.tell(Note::Saved, save.artist.as_str(), save.title.as_str());
        }
        rows
    }

    /// One more line of the tape's `Tape.m3u8` (the songs in order, the
    /// sides as comments) into `t`; the playlist's path.
    #[inline(never)]
    fn playlist(&mut self, t: &mut crate::text::Text<384>) -> Option<Path> {
        let job = self.job.as_ref().filter(|j| j.target.is_none())?;
        let save = &job.save;
        let dir = self.dir?;
        let path = join(dir.as_str(), name::PLAYLIST);
        if self.side.is_none() {
            t.push("#EXTM3U\n");
            if let Some(f) = self.deck.folder {
                t.push("#PLAYLIST:");
                t.push(f.as_str());
                t.push("\n");
            }
        }
        if self.deck.cfg.length.side_min().is_some() && self.side != Some(save.side) {
            t.push(if save.side == 0 { "# Side A\n" } else { "# Side B\n" });
        }
        self.side = Some(save.side);
        t.push("#EXTINF:");
        t.push_num((self.deck.cfg.ms(job.enc.frames()) / 1000) as u32, 1);
        t.push(",");
        if !save.artist.is_empty() {
            t.push(save.artist.as_str());
            t.push(" - ");
        }
        t.push(save.title.as_str());
        t.push("\n");
        t.push(file_name(&job.path));
        t.push("\n");
        Some(path)
    }

    /// Before [`Card::shut`]: a song still being extracted is given up.
    /// `true`: call [`Card::abort_step`], rest, and ask again (else `shut`
    /// does it all in one go).
    pub fn leaves_song(&mut self) -> bool {
        if self.job.is_some() {
            self.give_up();
        }
        self.job.is_some()
    }

    /// [`Card::close`] in place (the firmware keeps the card side in its
    /// arena): the ring closed, a song still being extracted given up.
    pub async fn shut<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) -> Option<End> {
        while self.leaves_song() {
            own!(self.abort_step(vol));
        }
        // `close` is `flush_file` and the handle's drop: the handle stays
        // in the card side, unused.
        let _ = vol.set_len(&mut self.ring, self.ring_len).await;
        let _ = vol.flush_file(&mut self.ring).await;
        if self.spare_used {
            // For the next tape: it can start at once.
            vol.set_write_prefix(Some(SONG_PREFIX));
            make_dirs(vol, SPARE_DIR).await;
            vol.set_write_prefix(Some(HOME_PREFIX));
            let _ = vol.flush().await;
        }
        self.end
    }

    /// After [`Activity::Finished`]: the ring closed, a song still being
    /// extracted given up (it missed its end; the splitter cut it).
    pub async fn close<D: BlockDevice>(mut self, vol: &mut Volume<'_, D>) -> (Deck, Option<B>, Option<End>) {
        let end = own!(self.shut(vol));
        let _ = vol.flush().await;
        (self.deck, self.spare, end)
    }

    /// Work left before the tape is over (pieces in the splitter's queue
    /// are the caller's to count).
    #[must_use]
    pub fn ended(&self) -> Option<End> {
        self.end
    }
}

fn file_name(p: &Path) -> &str {
    p.as_str().rsplit('/').next().unwrap_or("")
}

async fn locator<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str) -> Option<Locator> {
    let mut e = DirEntry::new();
    vol.stat(path, &mut e).await.ok()?;
    Some(e.locator())
}

/// Append bytes to a file (made if missing); its last sector and its entry
/// stay in the file system's cache.
async fn append<D: BlockDevice>(vol: &mut Volume<'_, D>, path: &str, bytes: &[u8]) {
    if let Some(dir) = path.rsplit_once('/').map(|(d, _)| d) {
        make_dirs(vol, dir).await;
    }
    if let Ok(mut f) = vol.open_append(path).await {
        let _ = vol.write(&mut f, bytes).await;
        let _ = vol.write_entry(&mut f).await;
    }
}

/// Without a library: a song with these names in a tape's folder
/// (`NN Artist - Title.ext`).
async fn folder_find<D: BlockDevice>(vol: &mut Volume<'_, D>, artist: &str, title: &str) -> Option<Song> {
    let mut tapes = vol.open_dir(RADIO_DIR).await.ok()?;
    let mut e = DirEntry::new();
    for _ in 0..1000 {
        if !vol.read_dir(&mut tapes, &mut e).await.ok()? {
            return None;
        }
        if !e.is_dir() || e.name().starts_with('.') {
            continue;
        }
        let Ok(mut songs) = vol.dir_cursor(&e) else { continue };
        let mut s = DirEntry::new();
        for _ in 0..1000 {
            match vol.read_dir(&mut songs, &mut s).await {
                Ok(true) => {}
                _ => break,
            }
            if s.is_dir() {
                continue;
            }
            if let Some((no, a, t)) = name::parse_song_file(s.name())
                && orpheus_library::song::same(a, t, artist, title)
            {
                return Some(Song {
                    loc: s.locator(),
                    name_hash: orpheus_player::name_hash(s.name()),
                    flags: 0,
                    track: no,
                    id: None,
                });
            }
        }
    }
    None
}

/// The tape folder and name of the file at `loc` (a radio recording to
/// replace): the folder whose first cluster is the locator's.
async fn locate<D: BlockDevice>(vol: &mut Volume<'_, D>, loc: Locator) -> Option<(Path, FileName)> {
    let mut e = DirEntry::new();
    vol.open_locator(loc, &mut e).await.ok()?;
    if e.is_dir() {
        return None;
    }
    let file = FileName::of(e.name());
    let mut tapes = vol.open_dir(RADIO_DIR).await.ok()?;
    let mut d = DirEntry::new();
    for _ in 0..1000 {
        if !vol.read_dir(&mut tapes, &mut d).await.ok()? {
            return None;
        }
        if d.is_dir() && d.first_cluster() == loc.dir {
            return Some((join(RADIO_DIR, d.name()), file));
        }
    }
    None
}
