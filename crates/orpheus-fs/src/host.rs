//! Host-side block devices and a tiny executor (feature `std`).
//!
//! * [`RamDisk`]: an image in memory.
//! * [`CowDisk`]: a shared image and the sectors written since: a copy costs
//!   those only (tests that try every point of a power cut).
//! * [`FileDisk`]: an image file; optionally skips writing all-zero sectors
//!   onto ranges that already read as zero, which keeps sparse test images
//!   sparse.
//! * [`FaultyDisk`]: wraps a device and simulates a power cut: after a
//!   chosen number of sector writes every write fails (a multi-sector write
//!   that crosses the point is torn), and reads keep working.
//! * [`TimedDisk`]: wraps a device and counts how long the card holds the
//!   CPU without a rest (REST-1).
//! * [`block_on`]: polls a future to completion with a no-op waker (the host
//!   devices never return `Pending`).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::vec::Vec;

use crate::block::{BlockDevice, SECTOR_SIZE, Sector};

/// Errors of the host devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostError {
    /// Host I/O failed.
    Io(std::io::ErrorKind),
    /// Access beyond the end of the image.
    OutOfRange,
    /// The simulated power is off.
    PowerCut,
}

/// Run a future to completion on the current thread.
pub fn block_on<F: core::future::Future>(f: F) -> F::Output {
    let mut f = core::pin::pin!(f);
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    loop {
        if let core::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

/// An in-memory image.
#[derive(Clone)]
pub struct RamDisk {
    /// Image bytes (length a multiple of 512).
    pub data: Vec<u8>,
    /// Sector reads/writes issued.
    pub reads: u64,
    /// Sector writes issued.
    pub writes: u64,
}

impl RamDisk {
    /// Zero-filled image of `sectors` sectors.
    #[must_use]
    pub fn new(sectors: u32) -> Self {
        RamDisk { data: std::vec![0; sectors as usize * SECTOR_SIZE], reads: 0, writes: 0 }
    }
    /// Wrap existing bytes (padded to whole sectors).
    #[must_use]
    pub fn from_bytes(mut data: Vec<u8>) -> Self {
        let pad = data.len().next_multiple_of(SECTOR_SIZE);
        data.resize(pad, 0);
        RamDisk { data, reads: 0, writes: 0 }
    }
    /// Load an image file.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        Ok(Self::from_bytes(fs::read(path)?))
    }
    /// Save to an image file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fs::write(path, &self.data)
    }
    fn range(&self, lba: u32, n: usize) -> Result<core::ops::Range<usize>, HostError> {
        let s = lba as usize * SECTOR_SIZE;
        let e = s + n * SECTOR_SIZE;
        if e > self.data.len() {
            return Err(HostError::OutOfRange);
        }
        Ok(s..e)
    }
}

impl BlockDevice for RamDisk {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        let r = self.range(lba, buf.len())?;
        buf.as_flattened_mut().copy_from_slice(&self.data[r]);
        self.reads += buf.len() as u64;
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        let r = self.range(lba, buf.len())?;
        self.data[r].copy_from_slice(buf.as_flattened());
        self.writes += buf.len() as u64;
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        (self.data.len() / SECTOR_SIZE) as u32
    }
}

/// A card with a clock: how long card work holds the CPU at a stretch on
/// the player (REST-1). A transfer inside a synchronous poller
/// ([`crate::SyncPoll`]) spins to its end and adds up; one awaited sleeps
/// while the card is busy, and the firmware's card rests before it
/// (`yoton_bsp::card`), so it ends the stretch. Between two steps the
/// caller rests: [`TimedDisk::rested`].
pub struct TimedDisk<D> {
    /// The card.
    pub inner: D,
    /// What a write command takes (µs).
    pub write_us: u64,
    /// What a read command takes, without its sectors (µs).
    pub read_us: u64,
    /// Every so many commands the card stops for so long (µs), 0: never.
    pub stops: (u32, u64),
    /// Commands so far.
    pub commands: u32,
    /// The stretch so far (µs).
    pub held: u64,
    /// The longest stretch (µs).
    pub longest: u64,
}

