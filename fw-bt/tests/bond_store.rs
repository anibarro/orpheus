use ats2851_prototype::classic::native::bond_store::{self, BODY_LEN, Bank, Error};
use ats2851_prototype::classic::native::{BOND_IMAGE_LEN, Native};
use ats2851_prototype::classic::security::LinkKey;
use ats2851_prototype::classic::transport::{Radio, Request, RtpSeed};
use orpheus_bt::Addr;
use orpheus_proto::hash::crc32;

#[path = "support/bond_flash.rs"]
mod bond_flash;
use bond_flash::{BANK_BYTES, Fault, Model};

const HEADSET: Addr = Addr([1, 2, 3, 4, 5, 6]);
const SPEAKER: Addr = Addr([6, 5, 4, 3, 2, 1]);

fn radio() -> Native {
    Native::new(48, RtpSeed { sequence: 7, timestamp: 100, ssrc: 5 }).unwrap()
}

fn image(radio: &Native) -> [u8; BOND_IMAGE_LEN] {
    let mut bytes = [0; BOND_IMAGE_LEN];
    radio.save_bonds(&mut bytes);
    bytes
}

fn saved_pair() -> (Model, Native) {
    let mut flash = Model::new();
    let mut live = radio();
    live.load_bond(HEADSET, b"Headset", LinkKey::new([1; 16], 4).unwrap());
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    live.load_bond(SPEAKER, b"Speaker", LinkKey::new([2; 16], 8).unwrap());
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    (flash, live)
}

#[test]
fn cuts_at_every_commit_byte_preserve_the_previous_table() {
    let (baseline, previous) = saved_pair();
    let expected = image(&previous);
    let forgotten = radio();

    // Each erase byte, each body byte and each marker byte. The target bank
    // already holds an older committed record when the test starts.
    for cut in 0..2 * BANK_BYTES {
        let mut flash = baseline.clone();
        flash.cut_after = Some(cut);
        assert_eq!(
            bond_store::save(&mut flash, &forgotten),
            Err(Error::Flash(Fault::PowerLoss)),
            "cut {cut}"
        );
        let mut rebooted = radio();
        assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true), "cut {cut}");
        assert!(image(&rebooted) == expected, "cut {cut}");
        assert!(flash.banks[Bank::B as usize] == baseline.banks[Bank::B as usize]);
    }
}

#[test]
fn readback_rejects_short_operations_reported_as_successful() {
    let (baseline, previous) = saved_pair();
    let expected = image(&previous);
    for cut in [0, BANK_BYTES + 10, 2 * BANK_BYTES - 1] {
        let mut flash = baseline.clone();
        flash.cut_after = Some(cut);
        flash.report_success_after_cut = true;
        assert_eq!(bond_store::save(&mut flash, &radio()), Err(Error::Verify));
        assert_eq!(flash.bytes_written, baseline.bytes_written + cut);
        let mut rebooted = radio();
        assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
        assert!(image(&rebooted) == expected);
    }
}

#[test]
fn committed_forget_survives_reset_and_a_retry_does_not_erase() {
    let (mut flash, mut forgotten) = saved_pair();
    forgotten.request(Request::Forget(None)).unwrap();
    assert!(forgotten.bonds_pending());
    // Simulate loss immediately after the final byte reached flash, before
    // save could report success to its caller.
    flash.cut_after = Some(2 * BANK_BYTES);
    assert_eq!(bond_store::save(&mut flash, &forgotten), Err(Error::Flash(Fault::PowerLoss)));
    assert!(forgotten.bonds_pending());

    let mut rebooted = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(!rebooted.bonds_pending());
    assert!(rebooted.bond_key(HEADSET).is_none());
    assert!(rebooted.bond_key(SPEAKER).is_none());
    let written = flash.bytes_written;
    flash.cut_after = None;
    assert_eq!(bond_store::save(&mut flash, &forgotten), Ok(false));
    assert!(!forgotten.bonds_pending());
    assert_eq!(flash.bytes_written, written);
}

/// 2026-11-30. The foreground needs to recognize bond changes without a
/// flash read and avoid asking for a save on an unchanged reconnection.
#[test]
fn regress_bond_pending_skips_unchanged_records_and_absent_forget() {
    let mut flash = Model::new();
    let mut live = radio();
    let key = LinkKey::new([1; 16], 4).unwrap();
    assert!(!live.bonds_pending());
    live.load_bond(HEADSET, b"Headset", key);
    assert!(live.bonds_pending());
    assert_eq!(bond_store::restore(&mut flash, &mut live), Ok(false));
    assert!(live.bonds_pending());
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    live.load_bond(HEADSET, b"Headset", key);
    live.request(Request::Forget(Some(SPEAKER))).unwrap();
    assert!(!live.bonds_pending());

    live.load_bond(SPEAKER, b"Speaker", key);
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    live.load_bond(HEADSET, b"Headset", key);
    assert!(live.bonds_pending());
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    live.load_bond(HEADSET, b"Renamed", key);
    assert!(live.bonds_pending());
    live.request(Request::Forget(Some(HEADSET))).unwrap();
    assert_eq!(live.bond(0).unwrap().addr, SPEAKER);
    assert!(live.bond(1).is_none());
}

