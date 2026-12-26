//! The run's files: `/.orpheus/meas/plan.bin` and, for run 12, the folder
//! `/.orpheus/meas/run-12/` with `log.csv`. Everything written goes there:
//! each write narrows the volume's write guard to [`DIR`] first.

use orpheus_fs::{BlockDevice, OpenMode, Volume};
use orpheus_power::drain::Writer;

use crate::plan::{MAX_FILE, Plan, Refused};

/// The folder of all of it.
pub const DIR: &str = "/.orpheus/meas";
/// The guard outside our writes (`audio::mount`).
const OUTSIDE: &str = "/.orpheus";
/// Longest path made here.
pub const PATH_MAX: usize = 48;

/// A path made of a few pieces.
#[derive(Clone, Copy, Debug)]
pub struct Path {
    b: [u8; PATH_MAX],
    n: usize,
}

impl Path {
    fn of(parts: &[&[u8]], number: u16, tail: &[u8]) -> Path {
        let mut b = [0; PATH_MAX];
        let mut w = Writer::new(&mut b);
        for p in parts {
            w.s(p);
        }
        let n = w.u(u32::from(number)).s(tail).len();
        Path { b, n }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.b.get(..self.n).unwrap_or(&[])).unwrap_or("")
    }

    /// The run's folder.
    #[must_use]
    pub fn run(run: u16) -> Path {
        Path::of(&[DIR.as_bytes(), b"/run-"], run, b"")
    }

    #[must_use]
    pub fn log(run: u16) -> Path {
        Path::of(&[DIR.as_bytes(), b"/run-"], run, b"/log.csv")
    }

    #[must_use]
    pub fn plan() -> &'static str {
        "/.orpheus/meas/plan.bin"
    }

    /// Step `i`'s marker (written by the host beside the plan).
    #[must_use]
    pub fn marker(i: u8) -> Path {
        Path::of(&[DIR.as_bytes(), b"/m"], u16::from(i), b".wav")
    }
}

/// Why a plan on the card cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// The card failed, or has no plan file.
    Card,
    Plan(Refused),
    /// The run's folder has a log: a finished run is not written over.
    Exists,
}

/// Read and check the plan into `buf` ([`MAX_FILE`] and one byte).
///
/// # Errors
/// No file, or not a plan.
pub async fn plan<'b, D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    buf: &'b mut [u8],
) -> Result<Plan<'b>, Unusable> {
    let mut f = vol.open(Path::plan(), OpenMode::Read).await.map_err(|_| Unusable::Card)?;
    if f.size() > MAX_FILE as u64 {
        return Err(Unusable::Plan(Refused::Length));
    }
    let n = (f.size() as usize).min(buf.len());
    let got = vol.read_exact_or_eof(&mut f, &mut buf[..n]).await;
    let _ = vol.close(f).await;
    let got = got.map_err(|_| Unusable::Card)?;
    Plan::parse(buf.get(..got).unwrap_or(&[])).map_err(Unusable::Plan)
}

/// The run's folder, empty of a log.
///
/// # Errors
/// There is a log in it, or the card failed.
pub async fn prepare<D: BlockDevice>(vol: &mut Volume<'_, D>, run: u16) -> Result<(), Unusable> {
    if let Ok(f) = vol.open(Path::log(run).as_str(), OpenMode::Read).await {
        let _ = vol.close(f).await;
        return Err(Unusable::Exists);
    }
    // One that is there is not an error; the folder itself is asked last.
    let _ = vol.create_dir(OUTSIDE).await;
    let _ = vol.create_dir(DIR).await;
    let _ = vol.create_dir(Path::run(run).as_str()).await;
    vol.open_dir(Path::run(run).as_str()).await.map(|_| ()).map_err(|_| Unusable::Card)
}

/// Append to the run's log and put it on the medium. False: the card is
/// full or gone (part of it may be there).
pub async fn append<D: BlockDevice>(vol: &mut Volume<'_, D>, run: u16, data: &[u8]) -> bool {
    vol.set_write_prefix(Some(DIR));
    let ok = match vol.open(Path::log(run).as_str(), OpenMode::Create).await {
        Ok(mut f) => {
            f.set_position(f.size());
            let wrote = vol.write(&mut f, data).await.is_ok();
            vol.close(f).await.is_ok() && wrote && vol.flush().await.is_ok()
        }
        Err(_) => false,
    };
    vol.set_write_prefix(Some(OUTSIDE));
    ok
}

/// A piece of run `run`'s log from `at` into `out`: the file's size and the
/// bytes read. `None`: no such file.
pub async fn read_log<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    run: u16,
    at: u64,
    out: &mut [u8],
) -> Option<(u64, usize)> {
    let mut f = vol.open(Path::log(run).as_str(), OpenMode::Read).await.ok()?;
    f.set_position(at.min(f.size()));
    let size = f.size();
    let n = vol.read_exact_or_eof(&mut f, out).await.ok();
    let _ = vol.close(f).await;
    Some((size, n?))
}