impl<D> TimedDisk<D> {
    /// A write command on a card that answers at once (µs).
    pub const FAST_US: u64 = 700;
    /// A write command on the slowest card met (2026-12-30, µs).
    pub const SLOW_US: u64 = 200_000;

    /// `inner` with a clock; a read command takes 0.4 ms.
    #[must_use]
    pub fn new(inner: D, write_us: u64) -> Self {
        TimedDisk { inner, write_us, read_us: 400, stops: (0, 0), commands: 0, held: 0, longest: 0 }
    }

    /// The caller rested: the stretch it ends.
    pub fn rested(&mut self) -> u64 {
        core::mem::take(&mut self.held)
    }

    fn took(&mut self, mut us: u64) {
        self.commands += 1;
        if self.stops.0 > 0 && self.commands.is_multiple_of(self.stops.0) {
            us += self.stops.1;
        }
        if crate::SyncPoll::active() {
            self.held += us;
            self.longest = self.longest.max(self.held);
        } else {
            self.held = 0;
        }
    }
}

impl<D: BlockDevice> BlockDevice for TimedDisk<D> {
    type Error = D::Error;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), D::Error> {
        // As the player's card: its DMA wants words, to any other place each
        // sector is read by itself (`yoton_bsp::card::dma_ok`).
        let whole = buf.as_ptr().addr().is_multiple_of(4);
        let (cmds, sectors) = if whole { (1, buf.len()) } else { (buf.len(), 1) };
        for _ in 0..cmds {
            self.took(self.read_us + 25 * sectors as u64);
        }
        self.inner.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), D::Error> {
        self.took(self.write_us + 25 * buf.len() as u64);
        self.inner.write(lba, buf).await
    }
    fn waited_for(&self) -> bool {
        self.held >= 60_000
    }
    fn sector_count(&self) -> u32 {
        self.inner.sector_count()
    }
}

/// A shared image and what was written since.
#[derive(Clone)]
pub struct CowDisk {
    base: Arc<Vec<u8>>,
    over: BTreeMap<u32, Sector>,
}

impl CowDisk {
    /// Nothing written yet.
    #[must_use]
    pub fn new(base: RamDisk) -> Self {
        CowDisk { base: Arc::new(base.data), over: BTreeMap::new() }
    }
    /// The whole image as it is now.
    #[must_use]
    pub fn image(&self) -> RamDisk {
        let mut d = RamDisk::from_bytes(self.base.to_vec());
        for (lba, s) in &self.over {
            d.data[*lba as usize * SECTOR_SIZE..][..SECTOR_SIZE].copy_from_slice(s);
        }
        d
    }
}

impl BlockDevice for CowDisk {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        for (lba, b) in (lba..).zip(buf) {
            let at = lba as usize * SECTOR_SIZE;
            let base = self.base.get(at..at + SECTOR_SIZE).ok_or(HostError::OutOfRange)?;
            b.copy_from_slice(self.over.get(&lba).map_or(base, |s| s));
        }
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        if lba as usize + buf.len() > self.base.len() / SECTOR_SIZE {
            return Err(HostError::OutOfRange);
        }
        self.over.extend((lba..).zip(buf.iter().copied()));
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        (self.base.len() / SECTOR_SIZE) as u32
    }
}

/// An image file used as a block device.
pub struct FileDisk {
    file: fs::File,
    sectors: u32,
    /// Skip writes of all-zero data over ranges that already read as zero.
    pub elide_zero_writes: bool,
    scratch: Vec<u8>,
}

impl FileDisk {
    /// Open an image file read/write.
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        let len = file.metadata()?.len();
        Ok(FileDisk {
            file,
            sectors: u32::try_from(len / SECTOR_SIZE as u64).unwrap_or(u32::MAX),
            elide_zero_writes: false,
            scratch: Vec::new(),
        })
    }
    fn seek(&mut self, lba: u32, n: usize) -> Result<(), HostError> {
        if u64::from(lba) + n as u64 > u64::from(self.sectors) {
            return Err(HostError::OutOfRange);
        }
        self.file
            .seek(SeekFrom::Start(u64::from(lba) * SECTOR_SIZE as u64))
            .map_err(|e| HostError::Io(e.kind()))?;
        Ok(())
    }
}

