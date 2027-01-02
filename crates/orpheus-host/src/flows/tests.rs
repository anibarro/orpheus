//! Every flow against the simulated player ([`crate::mock`]).

use orpheus_proto::devchan::{REBOOT_ADFU, REBOOT_NORMAL};
use orpheus_proto::layout::{NOR_SIZE, SECTOR, STAGE2_MAGIC, full};
use orpheus_update::sim::{image, ofw_header};

use super::*;
use crate::devchan::Link as DevLink;
use crate::mock::{self, MockPlayer, Mode};
use crate::transport::block_on;

struct Blobs {
    ymon: Vec<u8>,
    nordump: Vec<u8>,
    norprog: Vec<u8>,
    norprog0: Vec<u8>,
}

fn blobs() -> Blobs {
    Blobs {
        ymon: mock::payload(mock::TAG_YMON),
        nordump: mock::payload(mock::TAG_NORDUMP),
        norprog: mock::payload(mock::TAG_NORPROG),
        norprog0: mock::payload(mock::TAG_NORPROG0),
    }
}

fn payloads(b: &Blobs) -> Payloads<'_> {
    Payloads::Ymon { ymon: &b.ymon, nordump: &b.nordump, norprog: &b.norprog, norprog0: Some(&b.norprog0) }
}

fn release_files() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let fw = image(7, 0x3000, 2);
    (fw, mock::stage2(), mock::stage1())
}

fn ofw_file(img: &[u8], version: &str) -> Vec<u8> {
    let mut f = ofw_header(img, version, "Fixes").to_vec();
    f.extend_from_slice(img);
    f
}

fn noop(_: &str, _: u64, _: u64) {}

#[test]
fn backup_reads_twice_and_catches_a_bad_read() {
    let b = blobs();
    let p = payloads(&b);
    let m = MockPlayer::stock(3);
    let want = m.chip();
    let mut d = Link::new(m);
    let got = block_on(backup(&mut d, &p, &mut noop)).unwrap();
    assert_eq!(got, want);
    assert_eq!(classify(&got), ChipKind::Stock);
    d.t.flaky_read = true;
    let e = block_on(backup(&mut d, &p, &mut noop)).unwrap_err();
    assert!(e.to_string().contains("differ"), "{e}");
}

fn installed() -> (MockPlayer, Vec<u8>, Vec<u8>) {
    let b = blobs();
    let p = payloads(&b);
    let (fw, s2, s1) = release_files();
    let mut d = Link::new(MockPlayer::stock(5));
    let bk = block_on(backup(&mut d, &p, &mut noop)).unwrap();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    (d.t, bk, fw)
}

/// BOOT-1, 2026-12-30: `install-stage2` programmed its sector from the
/// bottom up, the magic in the first page of stage 2. A reset before the last
/// page left a stage 2 that the companion's stage 1 starts (it checks the
/// magic only), without the code behind it: a player that hangs at every
/// start, and no way into recovery.
#[test]
fn regress_a_cut_while_stage2_is_replaced_never_leaves_a_half_that_starts() {
    let (b, at) = (blobs(), dual::STAGE2 as usize);
    let p = payloads(&b);
    let mut old = orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes().to_vec();
    old.resize(1000, 0x24);
    let old = bootrec::seal_stage2(&old).unwrap().to_vec();
    let new = mock::stage2();
    let run = |cut: Option<usize>, seed: u8| {
        let mut m = MockPlayer::stock(seed);
        m.nor.data[at..at + 0x400].copy_from_slice(&old);
        m.nor.data[STAGE2_SECTOR as usize..at].fill(0x21);
        let before = m.chip();
        let mut sector = before[STAGE2_SECTOR as usize..][..SECTOR as usize].to_vec();
        sector[0x400..0x800].copy_from_slice(&new);
        m.nor.ops = 0;
        m.nor.cut_after = cut;
        let mut d = Link::new(m);
        let r = block_on(write_stage2(&mut d, &p, &sector));
        assert_eq!(r.is_ok(), cut.is_none(), "{cut:?}");
        let now = d.t.chip();
        let (s, e) = (STAGE2_SECTOR as usize, (STAGE2_SECTOR + SECTOR) as usize);
        assert!(now[..s] == before[..s] && now[e..] == before[e..] && d.t.violations == 0);
        let two = &now[at..at + 0x400];
        let magic = two[..4] == orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes();
        assert!(!magic || two == old || two == new, "cut {cut:?}: a half with the magic");
        if cut.is_some() {
            // The same command finishes it.
            d.t.nor.power_on();
            d.t.ymon = false;
            block_on(write_stage2(&mut d, &p, &sector)).unwrap();
        }
        assert!(d.t.chip()[s..e] == sector[..]);
        d.t.nor.ops
    };
    let ops = run(None, 3);
    assert!(ops > 5, "{ops}");
    for cut in 0..ops {
        for seed in 1..4 {
            run(Some(cut), seed);
        }
    }
    let mut d = Link::new(MockPlayer::stock(3));
    assert!(block_on(write_stage2(&mut d, &p, &[0xFF; 0x1000])).is_err());
    assert_eq!(d.t.nor.ops, 0);
}

#[test]
fn first_install_from_stock() {
    let (mut m, bk, fw) = installed();
    let (_, s2, s1) = release_files();
    let chip = m.chip();
    assert_eq!(chip[..STAGE1_LEN], s1[..]);
    assert_eq!(chip[STAGE1_LEN..SECTOR as usize], bk[STAGE1_LEN..SECTOR as usize]);
    let s = STAGE2_SECTOR as usize;
    assert_eq!(chip[s..s + 0x400], bk[s..s + 0x400], "vendor record copy kept");
    assert_eq!(chip[s + 0x400..s + 0x400 + s2.len()], s2[..]);
    assert_eq!(chip[0x1000..0x1000 + fw.len()], fw[..]);
    let end = (0x1000 + fw.len()).div_ceil(0x1000) * 0x1000;
    assert!(chip[end..s].iter().all(|&b| b == 0xFF), "the original firmware is erased");
    assert_eq!(chip[full::FREE_END as usize..], bk[full::FREE_END as usize..], "vendor data untouched");
    assert_eq!((m.violations, m.sector0_writes > 0), (0, true));
    m.boot();
    assert_eq!((m.mode, m.booted()), (Mode::Firmware, Some(0)));
    assert_eq!(classify(&m.chip()), ChipKind::OrpheusFull);
}

#[test]
fn first_install_refuses_a_player_that_is_not_stock() {
    let b = blobs();
    let p = payloads(&b);
    let (fw, s2, s1) = release_files();
    let (m, _, _) = installed();
    let mut d = Link::new(m);
    d.t.mode = Mode::Adfu;
    let bk = block_on(backup(&mut d, &p, &mut noop)).unwrap();
    let before = d.t.chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    assert!(block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).is_err());
    assert_eq!(d.t.chip(), before);
    // And bad release files are refused before anything is written.
    let mut d = Link::new(MockPlayer::stock(6));
    let bk = block_on(backup(&mut d, &p, &mut noop)).unwrap();
    let before = d.t.chip();
    for rel in [
        Release { firmware: &fw[..0x800], stage2: &s2, stage1: &s1 },
        Release { firmware: &fw, stage2: &s1, stage1: &s1 },
        Release { firmware: &fw, stage2: &s2, stage1: &s2 },
    ] {
        assert!(block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).is_err());
    }
    assert_eq!(d.t.chip(), before);
}

