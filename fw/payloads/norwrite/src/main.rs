//! Boot-ROM payload: write up to 64 KiB of the NOR, then go back to the
//! ROM's USB recovery (`orpheus_proto::norwrite` is the contract).
//!
//! Nothing is erased before the arguments and the whole data have been
//! checked in RAM and the flash chip identified. The range is the HAL's
//! full layout: never sector 0, never the vendor data at `0x7E0000`.

#![no_std]
#![no_main]

use atj2157_hal::nor::{self, Error};
use orpheus_proto::hash::crc32_update;
use orpheus_proto::layout::{PAGE, SECTOR};
use orpheus_proto::norwrite::{self as w, ARG_WORDS, Args, Report};
use payload_rom::{feed, leave, report, start};

const P: usize = PAGE as usize;
const S: usize = SECTOR as usize;

fn code(e: Error) -> u32 {
    match e {
        Error::Verify => w::VERIFY,
        Error::Refused => w::REFUSED,
        Error::Timeout | Error::Read(_) => w::FAILED,
    }
}

/// Whether the flash at `at` holds `want` (a short run of bytes at a time).
fn holds(at: u32, len: usize, want: impl Fn(usize) -> u8) -> Result<bool, Error> {
    let mut b = [0u8; P];
    for o in (0..len).step_by(P) {
        let n = P.min(len - o);
        nor::read(at + o as u32, &mut b[..n])?;
        if b[..n].iter().enumerate().any(|(i, x)| *x != want(o + i)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Make the sector at `at` erased.
fn blank(at: u32, r: &mut Report) -> Result<(), Error> {
    if !holds(at, S, |_| 0xFF)? {
        nor::erase_sector(at)?;
        r.erased += 1;
        if !holds(at, S, |_| 0xFF)? {
            return Err(Error::Verify);
        }
    }
    Ok(())
}

fn work(a: &Args, data: &[u8], r: &mut Report) -> Result<(), Error> {
    match a.op {
        w::OP_WRITE => {
            for (i, sector) in data.chunks_exact(S).enumerate() {
                feed();
                let at = a.addr + (i * S) as u32;
                if holds(at, S, |i| sector[i])? {
                    continue;
                }
                blank(at, r)?;
                for (i, page) in sector.chunks_exact(P).enumerate() {
                    if page.iter().any(|b| *b != 0xFF) {
                        nor::program_page(at + (i * P) as u32, page)?;
                        r.programmed += 1;
                    }
                }
                if !holds(at, S, |i| sector[i])? {
                    return Err(Error::Verify);
                }
            }
        }
        w::OP_ERASE => {
            for at in (a.addr..a.addr + a.len).step_by(S) {
                feed();
                blank(at, r)?;
            }
        }
        _ => {
            let mut cur = [0u8; P];
            let cur = &mut cur[..data.len()];
            nor::read(a.addr, cur)?;
            // Only an erase could set a bit.
            if cur.iter().zip(data).any(|(c, n)| n & !c != 0) {
                return Err(Error::Refused);
            }
            if cur != data {
                nor::program_page(a.addr, data)?;
                r.programmed += 1;
            }
            if !holds(a.addr, data.len(), |i| data[i])? {
                return Err(Error::Verify);
            }
        }
    }
    // What the flash holds now, for the host's own comparison.
    let mut crc = 0xFFFF_FFFF;
    let mut b = [0u8; P];
    for o in (0..a.len).step_by(P) {
        if o % SECTOR == 0 {
            feed();
        }
        let n = P.min((a.len - o) as usize);
        nor::read(a.addr + o, &mut b[..n])?;
        crc = crc32_update(crc, &b[..n]);
    }
    r.crc = crc ^ 0xFFFF_FFFF;
    Ok(())
}

fn run(r: &mut Report) -> u32 {
    let args = w::ARGS as *mut u32;
    let mut words = [0u32; ARG_WORDS];
    for (i, x) in words.iter_mut().enumerate() {
        // SAFETY: the argument block the host filled.
        *x = unsafe { args.add(i).read_volatile() };
    }
    // SAFETY: as above; a second jump finds nothing to do.
    unsafe { args.write_volatile(0) };
    let Some(a) = Args::from_words(&words) else { return w::REFUSED };
    (r.addr, r.len) = (a.addr, a.len);
    if !a.valid() {
        return w::REFUSED;
    }
    // SAFETY: `valid` keeps the length inside the buffer area, which
    // nothing else uses while the payload runs.
    let data = unsafe { core::slice::from_raw_parts(w::BUF as *const u8, a.len as usize) };
    if a.op != w::OP_ERASE && !a.data_ok(data) {
        return w::BAD_DATA;
    }
    feed();
    nor::init();
    r.jedec = nor::jedec_id();
    if r.jedec != w::JEDEC {
        return w::WRONG_CHIP;
    }
    nor::allow_full_layout();
    work(&a, data, r).map_or_else(code, |()| w::OK)
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".entry")]
pub extern "C" fn payload_entry() -> ! {
    start();
    let mut r = Report { error: w::REFUSED, addr: 0, len: 0, jedec: 0, crc: 0, erased: 0, programmed: 0 };
    r.error = run(&mut r);
    // SAFETY: the report block of the contract.
    unsafe { report(w::REPORT, &r.words()) };
    leave()
}