#[test]
fn torn_first_save_has_no_committed_image_and_retries() {
    let mut flash = Model::new();
    let mut live = radio();
    live.load_bond(HEADSET, b"Headset", LinkKey::new([3; 16], 5).unwrap());
    flash.cut_after = Some(2 * BANK_BYTES - 1);
    assert_eq!(bond_store::save(&mut flash, &live), Err(Error::Flash(Fault::PowerLoss)));
    let mut rebooted = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(false));
    assert!(rebooted.bond_key(HEADSET).is_none());
    flash.cut_after = None;
    assert_eq!(bond_store::save(&mut flash, &live), Ok(true));
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(image(&rebooted) == image(&live));
}

fn write_generation(flash: &mut Model, bank: Bank, generation: u32) {
    let body = &mut flash.banks[bank as usize][..BODY_LEN];
    body[4..8].copy_from_slice(&generation.to_le_bytes());
    let (bytes, checksum) = body.split_last_chunk_mut::<4>().unwrap();
    *checksum = crc32(bytes).to_le_bytes();
}

#[test]
fn generation_wrap_keeps_order_and_conflicts_do_not_erase() {
    let (mut flash, latest) = saved_pair();
    write_generation(&mut flash, Bank::A, u32::MAX - 1);
    write_generation(&mut flash, Bank::B, u32::MAX);
    let mut rebooted = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(image(&rebooted) == image(&latest));
    let forgotten = radio();
    assert_eq!(bond_store::save(&mut flash, &forgotten), Ok(true));
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(image(&rebooted) == image(&forgotten));

    write_generation(&mut flash, Bank::B, 9);
    let written = flash.bytes_written;
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Err(Error::Generations));
    assert_eq!(bond_store::save(&mut flash, &latest), Err(Error::Generations));
    assert_eq!(flash.bytes_written, written);
}

#[test]
fn damaged_generation_cannot_select_an_invalid_record() {
    let (mut flash, _) = saved_pair();
    flash.banks[Bank::B as usize][4] ^= 0x80;
    let mut rebooted = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(rebooted.bond_key(HEADSET).is_some());
    assert!(rebooted.bond_key(SPEAKER).is_none());
}

#[test]
fn valid_checksums_cannot_make_an_invalid_bond_table_current() {
    let (mut flash, latest) = saved_pair();
    let image_end = BODY_LEN - 4;
    let table = &mut flash.banks[Bank::B as usize][image_end - BOND_IMAGE_LEN..image_end];
    table[11] = 3; // This image format accepts only SSP combination key kinds.
    let (body, checksum) = table.split_last_chunk_mut::<4>().unwrap();
    *checksum = crc32(body).to_le_bytes();
    write_generation(&mut flash, Bank::B, 1);

    let mut rebooted = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(rebooted.bond_key(HEADSET).is_some());
    assert!(rebooted.bond_key(SPEAKER).is_none());
    assert_eq!(bond_store::save(&mut flash, &latest), Ok(true));
    assert_eq!(bond_store::restore(&mut flash, &mut rebooted), Ok(true));
    assert!(image(&rebooted) == image(&latest));
}

#[test]
fn writes_and_reads_the_existing_journal_format() {
    let mut record = [0; BANK_BYTES];
    let prefix = b"YBJ1\0\0\0\0YB01\x01\x01\x02\x03\x04\x05\x06\x04";
    record[..prefix.len()].copy_from_slice(prefix);
    record[20..36].fill(1);
    record[36..44].copy_from_slice(b"\x07Headset");
    record[BANK_BYTES - 12..].copy_from_slice(b"\xa4\x72\x03\x6e\x66\x66\xa6\x32YCOM");

    let mut flash = Model::new();
    flash.banks[Bank::A as usize] = record;
    let mut restored = radio();
    assert_eq!(bond_store::restore(&mut flash, &mut restored), Ok(true));
    assert_eq!(restored.bond(0).unwrap().name, b"Headset");
    assert!(restored.bond_key(HEADSET) == LinkKey::new([1; 16], 4));

    let mut flash = Model::new();
    assert_eq!(bond_store::save(&mut flash, &restored), Ok(true));
    assert_eq!(flash.banks[Bank::A as usize], record);
}