/// Regression (first backup of a stock player, 2026-12-30): a real chip was
/// classified `Other`, so the installer would have refused both the first
/// install and the restore. The test wanted the boot record's plain type
/// byte (0xA5), but the original firmware's record is scrambled in the chip.
#[test]
fn regress_a_real_stock_chip_is_recognised() {
    let stock = MockPlayer::stock(3).chip();
    assert_eq!((stock[2], classify(&stock)), (0x6F, ChipKind::Stock));
    let with = |at: usize, d: &[u8]| {
        let mut c = stock.clone();
        c[at..at + d.len()].copy_from_slice(d);
        classify(&c)
    };
    // A stage 1 without its stage 2, a stage 2, blank flash: no way back.
    assert_eq!(with(2, &[0xA5]), ChipKind::Other);
    assert_eq!(with(STAGE2_SECTOR as usize + 0x400, &STAGE2_MAGIC.to_le_bytes()), ChipKind::Other);
    assert_eq!(with(0, &[0xFF; 0x200]), ChipKind::Other);
    assert_eq!(classify(&vec![0xFF; NOR_SIZE as usize]), ChipKind::Other);
    assert_eq!(classify(&vec![0; NOR_SIZE as usize]), ChipKind::Other);
    assert_eq!(classify(&stock[1..]), ChipKind::Other);
}

/// Regression (found by reading, 2026-12-30): the first install took any
/// backup of an original firmware, so one kept from another player, or from
/// before the player was used again, was accepted and its boot sector
/// written; the way back would then have been another player's flash.
#[test]
fn regress_first_install_refuses_another_players_backup() {
    let b = blobs();
    let p = payloads(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let mine = MockPlayer::stock(5).chip();
    let mut body = mine.clone();
    body[0x30_0000] ^= 1;
    for other in [MockPlayer::stock(6).chip(), body] {
        let permit = Sector0Permit::new(&other, true).unwrap();
        let mut d = Link::new(MockPlayer::stock(5));
        let e = block_on(first_install(&mut d, &p, &other, &rel, &permit, &mut noop)).unwrap_err();
        assert!(e.to_string().contains("does not match"), "{e}");
        assert_eq!(d.t.chip(), mine, "nothing was written");
    }
}

/// Regression: the original firmware writes into the vendor data at every
/// start (a stock player, 2026-12-30: 14 sectors from `0x7E0000` differed
/// from a backup made hours before), and the installer then refused the
/// backup, although neither an install nor a restore touches that area.
#[test]
fn regress_a_backup_is_good_after_the_original_firmware_ran() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = MockPlayer::stock(5).chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let top = full::FREE_END as usize;
    let ran = || {
        let mut m = MockPlayer::stock(5);
        for i in [0, 1, 2, 6, 8, 9, 0x10, 0x16] {
            m.nor.data[top + i * 0x1000 + 5] ^= 0xFF;
        }
        m
    };
    for cut in [70, 1, 2, 3, 4, 5, 8] {
        let mut d = Link::new(ran());
        let vendor = d.t.chip()[top..].to_vec();
        // The check of the backup alone is 128 runs of the reader.
        d.t.nor.cut_after = Some(cut);
        assert!(block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).is_err(), "{cut}");
        d.t.nor.power_on();
        d.t.monitor = false;
        block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
        assert_eq!(power_on(&d.t.chip(), &ran().chip()), Start::Orpheus);
        block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
        assert!(d.t.chip()[..top] == bk[..top] && d.t.chip()[top..] == vendor, "{cut}");
        assert_eq!(d.t.violations, 0);
    }
    // Begun with this backup, continued with another player's: refused.
    let mut d = Link::new(ran());
    d.t.nor.cut_after = Some(70);
    assert!(block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).is_err());
    d.t.nor.power_on();
    d.t.monitor = false;
    let other = MockPlayer::stock(6).chip();
    let permit = Sector0Permit::new(&other, true).unwrap();
    let e = block_on(first_install(&mut d, &p, &other, &rel, &permit, &mut noop)).unwrap_err();
    assert!(e.to_string().contains("not with this backup"), "{e}");
}

#[test]
fn an_interrupted_first_install_resumes() {
    let (want, _, _) = installed();
    let b = blobs();
    let p = payloads(&b);
    let (fw, s2, s1) = release_files();
    for cut in [5, 40, 120, 400, 700] {
        let mut d = Link::new(MockPlayer::stock(5));
        let bk = block_on(backup(&mut d, &p, &mut noop)).unwrap();
        let permit = Sector0Permit::new(&bk, true).unwrap();
        let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
        // After the 256 reads that check the backup against the player.
        d.t.fail_call = Some(d.t.calls + 256 + cut);
        let first = block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop));
        assert!(first.is_err(), "cut {cut} did not interrupt");
        // Whatever happened, the player boots Orpheus or stays in USB
        // recovery (stage 2 finds no complete slot).
        let mut probe = MockPlayer::new();
        probe.nor.data.clone_from(&d.t.nor.data);
        probe.boot();
        assert!(probe.mode == Mode::Adfu || probe.booted() == Some(0), "cut {cut}");
        d.t.fail_call = None;
        block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
        assert_eq!(d.t.chip(), want.chip(), "cut {cut}");
        assert_eq!(d.t.violations, 0);
    }
}

#[test]
fn restore_puts_the_backup_back_except_the_vendor_data() {
    let b = blobs();
    let p = payloads(&b);
    let (mut m, bk, _) = installed();
    // The original firmware changed its data at the top after the backup.
    m.nor.data[0x7F_0000] ^= 0xFF;
    let top = m.chip()[full::FREE_END as usize..].to_vec();
    let mut d = Link::new(m);
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let n = block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
    assert!(n > 1);
    let chip = d.t.chip();
    assert_eq!(chip[..full::FREE_END as usize], bk[..full::FREE_END as usize]);
    assert_eq!(chip[full::FREE_END as usize..], top[..], "never written");
    assert_eq!(d.t.violations, 0);
    // Again: nothing left to write.
    assert_eq!(block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap(), 0);
    // A backup of an Orpheus chip is no way back.
    let (m2, _, _) = installed();
    let orpheus = m2.chip();
    assert!(block_on(restore(&mut d, &p, &orpheus, &permit, &mut noop)).is_err());
}

