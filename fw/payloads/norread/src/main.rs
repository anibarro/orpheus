//! Boot-ROM payload: copy a piece of the NOR to RAM, then go back to the
//! ROM's USB recovery (`orpheus_proto::norread` is the contract).
//!
//! It is what makes a backup possible with nothing but this repository's
//! code: the ROM reads RAM but not the NOR, and the `ymon` monitor belongs
//! to another project. There is no erase or program call here.

#![no_std]
#![no_main]

use atj2157_hal::nor;
use orpheus_proto::norread::{self, Args, Report};
use payload_rom::{feed, leave, report, start};

const ARGS: *const u32 = norread::ARGS as *const u32;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".entry")]
pub extern "C" fn payload_entry() -> ! {
    let ipsr = start();
    // SAFETY: the argument block the host filled.
    let a = unsafe {
        Args {
            addr: ARGS.read_volatile(),
            len: ARGS.add(1).read_volatile(),
            dst: ARGS.add(2).read_volatile(),
        }
    };
    let mut r =
        Report { error: norread::REFUSED, addr: a.addr, len: a.len, jedec: 0, crc: 0, ipsr, status: 0 };
    if a.valid() {
        // SAFETY: `valid` keeps it inside the buffer area, which nothing
        // else uses while the payload runs.
        let buf = unsafe { core::slice::from_raw_parts_mut(a.dst as *mut u8, a.len as usize) };
        nor::init();
        r.jedec = nor::jedec_id();
        r.status = u32::from(nor::status()) | u32::from(nor::status2()) << 8;
        r.error = norread::OK;
        let mut at = a.addr;
        for piece in buf.chunks_mut(0x1000) {
            feed();
            if nor::read(at, piece).is_err() {
                r.error = norread::READ_FAILED;
                break;
            }
            at += piece.len() as u32;
        }
        feed();
        r.crc = orpheus_proto::hash::crc32(buf);
        feed();
    }
    // SAFETY: the report block of the contract.
    unsafe { report(norread::REPORT, &r.words()) };
    leave()
}
