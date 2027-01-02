//! Changes to playlists. Each is one flush of the volume and leaves, when
//! the power goes, the list as it was or as it should be:
//!
//! * **append**: the bytes go behind the end the folder entry states; the
//!   entry follows them (the file system writes data before the entry);
//! * **remove**: the line becomes a comment where it stands; no byte moves.
//!   A list from which much was removed keeps the comments;
//! * **create**: a new file, never one that exists.

use orpheus_fs::{BlockDevice, DirEntry, Error, File, OpenMode, SeekFrom};

use crate::card::Card;
use crate::path::{Path, relative_to, slash};
use crate::scan::{Entry, Scan, Span, Step, WINDOW};

/// The largest list read: a longer file with a playlist's name is not one.
pub const MAX_FILE: u32 = 4 << 20;

/// The longest gap between a list's valid end and its size that [`append`]
/// fills. A computer may leave one on exFAT (it reads as zeros), and a
/// damaged entry can claim gigabytes; the list is the owner's, so its end is
/// not moved either.
pub const MAX_GAP: u64 = 64 << 10;

/// First line of a list the player makes.
const HEADER: &[u8] = b"#EXTM3U\n";

/// Where a [`piece`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece {
    More,
    /// An entry; the scan stands behind it.
    Entry(Entry),
    End,
}

/// Read one window of `f` and go through its lines up to the next entry
/// for which `want` is true. At most three sectors.
pub fn piece<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    f: &mut File,
    s: &mut Scan,
    buf: &mut [u8; WINDOW],
    mut want: impl FnMut(&Entry) -> bool,
) -> Result<Piece, Error<D::Error>> {
    let size = f.size().min(u64::from(MAX_FILE)) as u32;
    let base = s.at();
    let n = (size.saturating_sub(base) as usize).min(WINDOW);
    f.set_position(u64::from(base));
    let n = vol.read(f, &mut buf[..n])?;
    let last = base.saturating_add(n as u32) >= size;
    loop {
        let from = (s.at() - base) as usize;
        match s.step(&buf[from.min(n)..n], last) {
            Step::Entry(e) if want(&e) => return Ok(Piece::Entry(e)),
            Step::Entry(_) | Step::Line => {}
            // The first line of a full window is never cut; a file cut
            // short under us ends here.
            Step::More if from == 0 => return Ok(Piece::End),
            Step::More => return Ok(Piece::More),
            Step::End => return Ok(Piece::End),
        }
    }
}

/// The bytes of `span` (an entry's path or title; at most what `buf`
/// holds).
pub fn bytes<'b, D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    f: &mut File,
    span: Span,
    buf: &'b mut [u8],
) -> Result<&'b [u8], Error<D::Error>> {
    let n = usize::from(span.len).min(buf.len());
    f.set_position(u64::from(span.off));
    let n = vol.read(f, &mut buf[..n])?;
    Ok(&buf[..n])
}

/// Entries to append, put together in a borrowed buffer.
#[derive(Debug)]
pub struct Record<'b> {
    b: &'b mut [u8],
    len: usize,
}

impl<'b> Record<'b> {
    pub fn new(b: &'b mut [u8]) -> Self {
        Self { b, len: 0 }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.b.get(..self.len).unwrap_or(&[])
    }

    fn put(&mut self, s: &[u8]) -> bool {
        let Some(to) = self.b.get_mut(self.len..self.len + s.len()) else { return false };
        to.copy_from_slice(s);
        self.len += s.len();
        true
    }

    fn put_path(&mut self, folder: &str, target: &str) -> bool {
        let n = self.b.get_mut(self.len..).and_then(|b| relative_to(folder, target, b));
        self.len += n.unwrap_or(0);
        n.is_some()
    }

    /// Add an entry of a list in `folder` for the file `target`; `false`,
    /// and nothing added, if there is no room (or the path cannot be
    /// written on a line). An empty title writes no `#EXTINF` line.
    pub fn push_from(&mut self, title: &str, seconds: u32, folder: &str, target: &str) -> bool {
        let keep = self.len;
        let line = |s: &str| !s.bytes().any(|b| b == b'\n' || b == b'\r' || b == 0);
        let mut d = [0u8; 10];
        let title = if line(title) { title } else { "" };
        let ok = line(target)
            && (title.is_empty()
                || (self.put(b"#EXTINF:")
                    && self.put(digits(seconds, &mut d))
                    && self.put(b",")
                    && self.put(title.as_bytes())
                    && self.put(b"\n")))
            && self.put_path(folder, target)
            && self.put(b"\n");
        if !ok {
            self.len = keep;
        }
        ok
    }
}