#[test]
fn guards_refuse_sector0_and_the_vendor_data() {
    let b = blobs();
    let p = payloads(&b);
    let mut d = Link::new(MockPlayer::stock(9));
    block_on(d.ensure_ymon(&b.ymon)).unwrap();
    let before = d.t.chip();
    let sector = vec![0u8; SECTOR as usize];
    for (addr, len) in
        [(0u32, 0x1000usize), (0x800, 0x1000), (0x7DF000, 0x2000), (0x7E0000, 0x1000), (0x7FF000, 0x1000)]
    {
        assert!(
            block_on(nor::write_full(&mut d, &p, addr, &vec![0u8; len], &mut noop)).is_err(),
            "{addr:#x}"
        );
    }
    assert!(block_on(nor::write_dual(&mut d, &p, 0x1000, &sector, &mut noop)).is_err());
    assert!(block_on(nor::erase_full(&mut d, &p, 0, 0x1000, &mut noop)).is_err());
    assert!(block_on(nor::erase_full(&mut d, &p, 0x7DF000, 0x2000, &mut noop)).is_err());
    assert!(block_on(program_bits(&mut d, &p, 0, &[0; 4])).is_err());
    assert!(block_on(program_bits(&mut d, &p, 0x7E0000, &[0; 4])).is_err());
    assert!(block_on(write_slot(&mut d, &p, 0, &sector, &mut noop)).is_err());
    // No permit without a whole backup and a yes.
    assert!(Sector0Permit::new(&before[..0x1000], true).is_none());
    assert!(Sector0Permit::new(&before, false).is_none());
    // The sector-0 path writes sector 0 only.
    let permit = Sector0Permit::new(&before, true).unwrap();
    assert!(block_on(nor::write_sector0(&mut d, &p, &vec![0u8; 0x2000], &permit, &mut noop)).is_err());
    assert_eq!(d.t.chip(), before, "nothing was written");
    // The payload itself refuses too (if the host-side guard were bypassed).
    block_on(d.load_payload(&b.norprog)).unwrap();
    for (op, addr) in [(1u32, 0u32), (1, 0x7E0000), (2, 0x10)] {
        let r = block_on(d.call(orpheus_proto::mem::YMON_PAYLOAD, &[op, addr, 4], 1000)).unwrap();
        assert_eq!(r[..4], 0xBADu32.to_le_bytes());
    }
    assert_eq!(d.t.chip(), before);
    assert_eq!(d.t.violations, 3, "the mock counted the attempts");
}

#[test]
fn update_through_the_developer_channel_then_switch_back() {
    let old = image(1, 0x2000, 2);
    let new = image(2, 0x2800, 3);
    let mut d = DevLink::new(MockPlayer::new().with_orpheus(&old));
    assert_eq!(d.t.booted(), Some(0));
    let file = ofw_file(&new, "0.2.0");
    // A damaged file never reaches the player.
    let mut bad = file.clone();
    let n = bad.len();
    bad[n - 100] ^= 1;
    assert!(block_on(d.update(&bad, &mut noop)).is_err());
    assert_eq!(d.t.booted(), Some(0));
    let slot = block_on(d.update(&file, &mut noop)).unwrap();
    assert_eq!(slot, 1);
    block_on(d.reboot(REBOOT_NORMAL));
    assert_eq!(d.t.booted(), Some(1));
    let info = block_on(d.info()).unwrap();
    assert_eq!(info.build_id[0], 2);
    // The new firmware keeps failing: recovery switches back to the old one.
    block_on(d.reboot(REBOOT_ADFU));
    let b = blobs();
    let p = payloads(&b);
    let mut a = Link::new(d.t);
    let s = block_on(slots(&mut a, &p)).unwrap();
    assert!(s.can_switch);
    assert!(matches!(s.a, SlotState::Superseded(_)) && matches!(s.b, SlotState::Valid(_)));
    block_on(switch_slot(&mut a, &p)).unwrap();
    assert_eq!(a.t.booted(), Some(0));
    block_on(switch_slot(&mut a, &p)).unwrap();
    assert_eq!(a.t.booted(), Some(1));
    assert_eq!(a.t.violations, 0);
    // And a fresh copy of a firmware into slot A starts first.
    let third = image(3, 0x1800, 1);
    block_on(reinstall(&mut a, &p, &third, &mut noop)).unwrap();
    assert_eq!(a.t.booted(), Some(0));
    assert_eq!(a.t.nor.data[0x1000..0x1000 + third.len()], third[..]);
    assert_eq!(a.t.chip().len(), NOR_SIZE as usize);
}

/// UPD-TURN, 2026-12-31: an update written by an image of 0.1.0 broke off
/// after 598 and 496 of its 1,888 chunks: the next one was always there
/// already, the player's USB loop never waited, nothing else of its firmware
/// ran and the watchdog restarted it. The host now pauses, by time and by
/// count, whatever a chunk takes.
#[test]
fn regress_update_sent_its_chunks_without_a_pause() {
    let old = image(1, 0x2000, 2);
    // As large as the release's.
    let new = image(2, 0xC000, 228);
    let chunks = new.len().div_ceil(orpheus_update::wire::CHUNK);
    assert!(chunks > 1_800, "{chunks}");
    let file = ofw_file(&new, "0.2.0");
    // From a chip that takes no time to one that takes its slowest erase
    // for every chunk.
    for (chunk_ms, most_ms) in [(1, 32), (4, 128), (10, 200), (45, 225), (400, 400)] {
        let mut d = DevLink::new(MockPlayer::new().with_orpheus(&old));
        d.t.chunk_ms = chunk_ms;
        let slot = block_on(d.update(&file, &mut noop));
        assert_eq!(slot.map_err(|e| e.to_string()), Ok(1), "{chunk_ms} ms a chunk");
        let (ms, n) = d.t.most_held;
        assert!(ms <= most_ms && n <= 32, "{chunk_ms} ms a chunk: {ms} ms, {n} chunks without a pause");
    }
    // The player's side of it, for its own test: without the pauses it
    // restarts, and the version before is the one that starts.
    let mut d = DevLink::new(MockPlayer::new().with_orpheus(&old));
    d.t.chunk_ms = 10;
    d.pauses = false;
    let e = block_on(d.update(&file, &mut noop)).unwrap_err().to_string();
    assert!(e.starts_with("chunk 559: ") && e.ends_with("Disconnected"), "{e}");
    d.t.boot();
    assert_eq!(d.t.booted(), Some(0));
}

/// UPD-TURN, 2026-12-31: after an update over USB that broke off, the
/// player's Update screen said "Another update is running" until a restart:
/// nobody told the player that the update was over.
#[test]
fn regress_an_update_that_broke_off_kept_the_installer() {
    let old = image(1, 0x2000, 2);
    let file = ofw_file(&image(2, 0x2000, 1), "0.2.0");
    let player = || DevLink::new(MockPlayer::new().with_orpheus(&old));
    // A chunk refused twice, and a read-back that finds another byte.
    for (chunk, spoil, want) in [(Some(3), false, "chunk 3: "), (None, true, "update failed: ")] {
        let mut d = player();
        (d.t.refuse_chunk, d.t.spoil_update) = (chunk, spoil);
        let e = block_on(d.update(&file, &mut noop)).unwrap_err().to_string();
        assert!(e.starts_with(want), "{e}");
        assert!(!d.t.update_held(), "{e}: the installer is still taken");
        assert_eq!(d.t.booted(), Some(0));
        // And it takes the next one.
        (d.t.refuse_chunk, d.t.spoil_update) = (None, false);
        assert_eq!(block_on(d.update(&file, &mut noop)).unwrap(), 1);
        // A finished install is not aborted: it starts next.
        assert!(d.t.update_held());
        assert_eq!(d.t.booted(), Some(1));
    }
}