impl BlockDevice for FileDisk {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        self.seek(lba, buf.len())?;
        self.file.read_exact(buf.as_flattened_mut()).map_err(|e| HostError::Io(e.kind()))
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        let bytes = buf.as_flattened();
        if self.elide_zero_writes && bytes.iter().all(|&b| b == 0) {
            self.seek(lba, buf.len())?;
            self.scratch.resize(bytes.len(), 0);
            let mut tmp = core::mem::take(&mut self.scratch);
            let r = self.file.read_exact(&mut tmp);
            let zero = r.is_ok() && tmp.iter().all(|&b| b == 0);
            self.scratch = tmp;
            if zero {
                return Ok(());
            }
        }
        self.seek(lba, buf.len())?;
        self.file.write_all(bytes).map_err(|e| HostError::Io(e.kind()))
    }
    async fn sync(&mut self) -> Result<(), HostError> {
        self.file.flush().map_err(|e| HostError::Io(e.kind()))
    }
    fn sector_count(&self) -> u32 {
        self.sectors
    }
}

/// Power-cut simulator.
pub struct FaultyDisk<D> {
    /// The wrapped device (holds the state "on the medium").
    pub inner: D,
    /// Sector writes still accepted; `None` = unlimited.
    pub writes_left: Option<u64>,
    /// Sector writes performed so far.
    pub writes_done: u64,
}

impl<D> FaultyDisk<D> {
    /// Cut the power after `writes` sector writes (`None`: never).
    pub fn new(inner: D, writes: Option<u64>) -> Self {
        FaultyDisk { inner, writes_left: writes, writes_done: 0 }
    }
    /// True once writes are being refused.
    pub fn is_cut(&self) -> bool {
        self.writes_left == Some(0)
    }
}

impl<D: BlockDevice<Error = HostError>> BlockDevice for FaultyDisk<D> {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        self.inner.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        let Some(left) = self.writes_left else {
            self.writes_done += buf.len() as u64;
            return self.inner.write(lba, buf).await;
        };
        let n = (buf.len() as u64).min(left) as usize;
        if n > 0 {
            self.inner.write(lba, &buf[..n]).await?;
        }
        self.writes_done += n as u64;
        self.writes_left = Some(left - n as u64);
        if n < buf.len() {
            return Err(HostError::PowerCut);
        }
        Ok(())
    }
    async fn sync(&mut self) -> Result<(), HostError> {
        if self.is_cut() {
            return Err(HostError::PowerCut);
        }
        self.inner.sync().await
    }
    fn sector_count(&self) -> u32 {
        self.inner.sector_count()
    }
}

/// Walk a whole volume (iteratively, bounded) reading every file; used by
/// the fuzz target and robustness tests. Returns (dirs, files, bytes).
/// Errors are returned, never panics.
pub fn exercise<D: BlockDevice>(
    vol: &mut crate::Volume<'_, D>,
    budget: u32,
) -> Result<(u32, u32, u64), crate::Error<D::Error>> {
    block_on(async {
        let mut stack: Vec<crate::DirCursor> = std::vec![vol.root()];
        let mut e = crate::DirEntry::new();
        let mut buf = std::vec![0u8; 4096];
        let (mut dirs, mut files, mut bytes) = (0u32, 0u32, 0u64);
        let mut steps = 0u32;
        while let Some(mut cur) = stack.pop() {
            dirs += 1;
            while vol.read_dir(&mut cur, &mut e).await? {
                steps += 1;
                if steps > budget {
                    return Ok((dirs, files, bytes));
                }
                let _ = e.name();
                if e.is_dir() {
                    if stack.len() < 16 {
                        stack.push(vol.dir_cursor(&e)?);
                    }
                } else {
                    files += 1;
                    let mut f = vol.open_entry(&e)?;
                    let mut it = vol.extents(&f);
                    let mut n = 0;
                    while vol.next_extent(&mut it).await?.is_some() {
                        n += 1;
                        if n > 64 {
                            break;
                        }
                    }
                    let mut total = 0u64;
                    loop {
                        let k = vol.read(&mut f, &mut buf).await?;
                        if k == 0 || total > 1 << 20 {
                            break;
                        }
                        total += k as u64;
                    }
                    bytes += total;
                    near_as_read(vol, &e, &mut buf).await?;
                    stream_as_read(vol, &e, &mut buf).await?;
                }
            }
        }
        let _ = vol.free_clusters().await?;
        Ok((dirs, files, bytes))
    })
}

