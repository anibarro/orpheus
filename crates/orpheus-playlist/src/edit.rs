//! Changes to playlists. Each is one flush of the volume and leaves, when
//! the power goes, the list as it was or as it should be:
//!
//! * **append**: the bytes go behind the end the folder entry states; the
//!   entry follows them (the file system writes data before the entry);
//! * **remove**: the line becomes a comment where it stands; no byte moves.
//!   A list from which much was removed keeps the comments;
//! * **create**: a new file, never one that exists.

use orpheus_fs::{BlockDevice, DirEntry, Error, File, OpenMode, SeekFrom, Volume};

use crate::path::{Path, relative_to};
use crate::scan::{Entry, Scan, Span, Step, WINDOW};

/// The largest list read: a longer file with a playlist's name is not one.
pub const MAX_FILE: u32 = 4 << 20;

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
pub async fn piece<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    f: &mut File,
    s: &mut Scan,
    buf: &mut [u8; WINDOW],
    mut want: impl FnMut(&Entry) -> bool,
) -> Result<Piece, Error<D::Error>> {
    let size = f.size().min(u64::from(MAX_FILE)) as u32;
    let base = s.at();
    let n = (size.saturating_sub(base) as usize).min(WINDOW);
    f.set_position(u64::from(base));
    let n = vol.read_exact_or_eof(f, &mut buf[..n]).await?;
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
pub async fn bytes<'b, D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    f: &mut File,
    span: Span,
    buf: &'b mut [u8],
) -> Result<&'b [u8], Error<D::Error>> {
    let n = usize::from(span.len).min(buf.len());
    f.set_position(u64::from(span.off));
    let n = vol.read_exact_or_eof(f, &mut buf[..n]).await?;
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
            && relative_to(folder, target, |s| self.put(s.as_bytes()))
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
pub async fn open_append<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    path: &str,
) -> Result<File, Error<D::Error>> {
    match vol.open(path, OpenMode::ReadWrite).await {
        Err(Error::NotFound) => {
            if let Some((dir, _)) = path.rsplit_once('/') {
                make_dir(vol, dir).await?;
            }
            vol.open(path, OpenMode::Create).await
        }
        r => r,
    }
}

async fn make_dir<D: BlockDevice>(vol: &mut Volume<'_, D>, dir: &str) -> Result<(), Error<D::Error>> {
    if dir.is_empty() {
        return Ok(());
    }
    match vol.create_dir(dir).await {
        Err(Error::AlreadyExists) => Ok(()),
        r => r,
    }
}

/// Write the records behind the end of the list; a last line without its
/// end gets one first. The list on the card grows with the next flush
/// (`Volume::flush_file`): until then a power cut leaves the old one.
pub async fn append<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    f: &mut File,
    r: &Record<'_>,
) -> Result<(), Error<D::Error>> {
    if f.size() == 0 {
        vol.write(f, HEADER).await?;
    } else {
        let mut b = [0u8];
        f.seek(SeekFrom::End(-1));
        vol.read_exact_or_eof(f, &mut b).await?;
        f.seek(SeekFrom::End(0));
        if b[0] != b'\n' && b[0] != b'\r' {
            vol.write(f, b"\n").await?;
        }
    }
    vol.write(f, r.as_bytes()).await?;
    Ok(())
}

/// Take the entry `e` (from a scan of this very file) out of the M3U `f`:
/// its path line and its title line become comments.
pub async fn remove<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    f: &mut File,
    e: &Entry,
) -> Result<(), Error<D::Error>> {
    if e.path.is_empty() {
        return Err(Error::NotFound);
    }
    if !e.info.is_empty() {
        // `#EXTINF:` no longer: the next path must not take the title.
        f.set_position(u64::from(e.info.off) + 1);
        vol.write(f, b"-").await?;
    }
    let mut b = [0u8; 4];
    let head = bytes(vol, f, Span { off: e.path.off, len: e.path.len.min(4) }, &mut b).await?;
    // The whole first character, so that the file stays UTF-8.
    let n = match head.first() {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => 1,
    };
    let n = if head.get(..n).is_some_and(|c| core::str::from_utf8(c).is_ok()) { n } else { 1 };
    f.set_position(u64::from(e.path.off));
    vol.write(f, &b"####"[..n]).await?;
    vol.flush_file(f).await
}

/// Make a list `folder/base N.m3u8` with the first free number; its path is
/// in `out`.
pub async fn create<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    folder: &str,
    base: &str,
    e: &mut DirEntry,
    out: &mut Path,
) -> Result<(), Error<D::Error>> {
    make_dir(vol, folder).await?;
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
        match vol.stat(out.as_str(), e).await {
            Err(Error::NotFound) => {}
            Ok(()) => continue,
            Err(x) => return Err(x),
        }
        let mut f = vol.open(out.as_str(), OpenMode::CreateNew).await?;
        vol.write(&mut f, HEADER).await?;
        return vol.close(f).await;
    }
    Err(Error::AlreadyExists)
}