#[test]
fn update_refused_by_the_player_reports_why() {
    let old = image(1, 0x2000, 2);
    let mut d = DevLink::new(MockPlayer::new().with_orpheus(&old));
    // A file built for the dual-boot layout (its slot header says so).
    let mut img = image(4, 0x2000, 1);
    let mut h = SlotHeader::from_bytes(&img).unwrap();
    h.layout = orpheus_proto::slot::LAYOUT_DUAL;
    img[..128].copy_from_slice(&h.to_bytes());
    let file = ofw_file(&img, "0.3.0");
    let e = block_on(d.update(&file, &mut noop)).unwrap_err();
    assert!(e.to_string().contains("layout"), "{e}");
    assert_eq!(d.t.booted(), Some(0));
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

// ---------------------------------------------- through the boot ROM alone

struct RomBlobs {
    monitor: Vec<u8>,
    norread: Vec<u8>,
    norwrite: Vec<u8>,
    norwrite0: Vec<u8>,
}

fn rom_blobs() -> RomBlobs {
    RomBlobs {
        monitor: mock::payload(mock::TAG_MONITOR),
        norread: mock::payload(mock::TAG_NORREAD),
        norwrite: mock::payload(mock::TAG_NORWRITE),
        norwrite0: mock::payload(mock::TAG_NORWRITE0),
    }
}

fn rom(b: &RomBlobs) -> Payloads<'_> {
    let monitor = None;
    Payloads::Rom { monitor, norread: &b.norread, norwrite: &b.norwrite, norwrite0: Some(&b.norwrite0) }
}

/// The same under this repository's monitor, as the web page does it.
fn monitored(b: &RomBlobs) -> Payloads<'_> {
    let monitor = Some(&b.monitor[..]);
    Payloads::Rom { monitor, norread: &b.norread, norwrite: &b.norwrite, norwrite0: Some(&b.norwrite0) }
}

/// What the player does when it is switched on with this chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    /// The original firmware, whole.
    Original,
    /// The original's boot record over something else: it would hang.
    Broken,
    Orpheus,
    /// USB recovery: the ROM finds no record, or a boot stage enters it.
    Recovery,
}

/// The boot ROM's and the boot stages' choice; `original`: the chip as it
/// left the factory.
fn power_on(chip: &[u8], original: &[u8]) -> Start {
    let top = full::FREE_END as usize;
    if chip[..STAGE1_LEN] == original[..STAGE1_LEN] {
        let s2 = STAGE2_SECTOR as usize;
        // The original firmware does not use stage 2's sector.
        let whole = chip[..s2] == original[..s2] && chip[top..] == original[top..];
        return if whole { Start::Original } else { Start::Broken };
    }
    let s2 = STAGE2_SECTOR as usize + 0x400;
    if !bootrec::valid(chip) || !bootrec::stage2_ok(&chip[s2..s2 + bootrec::STAGE2_LEN]) {
        return Start::Recovery;
    }
    let mut nor = orpheus_update::sim::SimNor::new();
    nor.data.copy_from_slice(chip);
    let pick = slots::stage2_pick(&mut nor.reader());
    if pick == Some(0) { Start::Orpheus } else { Start::Recovery }
}

#[test]
fn the_same_install_and_restore_through_the_boot_rom() {
    let (want, bk, _) = installed();
    let b = rom_blobs();
    let p = rom(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let mut d = Link::new(MockPlayer::stock(5));
    assert_eq!(block_on(backup(&mut d, &p, &mut noop)).unwrap(), bk);
    let permit = Sector0Permit::new(&bk, true).unwrap();
    d.t.flaky_write = true; // one piece arrives damaged: sent again
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    assert_eq!(d.t.chip(), want.chip(), "the same chip as under ymon");
    assert_eq!((d.t.violations, d.t.sector0_writes, d.t.nor.unerased, d.t.ymon), (0, 1, 0, false));
    assert_eq!(power_on(&d.t.chip(), &bk), Start::Orpheus);
    assert!(block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap() > 2);
    assert_eq!(d.t.chip(), bk);
    assert_eq!((d.t.violations, d.t.sector0_writes), (0, 2));
    // The recovery actions, too.
    let mut d = Link::new(MockPlayer::new().with_orpheus(&image(1, 0x2000, 2)));
    d.t.mode = Mode::Adfu;
    d.t.nor.load(full::SLOT_B, &image(2, 0x2000, 2));
    assert!(block_on(slots(&mut d, &p)).unwrap().can_switch);
    block_on(switch_slot(&mut d, &p)).unwrap();
    assert_eq!((d.t.booted(), d.t.violations), (Some(1), 0));
    block_on(reinstall(&mut d, &p, &image(3, 0x1800, 1), &mut noop)).unwrap();
    assert_eq!(d.t.booted(), Some(0));
}

/// Regression: a web page could not use the payloads of this repository:
/// each ended in the boot ROM's recovery mode, the player left the bus, and
/// the browser forgets a device without a serial number then (found
/// 2026-12-30; a real player's ROM does not go on when a payload returns to
/// it, either). Under the monitor every flow runs in one connection.
#[test]
fn regress_the_web_page_keeps_its_connection() {
    let (want, bk, _) = installed();
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let mut d = Link::new(MockPlayer::stock(5));
    assert_eq!(block_on(backup(&mut d, &p, &mut noop)).unwrap(), bk);
    let permit = Sector0Permit::new(&bk, true).unwrap();
    // The page makes a new link for every step; the monitor is found again.
    let mut d = Link::new(d.t);
    d.t.flaky_write = true;
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    assert_eq!(d.t.chip(), want.chip(), "the same chip as under ymon");
    assert_eq!(power_on(&d.t.chip(), &bk), Start::Orpheus);
    assert!(block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap() > 2);
    assert_eq!(d.t.chip(), bk);
    assert_eq!((d.t.violations, d.t.sector0_writes, d.t.nor.unerased), (0, 2, 0));
    assert!(d.t.monitor && !d.t.ymon && d.t.reattached == 0, "the player never left the bus");
    // A payload that fails is reported, and the next try goes on from there.
    d.t.fail_call = Some(d.t.calls + 60);
    let e = block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap_err();
    assert!(e.to_string().contains("failed"), "{e}");
    d.t.fail_call = None;
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    assert_eq!((d.t.chip() == want.chip(), d.t.reattached), (true, 0));
    // Without the monitor the page's connection ends at the first payload.
    let mut d = Link::new(MockPlayer::stock(5));
    block_on(crate::nor::read(&mut d, &rom(&b), 0, 0x100, &mut noop)).unwrap();
    assert_eq!(d.t.reattached, 1);
}

/// Cut the power in flash operation `cut` of `flow`; the chip then.
fn cut_at(d: &mut Link<MockPlayer>, cut: usize, flow: &mut dyn FnMut(&mut Link<MockPlayer>) -> bool) -> bool {
    d.t.nor.ops = 0;
    d.t.nor.cut_after = Some(cut);
    d.t.nor.seed = cut as u32 * 2 + 1;
    let finished = flow(d);
    assert_eq!(finished, !d.t.nor.dead, "cut {cut}");
    d.t.nor.power_on();
    finished
}

/// The operations to cut: every one near the start and the end of a flow,
/// and a sample of the like ones between; all with `ORPHEUS_ALL_CUTS=1`
/// (a minute or two).
fn cuts(ops: usize) -> Vec<usize> {
    let all = std::env::var_os("ORPHEUS_ALL_CUTS").is_some();
    (0..ops).filter(|i| all || *i < 45 || ops - i <= 20 || i % 17 == 0).collect()
}

fn in_parallel(cuts: &[usize], f: impl Fn(usize) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, usize::from) {
            s.spawn(|| {
                while let Some(c) = cuts.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    f(*c);
                }
            });
        }
    });
}