/// [`crate::Volume::read_near`] against [`crate::Volume::read`] at a few
/// places of the file `e`, there and back, the known run carried from one
/// handle to the next: the same bytes, and what the run claims is true (a
/// long read that trusts it finds the same). A damaged chain may stop
/// either of them (`read` looks further ahead), never give other bytes.
///
/// # Panics
/// If they differ, or `read_near` never gets there.
pub async fn near_as_read<D: BlockDevice>(
    vol: &mut crate::Volume<'_, D>,
    e: &crate::DirEntry,
    buf: &mut [u8],
) -> Result<(), crate::Error<D::Error>> {
    let mut run = crate::Run::NONE;
    let mut want = std::vec![0u8; buf.len()];
    let size = vol.open_entry(e)?.size();
    if size > 1 << 24 {
        // (A damaged entry: millions of steps along a chain that is a ring.)
        return Ok(());
    }
    for (at, sectors) in
        [(0, 1), (size - size / 8, 1), (size / 2 + 5, 2), (size - size / 9, 3), (size / 3, 1)]
    {
        let mut plain = vol.open_entry(e)?;
        plain.set_position(at);
        let read = vol.read_exact_or_eof(&mut plain, &mut want).await;
        let mut asked = 0u32;
        let got = loop {
            let mut f = vol.open_entry(e)?;
            f.go_on(run);
            f.set_position(at);
            let got = vol.read_near(&mut f, buf, sectors).await;
            run = f.run();
            asked += 1;
            // A step looks at one FAT sector at least, or one link.
            assert!(u64::from(asked) <= size / 512 + 2, "read_near never gets there");
            match got {
                Ok(None) => {}
                Ok(Some(n)) => break Some((n, f)),
                Err(crate::Error::Io(e)) => return Err(crate::Error::Io(e)),
                Err(_) => break None,
            }
        };
        let Some((n, mut f)) = got else {
            assert!(read.is_err(), "read_near refused what read gives");
            run = crate::Run::NONE;
            continue;
        };
        if let Ok(m) = read {
            assert!(n == m && buf[..n] == want[..m], "read_near at {at}: other bytes");
            f.set_position(at);
            let k = vol.read_exact_or_eof(&mut f, buf).await?;
            assert!(k == m && buf[..k] == want[..m], "the run claims too much at {at}");
        }
    }
    Ok(())
}

