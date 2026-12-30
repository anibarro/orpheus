//! The whole flash chip through the boot ROM alone: no `ymon`, no payload
//! of another project, nothing that can erase or program.
//!
//! The ROM loads `fw/payloads/norread` into RAM and jumps to it; the reader
//! copies one piece of the NOR to RAM and re-enters the ROM's USB recovery,
//! so the USB device leaves the bus and returns after every piece
//! (`orpheus_proto::norread`). The caller supplies that wait as `again`.

use anyhow::{Result, bail};
use orpheus_proto::hash::crc32;
use orpheus_proto::layout::NOR_SIZE;
use orpheus_proto::norread::{ARGS, Args, BUF_START, CHUNK, LOAD, OK, REPORT, REPORT_WORDS, Report};

use crate::adfu::{Link, Mode};
use crate::flows::JEDEC;
use crate::transport::{Progress, Transport};

/// The ROM's RAM writes take at most this much.
const STEP: usize = 0x200;
/// Bytes per RAM read command: a size the ROM is known to serve (the
/// monitor's upload is read back through it).
const READ_STEP: usize = 0x1000;
/// Runs of one piece before giving up.
const TRIES: usize = 3;

async fn ram<T: Transport>(d: &mut Link<T>, addr: u32, len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let n = (len - out.len()).min(READ_STEP);
        out.extend_from_slice(&d.read(addr + out.len() as u32, n).await?);
    }
    Ok(out)
}