/// A stock player with little firmware in it: the flows then have few
/// enough operations to cut each interesting one.
fn small_stock() -> MockPlayer {
    let mut m = MockPlayer::stock(5);
    m.nor.data[0x1_4000..0x76_2000].fill(0xFF);
    m
}

/// Regression (found by the power-cut test below, 2026-12-30): an install
/// cut while the last page of the boot sector was being written was not
/// taken up again ("this backup does not match the connected player"),
/// because a half-written sector was only known by its erased end.
#[test]
fn regress_an_install_cut_inside_the_boot_sector_resumes() {
    let (want, _, _) = installed();
    let (b, yb) = (rom_blobs(), blobs());
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    for p in [rom(&b), payloads(&yb)] {
        let mut m = MockPlayer::stock(5);
        let bk = m.chip();
        let permit = Sector0Permit::new(&bk, true).unwrap();
        m.nor.load(STAGE2_SECTOR + 0x400, &s2);
        m.nor.data[..0x800].fill(0xFF);
        m.nor.data[0xFFF] &= 0x7F;
        m.nor.data[0x900] ^= 0x40;
        let mut d = Link::new(m);
        block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
        assert!(d.t.chip() == want.chip());
    }
}

/// The simulated player behind a cable that is pulled after `left` more
/// transfers. The player has its battery: what the last one began, it ends.
struct Cable {
    m: MockPlayer,
    left: usize,
}

impl Cable {
    fn plugged(&mut self) -> anyhow::Result<&mut MockPlayer> {
        if self.left == 0 {
            anyhow::bail!("the device was disconnected");
        }
        self.left -= 1;
        Ok(&mut self.m)
    }
}

impl Transport for Cable {
    async fn bulk_out(&mut self, data: &[u8], ms: u32) -> Result<()> {
        self.plugged()?.bulk_out(data, ms).await
    }
    async fn bulk_in(&mut self, len: usize, ms: u32) -> Result<Vec<u8>> {
        self.plugged()?.bulk_in(len, ms).await
    }
    fn packet_size(&self) -> usize {
        self.m.packet_size()
    }
    async fn control_in(&mut self, c: crate::transport::Control, len: u16, ms: u32) -> Result<Vec<u8>> {
        self.plugged()?.control_in(c, len, ms).await
    }
    async fn control_out(&mut self, c: crate::transport::Control, data: &[u8], ms: u32) -> Result<()> {
        self.plugged()?.control_out(c, data, ms).await
    }
    async fn sleep_ms(&mut self, ms: u32) {
        self.m.sleep_ms(ms).await;
    }
    fn now_ms(&self) -> u64 {
        self.m.now_ms()
    }
}

/// The cable pulled at every transfer around the boot sectors, and at a
/// sample of the others, in an install and in a restore. The player works on
/// from its memory, so no sector is left half written; its monitor then
/// restarts it. It starts the original firmware or USB recovery, or Orpheus
/// when that is whole, and both the same step and the way back go on.
#[test]
fn a_pulled_cable_leaves_whole_sectors_and_a_way_on() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = small_stock().chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let mut d = Link::new(small_stock());
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    let orpheus = d.t.chip();
    for restoring in [false, true] {
        let from = if restoring { &orpheus } else { &bk };
        let player = |chip: &[u8]| {
            let mut m = MockPlayer::new();
            m.nor.data.copy_from_slice(chip);
            m
        };
        // `true`: it ended; with it the transfers used and where sector 0 changed.
        let pulled = |left: usize| {
            let mut d = Link::new(Cable { m: player(from), left });
            let r = if restoring {
                block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).map(|_| ())
            } else {
                block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop))
            };
            (r.is_ok(), left - d.t.left, d.t.m)
        };
        let (done, all, _) = pulled(usize::MAX);
        assert!(done);
        // Where sector 0 is written: found by halving.
        let (mut lo, mut hi) = (0, all);
        while hi - lo > 1 {
            let mid = lo.midpoint(hi);
            if pulled(mid).2.chip()[..0x1000] == from[..0x1000] { lo = mid } else { hi = mid }
        }
        let cuts: Vec<usize> =
            (0..all).filter(|i| i.abs_diff(hi) <= 16 || all - i <= 6 || i % (all / 12) == 0).collect();
        in_parallel(&cuts, |cut| {
            let (done, _, m) = pulled(cut);
            let chip = m.chip();
            assert!(!done && m.violations == 0);
            for a in (0..0x7E_0000).step_by(0x1000).map(|a| a..a + 0x1000) {
                let now = &chip[a.clone()];
                let whole =
                    now == &bk[a.clone()] || now == &orpheus[a.clone()] || now.iter().all(|x| *x == 0xFF);
                assert!(whole, "restoring {restoring}, cut {cut}: {:#x} is half written", a.start);
            }
            assert_ne!(power_on(&chip, &bk), Start::Broken, "restoring {restoring}, cut {cut}");
            let mut d = Link::new(player(&chip));
            block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop))
                .unwrap_or_else(|e| panic!("restoring {restoring}, cut {cut}: {e}"));
            assert!(d.t.chip() == orpheus);
            let mut d = Link::new(player(&chip));
            block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
            assert!(d.t.chip() == bk, "restoring {restoring}, cut {cut}");
        });
        println!("restoring {restoring}: {} of {all} transfers; sector 0 after {hi}", cuts.len());
    }
}

/// Another release's files, all three different.
fn next_release_files() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut s2 = orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes().to_vec();
    s2.resize(720, 0x3C);
    let s2 = bootrec::seal_stage2(&s2).unwrap().to_vec();
    (image(8, 0x6000, 3), s2, bootrec::pack(&[0x22; 310]).unwrap().to_vec())
}

/// The original firmware has run since the backup: its log has changed.
fn ran_since(mut m: MockPlayer) -> MockPlayer {
    for i in 0..0x20 {
        m.nor.data[full::FREE_END as usize + i * 0x1000 + 5] ^= 0xFF;
    }
    m
}