/// The file `e` read as a stream beside music is ([`crate::Volume::known`],
/// [`crate::Volume::find_on`]) and by [`crate::Volume::read`], up to 1 MiB:
/// the same bytes. (On a damaged chain `read` may refuse earlier: it looks
/// further ahead.)
///
/// # Panics
/// If they differ.
pub async fn stream_as_read<D: BlockDevice>(
    vol: &mut crate::Volume<'_, D>,
    e: &crate::DirEntry,
    buf: &mut [u8],
) -> Result<(), crate::Error<D::Error>> {
    let (mut plain, mut f) = (vol.open_entry(e)?, vol.open_entry(e)?);
    let mut want = std::vec![0u8; buf.len()];
    while f.position() < 1 << 20 {
        let k = vol.read(&mut plain, &mut want).await;
        let mut got = 0;
        while got < buf.len() {
            let mut n = vol.known(&f, buf.len() - got);
            if n < buf.len() - got {
                n = match vol.find_on(&mut f, buf.len() - got).await {
                    Ok(n) => n,
                    Err(e) => {
                        assert!(k.is_err(), "the stream refused what read gives");
                        return Err(e);
                    }
                };
            }
            assert!(n > 0, "no way on");
            match vol.read(&mut f, &mut buf[got..got + n]).await? {
                0 => break,
                m => got += m,
            }
        }
        match k {
            Ok(k) => assert!(k == got && buf[..k] == want[..k], "the stream has other bytes"),
            Err(_) => return Ok(()),
        }
        if got == 0 {
            break;
        }
    }
    Ok(())
}

/// The read-only base of an [`OverlayDisk`]: borrowed, or shared and owned
/// (a simulator that builds its card at run time, e.g. the browser build).
#[derive(Clone, Debug)]
pub enum Base<'a> {
    /// A borrowed image.
    Borrowed(&'a [u8]),
    /// An image owned by everyone holding a clone.
    Shared(std::sync::Arc<[u8]>),
}

impl core::ops::Deref for Base<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Base::Borrowed(b) => b,
            Base::Shared(b) => b,
        }
    }
}

/// A read-only base image plus an in-memory overlay of written sectors.
/// Cheap to create per fuzz run even for large bases.
pub struct OverlayDisk<'a> {
    base: Base<'a>,
    sectors: u32,
    written: std::collections::HashMap<u32, Sector>,
}

impl<'a> OverlayDisk<'a> {
    /// Overlay over `base` (its length is rounded down to whole sectors).
    #[must_use]
    pub fn new(base: &'a [u8]) -> Self {
        Self::over(Base::Borrowed(base))
    }

    /// Overlay over a borrowed or shared base.
    #[must_use]
    pub fn over(base: Base<'a>) -> Self {
        OverlayDisk {
            sectors: u32::try_from(base.len() / SECTOR_SIZE).unwrap_or(u32::MAX),
            base,
            written: std::collections::HashMap::new(),
        }
    }
    fn sector(&self, lba: u32) -> Sector {
        if let Some(s) = self.written.get(&lba) {
            return *s;
        }
        let mut s = [0u8; SECTOR_SIZE];
        let o = lba as usize * SECTOR_SIZE;
        if let Some(src) = self.base.get(o..o + SECTOR_SIZE) {
            s.copy_from_slice(src);
        }
        s
    }
    /// Change one byte of the image.
    pub fn patch(&mut self, offset: usize, value: u8) {
        let Ok(lba) = u32::try_from(offset / SECTOR_SIZE) else {
            return;
        };
        if lba >= self.sectors {
            return;
        }
        let mut s = self.sector(lba);
        s[offset % SECTOR_SIZE] = value;
        self.written.insert(lba, s);
    }
    /// Number of sectors written or patched so far.
    #[must_use]
    pub fn dirty_sectors(&self) -> usize {
        self.written.len()
    }
}

impl BlockDevice for OverlayDisk<'_> {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        if u64::from(lba) + buf.len() as u64 > u64::from(self.sectors) {
            return Err(HostError::OutOfRange);
        }
        for (k, s) in buf.iter_mut().enumerate() {
            *s = self.sector(lba + k as u32);
        }
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        if u64::from(lba) + buf.len() as u64 > u64::from(self.sectors) {
            return Err(HostError::OutOfRange);
        }
        for (k, s) in buf.iter().enumerate() {
            self.written.insert(lba + k as u32, *s);
        }
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        self.sectors
    }
}

