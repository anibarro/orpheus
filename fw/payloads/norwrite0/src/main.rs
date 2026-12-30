//! Boot-ROM payload: write NOR sector 0, the boot record, and nothing else
//! (`orpheus_proto::norwrite` is the contract). A program of its own so
//! that no other code in the repository can reach the sector.
//!
//! Before the erase it checks the arguments, the whole data, the flash chip
//! and that the player would start afterwards: a new stage 1 must have the
//! ROM's checksum and find a stage 2 it starts in the flash. The record's
//! own page is programmed last, so a sector cut short is no boot record and
//! the ROM goes on to USB recovery.

#![no_std]
#![no_main]

use atj2157_hal::nor::{self, Error, sector0};
use orpheus_proto::bootrec::{self, STAGE2_LEN};
use orpheus_proto::hash::crc32_update;
use orpheus_proto::layout::{PAGE, SECTOR, dual};
use orpheus_proto::norwrite::{self as w, ARG_WORDS, Args, Report};
use payload_rom::{feed, leave, report, start};

const P: usize = PAGE as usize;
const S: usize = SECTOR as usize;
const TRIES: u32 = 3;

/// Compare sector 0 with `data`; the CRC of what it holds.
fn compare(data: &[u8; S]) -> Result<(bool, u32), Error> {
    let mut b = [0u8; P];
    let (mut same, mut crc) = (true, 0xFFFF_FFFF);
    for (i, page) in data.chunks_exact(P).enumerate() {
        nor::read((i * P) as u32, &mut b)?;
        same &= b == *page;
        crc = crc32_update(crc, &b);
    }
    Ok((same, crc ^ 0xFFFF_FFFF))
}

fn write(data: &[u8; S], r: &mut Report) -> Result<(), Error> {
    feed();
    sector0::erase()?;
    r.erased += 1;
    let (pages, _) = data.as_chunks::<P>();
    for (i, page) in pages.iter().enumerate().rev() {
        if page.iter().any(|b| *b != 0xFF) {
            sector0::program(i as u32, page)?;
            r.programmed += 1;
        }
    }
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
    if !a.valid0() {
        return w::REFUSED;
    }
    // SAFETY: the data buffer of the contract; `valid0` fixed the length.
    let data = unsafe { &*(w::BUF as *const [u8; S]) };
    if !a.data_ok(data) || !w::sector0_data_ok(a.op, data) {
        return w::BAD_DATA;
    }
    feed();
    nor::init();
    r.jedec = nor::jedec_id();
    if r.jedec != w::JEDEC {
        return w::WRONG_CHIP;
    }
    if a.op == w::OP_WRITE {
        let mut s2 = [0u8; STAGE2_LEN];
        if nor::read(dual::STAGE2, &mut s2).is_err() || !bootrec::stage2_ok(&s2) {
            return w::NO_STAGE2;
        }
    }
    let mut error = w::VERIFY;
    for try_ in 0..=TRIES {
        match compare(data) {
            Ok((true, crc)) => {
                r.crc = crc;
                return w::OK;
            }
            Ok((false, _)) => error = w::VERIFY,
            Err(_) => return w::FAILED,
        }
        if try_ < TRIES && write(data, r).is_err() {
            error = w::FAILED;
        }
    }
    error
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