/// Regression (found with the simulated player, 2027-01-01): a first install
/// that broke off was refused with the right backup ("not with this backup")
/// when the page had another release's files by then, as the check wanted
/// this release's boot stages and firmware in the flash. In 97 of 150 cuts
/// with a new firmware, once the original had run since the backup; in
/// nearly all with a new boot stage. At every cut the next release goes on,
/// Restore works, and another player's backup is refused by both.
#[test]
fn regress_an_install_goes_on_with_another_release() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let old = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let (fw, s2, s1) = next_release_files();
    let new = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = small_stock().chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    // Two other players: every byte scrambled differently, and one that
    // differs in sector 0 alone.
    let mut other = MockPlayer::stock(6).chip();
    other[0x1_4000..0x76_2000].fill(0xFF);
    let mut near = bk.clone();
    near[0x200..0x1000].copy_from_slice(&other[0x200..0x1000]);
    let install = |d: &mut Link<MockPlayer>, bk: &[u8], rel: &Release<'_>| {
        let permit = Sector0Permit::new(bk, true).unwrap();
        block_on(first_install(d, &p, bk, rel, &permit, &mut noop))
    };
    let chip_of = |rel: &Release<'_>| {
        let mut d = Link::new(ran_since(small_stock()));
        install(&mut d, &bk, rel).unwrap();
        (d.t.chip(), d.t.nor.ops)
    };
    let ((old_chip, ops), (want, _)) = (chip_of(&old), chip_of(&new));
    in_parallel(&cuts(ops), |cut| {
        let mut d = Link::new(ran_since(small_stock()));
        assert!(!cut_at(&mut d, cut, &mut |d| install(d, &bk, &old).is_ok()));
        let there = d.t.nor.data.clone();
        let again = || {
            let mut d = Link::new(MockPlayer::new());
            d.t.nor.data.clone_from(&there);
            d
        };
        for wrong in [&other, &near] {
            let mut d = again();
            let e = install(&mut d, wrong, &new).unwrap_err().to_string();
            assert!(e.contains("another player") || e.contains("not with this backup"), "cut {cut}: {e}");
            let permit = Sector0Permit::new(wrong, true).unwrap();
            let e = block_on(restore(&mut d, &p, wrong, &permit, &mut noop)).unwrap_err().to_string();
            assert!(e.contains("another player"), "cut {cut}: {e}");
            assert!(d.t.nor.ops == 0 && d.t.nor.data == there, "cut {cut}: nothing is written");
        }
        let mut d = again();
        install(&mut d, &bk, &new).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        let now = d.t.chip();
        assert!(now[STAGE1_LEN..] == want[STAGE1_LEN..], "cut {cut}");
        // A whole stage 1 stays when the firmware has been begun.
        assert!([&want, &old_chip].iter().any(|c| c[..STAGE1_LEN] == now[..STAGE1_LEN]), "cut {cut}");
        assert_eq!((power_on(&now, &bk), d.t.violations), (Start::Orpheus, 0));
        let mut d = again();
        block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
        let top = full::FREE_END as usize;
        assert!(d.t.chip()[..top] == bk[..top] && d.t.chip()[top..] == want[top..], "cut {cut}");
    });
}

/// The same, broken off twice or more, each time with another release than
/// before: the boot sectors are then replaced a second time.
#[test]
fn an_install_that_keeps_breaking_off_can_go_on_with_any_release() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let old = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let (fw, s2, s1) = next_release_files();
    let new = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = small_stock().chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let install = |d: &mut Link<MockPlayer>, rel: &Release<'_>| {
        block_on(first_install(d, &p, &bk, rel, &permit, &mut noop))
    };
    let all = std::env::var_os("ORPHEUS_ALL_CUTS").is_some();
    let runs: Vec<usize> = (0..if all { 2000 } else { 64 }).collect();
    in_parallel(&runs, |run| {
        let mut x = run as u32 * 2 + 1;
        // Half of the cuts among the first writes, where the boot sectors are.
        let mut rand = || {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (x >> 8) as usize;
            if r & 1 == 0 { r / 2 % 30 } else { r / 2 % 150 }
        };
        let mut d = Link::new(ran_since(small_stock()));
        let mut at = Vec::new();
        for (i, rel) in [&old, &new, &old].into_iter().enumerate() {
            at.push(rand());
            let mut why = String::new();
            let done = cut_at(&mut d, at[i], &mut |d| match install(d, rel) {
                Ok(()) => true,
                Err(e) => {
                    why = e.to_string();
                    !d.t.nor.dead
                }
            });
            assert!(!done || why.is_empty(), "cuts {at:?}: {why}");
            assert_ne!(power_on(&d.t.chip(), &ran_since(small_stock()).chip()), Start::Broken, "cuts {at:?}");
        }
        install(&mut d, &new).unwrap_or_else(|e| panic!("cuts {at:?}: {e}"));
        assert_eq!(power_on(&d.t.chip(), &bk), Start::Orpheus, "cuts {at:?}");
        assert!(d.t.chip()[0x1000..0x1000 + new.firmware.len()] == *new.firmware && d.t.violations == 0);
    });
}