/// One fuzz iteration: pick a base image with `data[0]`, apply byte patches
/// (`data[1..]` in 4-byte groups: 24-bit offset into the first 16 MiB, value),
/// mount, walk, optionally mutate (bit 7 of `data[0]`), flush, remount and
/// walk again. Errors are expected; panics and hangs are the bugs.
pub fn fuzz_one(bases: &[&[u8]], data: &[u8]) {
    let Some((&sel, rest)) = data.split_first() else {
        return;
    };
    if bases.is_empty() {
        return;
    }
    let base = bases[usize::from(sel) % bases.len()];
    let mut disk = OverlayDisk::new(base);
    let window = base.len().clamp(1, 1 << 24);
    for p in rest.as_chunks::<4>().0 {
        let off = (usize::from(p[0]) | (usize::from(p[1]) << 8) | (usize::from(p[2]) << 16)) % window;
        disk.patch(off, p[3]);
    }
    let writes = sel & 0x80 != 0;
    let mut cache = [crate::CacheSlot::EMPTY, crate::CacheSlot::EMPTY, crate::CacheSlot::EMPTY];
    let opts = crate::MountOptions { read_only: !writes, ..Default::default() };
    let Ok(mut vol) = block_on(crate::Volume::mount(&mut disk, &mut cache, opts)) else {
        return;
    };
    let _ = exercise(&mut vol, 3000);
    if !writes {
        return;
    }
    let _ = block_on(async {
        let _ = vol.create_dir("/fz").await;
        if let Ok(mut f) = vol.open("/fz/Ünïcødé fuzz name.bin", crate::OpenMode::Create).await {
            let _ = vol.write(&mut f, &[0xA5; 3000]).await;
            let _ = vol.set_len(&mut f, 700).await;
            let _ = vol.close(f).await;
        }
        let _ = vol.rename("/fz/Ünïcødé fuzz name.bin", "/moved.bin").await;
        // A small file saved beside another and put over it, a folder that
        // grows, and the folder under another name.
        if let Ok(mut f) = vol.open("/fz/new.tmp", crate::OpenMode::Truncate).await {
            let _ = vol.write(&mut f, &[0x5A; 1300]).await;
            let _ = vol.close(f).await;
        }
        let _ = vol.rename("/fz/new.tmp", "/moved.bin").await;
        // Saved whole, longer, shorter and in place, with a handle from
        // before; and with a name of the image's own.
        let mut old = vol.open("/moved.bin", crate::OpenMode::ReadWrite).await.ok();
        for n in [1300, 40_000, 300, 299, 0, 700] {
            let _ = vol.save("/moved.bin", &std::vec![n as u8; n]).await;
            if let Some(f) = old.as_mut() {
                let _ = vol.write(f, &[1; 600]).await;
            }
        }
        let mut cur = vol.root();
        let mut e = crate::DirEntry::new();
        for _ in 0..4 {
            if !vol.read_dir(&mut cur, &mut e).await.unwrap_or(false) {
                break;
            }
            let p = std::format!("/{}", e.name());
            let _ = vol.save(&p, &[0x3C; 2000]).await;
        }
        for i in 0..24 {
            let p = std::format!("/fz/{i} of a name that takes several entries.bin");
            if let Ok(f) = vol.open(&p, crate::OpenMode::Create).await {
                let _ = vol.close(f).await;
            }
        }
        let _ = vol.rename("/fz", "/fz, and longer").await;
        let mut cur = vol.root();
        let mut e = crate::DirEntry::new();
        if vol.read_dir(&mut cur, &mut e).await.unwrap_or(false) {
            let mut p = std::string::String::from("/");
            p.push_str(e.name());
            // A name of the image's own, over the new file and away.
            let _ = vol.rename(&p, "/moved.bin").await;
            let _ = vol.rename("/moved.bin", "/Moved.bin").await;
            let _ = vol.remove(&p).await;
            let _ = vol.remove("/Moved.bin").await;
        }
        vol.flush().await
    });
    let mut cache = [crate::CacheSlot::EMPTY, crate::CacheSlot::EMPTY, crate::CacheSlot::EMPTY];
    if let Ok(mut vol) = block_on(crate::Volume::mount(&mut disk, &mut cache, crate::MountOptions::default()))
    {
        let _ = exercise(&mut vol, 3000);
    }
}