async fn report<T: Transport>(d: &mut Link<T>) -> Result<Option<Report>> {
    let b = d.read(REPORT, 4 * REPORT_WORDS).await?;
    let mut w = [0u32; REPORT_WORDS];
    for (w, b) in w.iter_mut().zip(b.chunks_exact(4)) {
        *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    Ok(Report::from_words(&w))
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// Read one piece. `again` gives the device back once the ROM answers after
/// the reader ran.
async fn piece<T: Transport>(
    mut d: Link<T>,
    reader: &[u8],
    addr: u32,
    len: u32,
    again: &mut dyn FnMut(Link<T>) -> Result<Link<T>>,
) -> Result<(Link<T>, Vec<u8>, Report)> {
    // The reader is still there from the piece before, unless the ROM or a
    // restart overwrote it: never jump to anything else.
    if ram(&mut d, LOAD, reader.len()).await? != reader {
        d.write_verify(LOAD, reader, STEP).await?;
    }
    let args = Args { addr, len, dst: BUF_START };
    d.write_verify(REPORT, &words(&[0; REPORT_WORDS]), STEP).await?;
    d.write_verify(ARGS, &words(&args.words()), STEP).await?;
    // The device may leave the bus before the status arrives.
    let _ = d.jump(LOAD).await;
    let mut d = again(d)?;
    let Some(r) = report(&mut d).await? else { bail!("the reader did not finish at {addr:#x}") };
    if r.error != OK || (r.addr, r.len) != (addr, len) {
        bail!("the reader could not read the flash at {addr:#x} (code {:#x})", r.error);
    }
    if r.jedec != JEDEC {
        bail!("unexpected flash chip (JEDEC {:06x}, expected {JEDEC:06x}); not a YM03?", r.jedec);
    }
    let data = ram(&mut d, BUF_START, len as usize).await?;
    Ok((d, data, r))
}

/// Read `[addr, addr + len)`. Every piece is checked against the CRC the
/// reader computed on the player, and read again if it differs.
pub async fn read<T: Transport>(
    mut d: Link<T>,
    reader: &[u8],
    addr: u32,
    len: u32,
    again: &mut dyn FnMut(Link<T>) -> Result<Link<T>>,
    progress: Progress<'_>,
) -> Result<(Link<T>, Vec<u8>)> {
    if reader.is_empty() || reader.len() > (ARGS - LOAD) as usize {
        bail!("the reader's image has {} bytes", reader.len());
    }
    if addr > NOR_SIZE || len > NOR_SIZE - addr {
        bail!("{addr:#x}+{len:#x} is not inside the flash");
    }
    match d.mode().await {
        Some(Mode::Rom) => {}
        Some(Mode::Ymon) => bail!("another tool's monitor is running: unplug the player and start again"),
        None => bail!("the player's recovery mode does not answer"),
    }
    let mut out = Vec::with_capacity(len as usize);
    while out.len() < len as usize {
        let at = addr + out.len() as u32;
        let n = (len - out.len() as u32).min(CHUNK);
        let mut tries = 0;
        let data = loop {
            let (link, data, r) = piece(d, reader, at, n, again).await?;
            d = link;
            if crc32(&data) == r.crc {
                break data;
            }
            tries += 1;
            if tries == TRIES {
                bail!("the data read at {at:#x} arrived damaged {TRIES} times; check the cable");
            }
        };
        out.extend_from_slice(&data);
        progress("read", out.len() as u64, u64::from(len));
    }
    Ok((d, out))
}

/// The whole chip, read twice from the NOR; refused unless both agree.
pub async fn backup<T: Transport>(
    d: Link<T>,
    reader: &[u8],
    again: &mut dyn FnMut(Link<T>) -> Result<Link<T>>,
    progress: Progress<'_>,
) -> Result<(Link<T>, Vec<u8>)> {
    let all = u64::from(NOR_SIZE);
    let (d, first) =
        read(d, reader, 0, NOR_SIZE, again, &mut |_, n, _| progress("first read", n, 2 * all)).await?;
    let (d, second) =
        read(d, reader, 0, NOR_SIZE, again, &mut |_, n, _| progress("second read", all + n, 2 * all)).await?;
    if let Some(i) = first.iter().zip(&second).position(|(a, b)| a != b) {
        bail!("the two reads of the flash differ at {i:#x}: no backup was made; try again");
    }
    if first.iter().all(|b| *b == first[0]) {
        bail!("the flash reads as {:#04x} everywhere: that is no backup", first[0]);
    }
    Ok((d, first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockPlayer};
    use crate::transport::{block_on, quiet};

    fn stock() -> (MockPlayer, Vec<u8>) {
        (MockPlayer::stock(4), mock::payload(mock::TAG_NORREAD))
    }

    #[test]
    fn whole_chip_through_the_rom_only() {
        let (m, reader) = stock();
        let want = m.chip();
        let mut returns = 0;
        let mut again = |d| {
            returns += 1;
            Ok(d)
        };
        let (d, got) = block_on(backup(Link::new(m), &reader, &mut again, &mut quiet)).unwrap();
        assert_eq!(got, want);
        assert_eq!(d.t.chip(), want, "nothing written");
        assert_eq!((d.t.violations, d.t.calls, d.t.ymon), (0, 0, false));
        assert_eq!(returns, 2 * NOR_SIZE.div_ceil(CHUNK));
    }

    #[test]
    fn a_differing_second_read_is_no_backup() {
        let (m, reader) = stock();
        let mut n = 0;
        let mut again = |mut d: Link<MockPlayer>| {
            n += 1;
            if n == NOR_SIZE.div_ceil(CHUNK) {
                d.t.nor.data[0x12_3456] ^= 1;
            }
            Ok(d)
        };
        let e = block_on(backup(Link::new(m), &reader, &mut again, &mut quiet)).err().unwrap();
        assert!(e.to_string().contains("differ at 0x123456"), "{e}");
    }

    #[test]
    fn a_damaged_transfer_is_read_again_and_a_dead_reader_reported() {
        let (mut m, reader) = stock();
        let want = m.chip()[..0x100].to_vec();
        m.flaky_read = true;
        let (d, got) = block_on(read(Link::new(m), &reader, 0, 0x100, &mut Ok, &mut quiet)).unwrap();
        assert_eq!(got, want);
        let e = block_on(read(d, b"something else", 0, 0x100, &mut Ok, &mut quiet)).err().unwrap();
        assert!(e.to_string().contains("did not finish"), "{e}");
    }
}