#[test]
fn power_cuts_during_an_install_leave_a_way_on() {
    let b = rom_blobs();
    let p = rom(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = small_stock().chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let flow =
        |d: &mut Link<MockPlayer>| block_on(first_install(d, &p, &bk, &rel, &permit, &mut noop)).is_ok();
    let mut d = Link::new(small_stock());
    assert!(flow(&mut d));
    let (want, ops) = (d.t.chip(), d.t.nor.ops);
    println!("{} of {ops} operations cut", cuts(ops).len());
    let seen = std::sync::Mutex::new(Vec::new());
    in_parallel(&cuts(ops), |cut| {
        let flow = &mut |d: &mut Link<MockPlayer>| {
            block_on(first_install(d, &p, &bk, &rel, &permit, &mut noop)).is_ok()
        };
        let mut d = Link::new(small_stock());
        assert!(!cut_at(&mut d, cut, flow));
        let s = power_on(&d.t.chip(), &bk);
        assert_ne!(s, Start::Broken, "cut {cut}");
        seen.lock().unwrap().push(s);
        // Either way on works: finish the install, or go back.
        let mut back = Link::new(small_stock());
        back.t.nor.data.copy_from_slice(&d.t.nor.data);
        assert!(flow(&mut d), "cut {cut}: the install does not resume");
        assert_eq!(d.t.chip(), want, "cut {cut}");
        block_on(restore(&mut back, &p, &bk, &permit, &mut noop)).unwrap();
        assert_eq!(back.t.chip(), bk, "cut {cut}");
        assert_eq!((d.t.violations, back.t.violations), (0, 0));
    });
    let seen = seen.into_inner().unwrap();
    for s in [Start::Original, Start::Recovery, Start::Orpheus] {
        assert!(seen.contains(&s), "{s:?} never happened");
    }
}

#[test]
fn power_cuts_during_a_restore_leave_a_way_on() {
    let b = rom_blobs();
    let p = rom(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let bk = small_stock().chip();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    let mut d = Link::new(small_stock());
    block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap();
    let orpheus = d.t.chip();
    d.t.nor.ops = 0;
    block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
    println!("{} of {} operations cut", cuts(d.t.nor.ops).len(), d.t.nor.ops);
    in_parallel(&cuts(d.t.nor.ops), |cut| {
        let mut flow = |d: &mut Link<MockPlayer>| block_on(restore(d, &p, &bk, &permit, &mut noop)).is_ok();
        let mut d = Link::new(MockPlayer::new());
        d.t.nor.data.copy_from_slice(&orpheus);
        assert!(!cut_at(&mut d, cut, &mut flow));
        assert_ne!(power_on(&d.t.chip(), &bk), Start::Broken, "cut {cut}");
        assert!(flow(&mut d), "cut {cut}: the restore does not resume");
        assert_eq!((d.t.chip() == bk, d.t.violations), (true, 0), "cut {cut}");
    });
}

#[test]
fn sector_0_takes_only_a_stage_1_with_its_stage_2_or_the_original() {
    let (b, yb) = (rom_blobs(), blobs());
    for p in [rom(&b), payloads(&yb)] {
        let mut d = Link::new(MockPlayer::stock(9));
        block_on(nor::ready(&mut d, &p)).unwrap();
        let bk = d.t.chip();
        let permit = Sector0Permit::new(&bk, true).unwrap();
        let mut ours = mock::stage1();
        ours.extend_from_slice(&bk[STAGE1_LEN..SECTOR as usize]);
        let write = |d: &mut Link<MockPlayer>, s: &[u8]| {
            block_on(nor::write_sector0(d, &p, s, &permit, &mut noop)).map_err(|e| e.to_string())
        };
        assert!(write(&mut d, &ours).unwrap_err().contains("no stage 2"));
        d.t.nor.load(STAGE2_SECTOR + 0x400, &mock::stage2());
        let mut bad = ours.clone();
        bad[0x55] ^= 1;
        assert!(write(&mut d, &bad).unwrap_err().contains("only a stage 1"));
        let mut bad = ours.clone();
        bad[0x855] ^= 1;
        assert!(write(&mut d, &bad).unwrap_err().contains("only a stage 1"));
        assert_eq!((d.t.sector0_writes, &d.t.chip()[..0x1000]), (0, &bk[..0x1000]));
        write(&mut d, &ours).unwrap();
        write(&mut d, &bk[..SECTOR as usize]).unwrap();
        assert_eq!((d.t.violations, &d.t.chip()[..0x1000]), (0, &bk[..0x1000]));
    }
}

#[test]
fn the_rom_writer_itself_refuses_what_it_must_not_write() {
    let b = rom_blobs();
    let mut d = Link::new(MockPlayer::stock(9));
    let before = d.t.chip();
    let s = vec![0u8; SECTOR as usize];
    // Past the host's own guards.
    for addr in [0, full::FREE_END] {
        assert!(block_on(romflash::write(&mut d, &b.norwrite, addr, &s, &[], &mut noop)).is_err());
        assert!(block_on(romflash::erase(&mut d, &b.norwrite, addr, SECTOR)).is_err());
        assert!(block_on(romflash::bits(&mut d, &b.norwrite, addr, &[0; 4])).is_err());
    }
    let e = block_on(romflash::write_sector0(&mut d, &b.norwrite0, &[0xFF; 0x1000])).unwrap_err();
    assert!(e.to_string().contains("nothing was written"), "{e}");
    assert_eq!((d.t.chip() == before, d.t.nor.ops, d.t.violations), (true, 0, 0));
}

/// Regression (review of the fork, FORK-2, 2026-12-30): "Reinstall Orpheus" on a player
/// with its original firmware wrote slot A over that firmware, without any
/// backup and under the original boot record, which then starts something
/// broken: no way into USB recovery is left. The same on the dual-boot
/// layout, whose boot stages are in place.
#[test]
fn regress_reinstall_without_orpheus_is_refused() {
    let (b, yb) = (rom_blobs(), blobs());
    let fw = image(3, 0x1800, 1);
    let stages = |m: &mut MockPlayer| {
        m.nor.load(STAGE2_SECTOR + 0x400, &mock::stage2());
        m.nor.data[..STAGE1_LEN].copy_from_slice(&mock::stage1());
    };
    let mut dual_boot = MockPlayer::stock(5);
    stages(&mut dual_boot);
    let mut no_stage2 = MockPlayer::stock(5);
    no_stage2.nor.data[..STAGE1_LEN].copy_from_slice(&mock::stage1());
    for m in [MockPlayer::stock(5), dual_boot, no_stage2] {
        for p in [rom(&b), monitored(&b), payloads(&yb)] {
            let mut d = Link::new(MockPlayer::new());
            d.t.nor.data.copy_from_slice(&m.nor.data);
            let e = block_on(reinstall(&mut d, &p, &fw, &mut noop)).unwrap_err();
            assert!(e.to_string().contains("nothing was written"), "{e}");
            assert!(block_on(switch_slot(&mut d, &p)).is_err());
            assert!(d.t.chip() == m.chip() && d.t.nor.ops == 0);
        }
    }
    // Cut in any step it can be called again.
    let p = rom(&b);
    let start = || {
        let mut m = MockPlayer::new();
        stages(&mut m);
        m.nor.load(full::SLOT_A, &image(1, 0x2000, 2));
        m
    };
    let mut d = Link::new(start());
    block_on(reinstall(&mut d, &p, &fw, &mut noop)).unwrap();
    let (want, ops) = (d.t.chip(), d.t.nor.ops);
    for cut in 0..ops {
        let mut flow = |d: &mut Link<MockPlayer>| block_on(reinstall(d, &p, &fw, &mut noop)).is_ok();
        let mut d = Link::new(start());
        assert!(!cut_at(&mut d, cut, &mut flow));
        assert!(flow(&mut d), "cut {cut} of {ops}: the reinstall does not resume");
        assert!(d.t.chip() == want, "cut {cut}");
    }
}

/// Regression (found with the simulated player, 2027-01-01): the power went
/// while slot A's header sector was erased or written, by a reinstall or by
/// the switch to the other firmware, with nothing in slot B. Another
/// release then said "there is no Orpheus in the player to replace": a dead
/// end without a backup, as only the same release's body was recognised.
#[test]
fn regress_reinstall_after_a_cut_takes_another_release() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (first, second, third) = (image(1, 0x2000, 2), image(3, 0x1800, 1), image(4, 0x2000, 3));
    let start = |superseded: bool| {
        let mut m = MockPlayer::stock(5);
        m.nor.data[0x1000..0x7E_0000].fill(0xFF);
        m.nor.load(STAGE2_SECTOR + 0x400, &mock::stage2());
        m.nor.data[..STAGE1_LEN].copy_from_slice(&mock::stage1());
        m.nor.load(full::SLOT_A, &first);
        if superseded {
            m.nor.load(full::SLOT_A, &SUPERSEDED.to_le_bytes());
        }
        m
    };
    let (mut empty, mut all) = (0, 0);
    for switch in [false, true] {
        for cut in 0.. {
            let mut d = Link::new(start(switch));
            let finished = cut_at(&mut d, cut, &mut |d| {
                if switch {
                    block_on(switch_slot(d, &p))
                } else {
                    block_on(reinstall(d, &p, &second, &mut noop))
                }
                .is_ok()
            });
            if finished {
                break;
            }
            let s = block_on(slots(&mut d, &p)).unwrap();
            empty += usize::from((s.a, s.b) == (SlotState::Empty, SlotState::Empty));
            all += 1;
            d.t.monitor = false;
            block_on(reinstall(&mut d, &p, &third, &mut noop))
                .unwrap_or_else(|e| panic!("switch {switch}, cut {cut}: {e}"));
            assert_eq!((d.t.booted(), d.t.violations), (Some(0), 0));
            assert!(d.t.chip()[0x1000..0x1000 + third.len()] == third);
        }
    }
    assert!(empty >= 4 && all > empty, "{empty} of {all} cuts left no header");
}

/// Regression (review of the fork, FORK-2, 2026-12-30): the restore took any stock
/// backup, also another player's or one damaged in sector 0. The original
/// firmware is scrambled differently in each player, so it would not start.
#[test]
fn regress_restore_refuses_another_players_backup() {
    let (b, yb) = (rom_blobs(), blobs());
    let (m, bk, _) = installed();
    let other = MockPlayer::stock(6).chip();
    let mut damaged = bk.clone();
    damaged[(0x900..0x1000).find(|&i| bk[i] & 0x40 == 0).unwrap()] |= 0x40;
    for p in [rom(&b), payloads(&yb)] {
        // On Orpheus, and on the player as it came.
        for chip in [m.chip(), bk.clone()] {
            for wrong in [&other, &damaged] {
                let mut d = Link::new(MockPlayer::new());
                d.t.nor.data.copy_from_slice(&chip);
                let permit = Sector0Permit::new(wrong, true).unwrap();
                let e = block_on(restore(&mut d, &p, wrong, &permit, &mut noop)).unwrap_err();
                assert!(e.to_string().contains("another player"), "{e}");
                assert!(d.t.chip() == chip && d.t.nor.ops == 0);
            }
        }
    }
}

/// Regression (found while the check above was made stricter, 2027-01-01): with sector 0
/// erased by a cut the restore took any player's backup, as a blank sector
/// contradicts none. The firmware after it tells whose the player is.
#[test]
fn regress_restore_with_a_blank_boot_sector_refuses_another_players_backup() {
    let b = rom_blobs();
    let p = rom(&b);
    let (mine, other) = (MockPlayer::stock(5).chip(), MockPlayer::stock(6).chip());
    let run = |bk: &[u8]| {
        let mut d = Link::new(MockPlayer::stock(5));
        d.t.nor.data[..SECTOR as usize].fill(0xFF);
        let permit = Sector0Permit::new(bk, true).unwrap();
        let r = block_on(restore(&mut d, &p, bk, &permit, &mut noop));
        (r.map_err(|e| e.to_string()), d.t.nor.ops, d.t.chip() == mine)
    };
    let (r, ops, _) = run(&other);
    assert!(r.unwrap_err().contains("another player") && ops == 0);
    let (r, _, back) = run(&mine);
    assert!(r == Ok(1) && back);
}

/// Two real releases: an install that the first began and the second goes
/// on with, cut in 200 places (a minute; 1,900 with `ORPHEUS_ALL_CUTS=1`). Run it for a release before it is published:
/// `ORPHEUS_FROM=<its folder> ORPHEUS_TO=<its folder> cargo test -p
/// orpheus-host --lib two_releases -- --ignored --nocapture`.
#[test]
#[ignore = "needs the files of two releases"]
fn an_install_goes_on_between_two_releases() {
    let files = |var: &str| {
        let dir = std::path::PathBuf::from(std::env::var_os(var).unwrap_or_else(|| panic!("{var} not set")));
        let ofw = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        let ofw = ofw.filter(|f| f.extension().is_some_and(|x| x == "ofw")).collect::<Vec<_>>();
        assert_eq!(ofw.len(), 1, "one .ofw in {}", dir.display());
        println!("{var}: {}", ofw[0].display());
        let image = std::fs::read(&ofw[0]).unwrap()[orpheus_update::ofw::HEADER_SIZE..].to_vec();
        (
            image,
            std::fs::read(dir.join("stage2.bin")).unwrap(),
            std::fs::read(dir.join("stage1.bin")).unwrap(),
        )
    };
    let (from, to) = (files("ORPHEUS_FROM"), files("ORPHEUS_TO"));
    let old = Release { firmware: &from.0, stage2: &from.1, stage1: &from.2 };
    let new = Release { firmware: &to.0, stage2: &to.1, stage1: &to.2 };
    let b = rom_blobs();
    let p = monitored(&b);
    let stock = || ran_since(MockPlayer::stock(5));
    let (bk, other) = (MockPlayer::stock(5).chip(), MockPlayer::stock(6).chip());
    let install = |d: &mut Link<MockPlayer>, bk: &[u8], rel: &Release<'_>| {
        let permit = Sector0Permit::new(bk, true).unwrap();
        block_on(first_install(d, &p, bk, rel, &permit, &mut noop))
    };
    let mut d = Link::new(stock());
    install(&mut d, &bk, &old).unwrap();
    let ops = d.t.nor.ops;
    let mut d = Link::new(stock());
    install(&mut d, &bk, &new).unwrap();
    let want = d.t.chip();
    let step = if std::env::var_os("ORPHEUS_ALL_CUTS").is_some() { 5 } else { ops / 140 };
    let few = |i: &usize| *i < 40 || ops - i <= 20 || i % step == 0;
    let cuts: Vec<usize> = (0..ops).filter(few).collect();
    let seen = std::sync::Mutex::new(std::collections::BTreeMap::new());
    in_parallel(&cuts, |cut| {
        let mut d = Link::new(stock());
        assert!(!cut_at(&mut d, cut, &mut |d| install(d, &bk, &old).is_ok()));
        let there = d.t.nor.data.clone();
        let s = format!("{:?}", power_on(&there, &stock().chip()));
        *seen.lock().unwrap().entry(s).or_insert(0) += 1;
        assert!(install(&mut d, &other, &new).is_err() && d.t.nor.data == there, "cut {cut}");
        install(&mut d, &bk, &new).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        assert!(d.t.chip() == want, "cut {cut}");
        d.t.nor.data.copy_from_slice(&there);
        let permit = Sector0Permit::new(&bk, true).unwrap();
        block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).unwrap();
        assert!(d.t.chip()[..full::FREE_END as usize] == bk[..full::FREE_END as usize], "cut {cut}");
        assert_eq!(d.t.violations, 0);
    });
    println!("{} of {ops} operations cut; the player then: {:?}", cuts.len(), seen.into_inner().unwrap());
}

