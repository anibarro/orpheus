//! `xtask dev ram`: load a resident-only image at 0x100000 through ymon and
//! start it; in test mode, collect the results after its reboot (07 §5.3).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use orpheus_host::bot;
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};
use orpheus_proto::hash::fnv1a;
use orpheus_proto::mailbox::{self, FLAG_RETURN_ADFU, Mailbox};
use orpheus_proto::mem::{IMAGE_BASE, RAM_IMAGE_MAX};
use orpheus_proto::{fault, result};

use super::{hil, to_ymon};
use crate::args::{Args, num};
use crate::util::log;

pub fn cmd(args: &mut Args) -> Result<String> {
    let test = args.value("test");
    let wait = args.value("wait").map(|s| num(&s)).transpose()?.unwrap_or(60);
    let debug = args.flag("debug");
    let no_wait = args.flag("no-wait");
    let mut targs = Vec::new();
    while let Some(a) = args.value("arg") {
        targs.push(num(&a)?);
    }
    let img = args.positional("IMAGE.bin or bring-up name")?;
    let (path, elf) = if img.ends_with(".bin") {
        (PathBuf::from(&img), None)
    } else {
        let b = crate::build::build_bringup(&img, !debug)?;
        (b.bin, Some(b.elf))
    };
    let blob = std::fs::read(&path)?;
    if blob.len() > RAM_IMAGE_MAX as usize {
        bail!(
            "{} is {} bytes; RAM images must end below ymon ({RAM_IMAGE_MAX} bytes)",
            path.display(),
            blob.len()
        );
    }
    let expect = args.value("expect-fault").map(|s| num(&s)).transpose()?;
    let name = test.clone().unwrap_or_else(|| img.clone());
    if no_wait {
        // Arm the test mailbox (the image's safety window) but return at once.
        let mut d = super::to_ymon()?;
        d.write(result::BASE, &[0u8; result::SIZE])?;
        d.write(fault::BASE, &[0u8; fault::SIZE])?;
        let t = test.as_deref().unwrap_or("live");
        d.write(mailbox::BASE, &Mailbox::test(fnv1a(t.as_bytes()), FLAG_RETURN_ADFU, &targs).to_bytes())?;
        d.write_verify(IMAGE_BASE, &blob, 0x1000)?;
        d.jump(IMAGE_BASE)?;
        return Ok("started (test mailbox armed, not waiting)".into());
    }
    run_image(
        &blob,
        test.as_deref().map(|t| (t, targs.as_slice())),
        Duration::from_secs(u64::from(wait)),
        elf,
        &name,
        expect,
    )
}

/// `--expect-fault ADDR`: the test must end in a MemManage whose record
/// names this address (`FaultRecord::mem_address`).
fn expected_fault(f: Option<&fault::FaultRecord>, addr: u32) -> Result<String> {
    match f {
        None => bail!("no fault record; expected a MemManage at {addr:#010x}"),
        Some(f) if f.mem_address() == Some(addr) => Ok(format!("the expected MemManage at {addr:#010x}")),
        Some(f) => bail!(
            "expected a MemManage at {addr:#010x}, the record has kind {:?}, pc {:#010x}, cfsr {:#x}, mmfar {:#010x}",
            f.kind(),
            f.pc,
            f.cfsr,
            f.mmfar
        ),
    }
}

pub fn run_image(
    blob: &[u8],
    test: Option<(&str, &[u32])>,
    wait: Duration,
    elf: Option<PathBuf>,
    name: &str,
    expect_fault: Option<u32>,
) -> Result<String> {
    let mut d = to_ymon()?;
    // Fresh persistent area: stale results must not pass a new run.
    d.write(result::BASE, &[0u8; result::SIZE])?;
    d.write(fault::BASE, &[0u8; fault::SIZE])?;
    let mb = match test {
        Some((t, a)) => Mailbox::test(fnv1a(t.as_bytes()), FLAG_RETURN_ADFU, a),
        None => Mailbox::default(),
    };
    d.write(mailbox::BASE, &mb.to_bytes())?;
    d.write_verify(IMAGE_BASE, blob, 0x1000)?;
    log(&format!("loaded {} bytes at {IMAGE_BASE:#x}; starting", blob.len()));
    d.jump(IMAGE_BASE)?;
    d.close();
    let Some((tname, _)) = test else {
        return Ok("started".into());
    };
    let t0 = Instant::now();
    if !bot::wait_gone(ADFU_VID, ADFU_PID, wait) {
        bail!("test `{tname}` did not reboot within {wait:?} (device still in ADFU/ymon: image hung?)");
    }
    log(&format!("device left the bus after {:.1} s; waiting for ADFU", t0.elapsed().as_secs_f32()));
    let mut d = to_ymon()?;
    log(&format!("back in ADFU after {:.1} s", t0.elapsed().as_secs_f32()));
    if let Some(addr) = expect_fault {
        // The report is printed either way; the record decides.
        let _ = hil::collect(&mut d, name, elf.as_deref());
        let (_, f, _) = super::read_persistent(&mut d)?;
        return expected_fault(f.as_ref(), addr);
    }
    hil::collect(&mut d, name, elf.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_proto::fault::{FaultRecord, Kind};

    #[test]
    fn the_record_must_name_the_expected_address() {
        let f = FaultRecord {
            kind: Kind::MemManage as u32,
            pc: 0x0010_0846,
            cfsr: 0x82,
            mmfar: 0x0040_0000,
            ..Default::default()
        };
        assert!(expected_fault(Some(&f), 0x0040_0000).is_ok());
        assert!(expected_fault(Some(&f), 0x0010_0846).is_err());
        // The record as it was before 2026-12-25 (`cfsr` lost).
        let old = FaultRecord { cfsr: 0, mmfar: 0xE000_ED34, ..f };
        assert!(expected_fault(Some(&old), 0x0040_0000).is_err());
        assert!(expected_fault(None, 0).is_err());
    }
}