fn digits(mut v: u32, d: &mut [u8; 10]) -> &[u8] {
    let mut i = d.len();
    loop {
        i -= 1;
        d[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            return &d[i..];
        }
    }
}

/// Open the list `path` to append to, made with its folders' last level if
/// there is none.
pub fn open_append<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    path: &str,
) -> Result<File, Error<D::Error>> {
    match vol.open(path, OpenMode::ReadWrite) {
        Err(Error::NotFound) => {
            if let Some(dir) = slash(path).and_then(|i| path.get(..i)) {
                make_dir(vol, dir)?;
            }
            vol.open(path, OpenMode::Create)
        }
        r => r,
    }
}

fn make_dir<D: BlockDevice>(vol: &mut Card<'_, '_, '_, D>, dir: &str) -> Result<(), Error<D::Error>> {
    if dir.is_empty() {
        return Ok(());
    }
    match vol.create_dir(dir) {
        Err(Error::AlreadyExists) => Ok(()),
        r => r,
    }
}

/// Write the records behind the end of the list; a last line without its
/// end gets one first. The list on the card grows with the next flush
/// (`Volume::flush_file`): until then a power cut leaves the old one.
/// `Corrupt`, with nothing changed, if it ends in more than [`MAX_GAP`]
/// that was never written.
pub fn append<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    f: &mut File,
    r: &Record<'_>,
) -> Result<(), Error<D::Error>> {
    if f.size() - f.valid_length() > MAX_GAP {
        return Err(Error::Corrupt);
    }
    if f.size() == 0 {
        vol.write(f, HEADER)?;
    } else {
        let mut b = [0u8];
        f.seek(SeekFrom::End(-1));
        vol.read(f, &mut b)?;
        f.seek(SeekFrom::End(0));
        if b[0] != b'\n' && b[0] != b'\r' {
            vol.write(f, b"\n")?;
        }
    }
    vol.write(f, r.as_bytes())?;
    Ok(())
}

/// Take the entry `e` (from a scan of this very file) out of the M3U `f`:
/// its path line and its title line become comments.
pub fn remove<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    f: &mut File,
    e: &Entry,
) -> Result<(), Error<D::Error>> {
    if e.path.is_empty() {
        return Err(Error::NotFound);
    }
    if !e.info.is_empty() {
        // `#EXTINF:` no longer: the next path must not take the title.
        f.set_position(u64::from(e.info.off) + 1);
        vol.write(f, b"-")?;
    }
    let mut b = [0u8; 4];
    let head = bytes(vol, f, Span { off: e.path.off, len: e.path.len.min(4) }, &mut b)?;
    // The whole first character, so that the file stays UTF-8.
    let n = match head.first() {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => 1,
    };
    let n = if head.get(..n).is_some_and(|c| core::str::from_utf8(c).is_ok()) { n } else { 1 };
    f.set_position(u64::from(e.path.off));
    vol.write(f, &b"####"[..n])?;
    vol.flush_file(f)
}

/// Make a list `folder/base N.m3u8` with the first free number; its path is
/// in `out`.
pub fn create<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    folder: &str,
    base: &str,
    e: &mut DirEntry,
    out: &mut Path,
) -> Result<(), Error<D::Error>> {
    for n in 1..=999 {
        out.clear();
        let mut d = [0u8; 10];
        let d = core::str::from_utf8(digits(n, &mut d)).unwrap_or("");
        if !(out.push_str(folder)
            && out.push(base)
            && out.push_str(" ")
            && out.push_str(d)
            && out.push_str(".m3u8"))
        {
            return Err(Error::NameTooLong);
        }
        match vol.stat(out.as_str(), e) {
            Err(Error::NotFound) => {}
            Ok(()) => continue,
            Err(x) => return Err(x),
        }
        return create_as(vol, folder, out.as_str());
    }
    Err(Error::AlreadyExists)
}

/// Make the list `path` in `folder`; never over another file.
pub fn create_as<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    folder: &str,
    path: &str,
) -> Result<(), Error<D::Error>> {
    make_dir(vol, folder)?;
    let mut f = vol.open(path, OpenMode::CreateNew)?;
    vol.write(&mut f, HEADER)?;
    vol.flush_file(&mut f)
}