/// Regression (review of the fork, FORK-2, 2026-12-30): the reader reported a chip's
/// block protection, but no flow looked at it: an install would have stopped
/// at the first protected block.
#[test]
fn regress_a_write_protected_chip_is_refused_first() {
    let b = rom_blobs();
    let p = monitored(&b);
    let (fw, s2, s1) = release_files();
    let rel = Release { firmware: &fw, stage2: &s2, stage1: &s1 };
    let (orpheus, bk, _) = installed();
    let permit = Sector0Permit::new(&bk, true).unwrap();
    for status in [0x0004, 0x0040, 0x4000] {
        let mut d = Link::new(MockPlayer::stock(5));
        d.t.status = status;
        let e = block_on(first_install(&mut d, &p, &bk, &rel, &permit, &mut noop)).unwrap_err();
        assert!(e.to_string().contains("write-protected"), "{e}");
        assert!(d.t.chip() == bk && d.t.nor.ops == 0);
        d.t.nor.data.copy_from_slice(&orpheus.nor.data);
        assert!(block_on(restore(&mut d, &p, &bk, &permit, &mut noop)).is_err());
        assert!(block_on(reinstall(&mut d, &p, &fw, &mut noop)).is_err());
        assert!(d.t.chip() == orpheus.chip() && d.t.nor.ops == 0);
    }
}
