//! `xtask bank-run` (docs/plan/02-architecture.md §3.7): the code banks of
//! the finished slot image, before a player sees it.
//!
//! First every bank's bytes in the slot against the ELF: a bank is linked
//! at its link address and runs in the bank window, so the only bytes that
//! may differ are branches, and each must lead at its run address where
//! the linker's leads at its link address. `banks::verify` asks less (any
//! function's start will do) and sees the banks before the slot is written.
//!
//! Then the image runs in an emulated Cortex-M4 (`tools/bankrun`): the
//! start-up, every function of every bank from thread mode, preemption
//! inside a bank, nesting to the limit, wrong jumps, and with `--unbanked
//! DIR` (the `target/orpheus` of a build without banks) the change to the
//! other slot and back. It executes few of the branches; the first part is
//! what covers all of them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use object::{Object, ObjectSection};
use orpheus_pager::{PAGE_SIZE, code_page_va};
use orpheus_proto::slot::{HEADER_SIZE, SlotHeader};
use serde_json::{Value, json};

use crate::args::{Args, num};
use crate::linkgraph::{Graph, Kind, demangle};
use crate::pagelink::artefacts;
use crate::util::{log, out_dir, root, run};
use crate::{banks, linkmap, rules, thumb};

/// The Python that has Unicorn, when it is not `python3`.
const PYTHON: &str = "ORPHEUS_UNICORN_PYTHON";

/// The banked functions the emulator runs to their end, with the results
/// of the host's own versions (`bankrun.py`, `functions`).
const REAL: [(&str, &str); 5] = [
    ("games_crc32", "orpheus_games::save::crc32"),
    ("pictures_ycc", "orpheus_img::jpeg::ycc"),
    ("books_name_hash", "orpheus_books::zip::name_hash"),
    ("auth_sha1_update", "sha1::Sha1 as digest::Update>::update"),
    ("system_sha256_update", "sha2::Sha256 as digest::Update>::update"),
];

/// Where the long branch at `pc` leads, if it is one.
fn long_branch(pc: u32, a: u16, b: u16) -> Option<u32> {
    if a & 0xF800 != 0xF000 || b & 0x8000 == 0 {
        return None;
    }
    match b & 0xD000 {
        0xD000 | 0x9000 => Some(thumb::bl_target(pc, a, b)),
        0x8000 if (a >> 6) & 15 < 14 => Some(thumb::bcond_w_target(pc, a, b)),
        _ => None,
    }
}

/// Compare a bank as linked at `link` with its bytes in the slot, which run
/// at `run`; `code` are its instructions (address, both halfwords). Returns
/// (long branches, those encoded anew).
fn compare(
    link: u32,
    run: u32,
    linked: &[u8],
    slot: &[u8],
    code: impl Iterator<Item = u32>,
) -> Result<(u32, u32)> {
    ensure!(slot.len() >= linked.len(), "bank at {link:#x}: {} B in the slot", slot.len());
    let hw = |d: &[u8], o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let own = link..link + linked.len() as u32;
    let mut left = slot[..linked.len()].to_vec();
    let (mut seen, mut anew) = (0, 0);
    for pc in code {
        let o = (pc - link) as usize;
        let Some(a) = hw(linked, o) else { continue };
        let b = hw(linked, o + 2).unwrap_or(0);
        let Some(to) = long_branch(pc, a, b) else {
            // A short branch cannot be meant to leave; were one to, its
            // bytes would be the same and its target another.
            let short = match a >> 12 {
                0xD if (a >> 8) & 15 < 14 => Some(thumb::bcond16_target(pc, a)),
                0xE if a & 0x0800 == 0 => Some(thumb::b16_target(pc, a)),
                _ => None,
            };
            if let Some(t) = short.filter(|t| !own.contains(t)) {
                bail!("the short branch at {pc:#x} leaves its bank, to {t:#x}");
            }
            continue;
        };
        seen += 1;
        let at = run + (pc - link);
        let there = hw(slot, o).zip(hw(slot, o + 2)).and_then(|(a, b)| long_branch(at, a, b));
        let want = if own.contains(&to) { to - link + run } else { to };
        ensure!(
            there == Some(want),
            "the branch at {pc:#x} leads to {} at {at:#x}, the linker's to {want:#x}",
            there.map_or("nowhere".into(), |t| format!("{t:#x}"))
        );
        // The same kind of branch: `BL` stays `BL`.
        ensure!(
            hw(slot, o + 2).is_some_and(|x| (x ^ b) & 0xD000 == 0),
            "the branch at {pc:#x} changed its kind"
        );
        anew += u32::from(left[o..o + 4] != linked[o..o + 4]);
        left[o..o + 4].copy_from_slice(&linked[o..o + 4]);
    }
    if let Some(o) = left.iter().zip(linked).position(|(x, y)| x != y) {
        bail!("the slot differs from the ELF at {:#x}, which is no branch", link + o as u32);
    }
    if let Some(o) = slot[linked.len()..].iter().position(|&x| x != 0xFF) {
        bail!("bytes behind the bank at {link:#x}: {:#x}", link + (linked.len() + o) as u32);
    }
    Ok((seen, anew))
}

fn graph(elf: &Path, map: &Path) -> Result<Graph> {
    Graph::load(elf, linkmap::parse(&std::fs::read_to_string(map)?)?)
}

/// The first part, over a built image.
fn check_slot(bin: &str) -> Result<String> {
    let a = artefacts(bin);
    let g = graph(&a.elf, &a.map)?;
    let slot = std::fs::read(&a.yfw).with_context(|| format!("read {}", a.yfw.display()))?;
    let h = SlotHeader::from_bytes(slot.get(..HEADER_SIZE).context("no slot header")?)
        .map_err(|e| anyhow::anyhow!("slot header: {e:?}"))?;
    let elf = std::fs::read(&a.elf)?;
    let f = object::File::parse(&*elf)?;
    let run = code_page_va(u32::from(h.bank_first));
    let mut store = h.pages_off + (h.code_pages + h.rodata_pages) * PAGE_SIZE;
    let (mut banks, mut all, mut new) = (0, 0, 0);
    for (b, &pages) in h.bank_pages.iter().enumerate() {
        let sec = f.section_by_name(&banks::section_name(b));
        let linked = match &sec {
            Some(s) => s.data()?,
            None => &[],
        };
        ensure!(
            linked.len().div_ceil(PAGE_SIZE as usize) == usize::from(pages),
            "bank {b}: {} B linked, {pages} pages in the slot",
            linked.len()
        );
        if pages == 0 {
            continue;
        }
        ensure!(pages <= h.bank_window, "bank {b}: {pages} pages, the window has {}", h.bank_window);
        let link = orpheus_pager::bank_va(b as u32);
        let end = store + u32::from(pages) * PAGE_SIZE;
        let data = slot.get(store as usize..end as usize).context("the slot ends inside a bank")?;
        let code = (0..g.nodes.len())
            .filter(|&n| {
                g.kinds[n] == Kind::Code
                    && matches!(orpheus_pager::Page::of(g.nodes[n].addr), Some(orpheus_pager::Page::Bank(o, _)) if usize::from(o) == b)
            })
            .flat_map(|n| g.instructions(n))
            .map(|(pc, _, _)| pc);
        let (n, m) = compare(link, run, linked, data, code)?;
        (banks, all, new) = (banks + 1, all + n, new + m);
        store = end;
    }
    let end = store as usize + crate::overlay::in_slot(&a.elf, &slot, &h)?;
    ensure!(end == slot.len(), "{} B behind the last bank and the overlay", slot.len() - end);
    if banks == 0 {
        return Ok("no banks".into());
    }
    Ok(format!(
        "{banks} banks as linked, {all} long branches lead where the linker's do ({new} encoded anew)"
    ))
}

/// What `bankrun.py` needs to know of an image.
fn plan(dir: &Path, bin: &str, banked: bool) -> Result<Value> {
    let p = |ext: &str| dir.join(format!("{bin}.{ext}"));
    let g = graph(&p("elf"), &p("map"))?;
    let mut code: Vec<(u32, String)> = (0..g.nodes.len())
        .filter(|&n| g.kinds[n] == Kind::Code)
        .flat_map(|n| g.nodes[n].symbols.iter().map(|s| (s.addr & !1, demangle(&s.name))))
        .collect();
    code.sort_unstable();
    let find = |pat: &str| {
        code.iter()
            .find(|(_, n)| rules::symbol_matches(pat, n))
            .map(|&(a, _)| a)
            .with_context(|| format!("`{pat}` is not in {}", p("elf").display()))
    };
    let mut symbols = serde_json::Map::new();
    symbols.insert("main".into(), find("main")?.into());
    symbols.insert("run".into(), find("atj2157_hal::executor::MainExecutor>::run*")?.into());
    symbols.insert("reboot".into(), find("atj2157_hal::wdt::reboot_after_fault")?.into());
    if banked {
        for (k, name) in REAL {
            let a = find(name)?;
            ensure!(
                matches!(orpheus_pager::Page::of(a), Some(orpheus_pager::Page::Bank(..))),
                "`{name}` is in no bank any more: name another function of that bank (REAL, bankrun.py)"
            );
            symbols.insert(k.into(), a.into());
        }
    }
    let within = |f: &dyn Fn(orpheus_pager::Page) -> bool| {
        let mut v: Vec<u32> =
            code.iter().map(|&(a, _)| a).filter(|&a| orpheus_pager::Page::of(a).is_some_and(f)).collect();
        v.dedup();
        v
    };
    Ok(json!({
        "slot": p("yfw"),
        "symbols": symbols,
        "functions": within(&|p| matches!(p, orpheus_pager::Page::Bank(..))),
        "common": within(&|p| matches!(p, orpheus_pager::Page::Code(_))),
    }))
}

/// The Python with Unicorn, if there is one.
fn python(given: Option<String>) -> Option<String> {
    let p = given.or_else(|| std::env::var(PYTHON).ok()).unwrap_or_else(|| "python3".into());
    let ok = Command::new(&p)
        .args(["-c", "import unicorn"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(p)
}

fn emulate(python: &str, args: &mut Args) -> Result<String> {
    let mut plan_all = json!({ "banked": plan(&out_dir(), "firmware", true)?, "seed": 1, "rounds": 60 });
    for k in ["seed", "rounds"] {
        if let Some(v) = args.value(k) {
            plan_all[k] = num(&v)?.into();
        }
    }
    let other = args.value("unbanked").map(PathBuf::from);
    if let Some(d) = &other {
        plan_all["unbanked"] = plan(d, "firmware", false)?;
    }
    let at = out_dir().join("bank-run.json");
    std::fs::write(&at, serde_json::to_vec(&plan_all)?)?;
    run(Command::new(python).arg(root().join("tools/bankrun/bankrun.py")).arg(&at))?;
    Ok(format!("emulated run passed{}", if other.is_some() { ", with the other slot" } else { "" }))
}

/// The gate's two steps; the second is `None` without Unicorn.
pub fn gate_steps() -> (Result<String>, Option<Result<String>>) {
    let ran = python(None).map(|p| emulate(&p, &mut Args::from_vec(vec![])));
    (check_slot("firmware"), ran)
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let slot = check_slot("firmware")?;
    log(&format!("  {slot}"));
    if args.flag("static") {
        return Ok(slot);
    }
    let Some(p) = python(args.value("python")) else {
        bail!(
            "{slot}; the emulated run did NOT run: no Unicorn (docs/dev/how-to/bank-run.md; its Python is named in {PYTHON})"
        );
    };
    Ok(format!("{slot}; {}", emulate(&p, args)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: u32 = 0x40_0000;
    const RUN: u32 = 0x2E_0000;

    fn bytes(h: &[u16]) -> Vec<u8> {
        h.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// `BL` to `to` as it is encoded at `pc`.
    fn bl(pc: u32, to: u32) -> [u16; 2] {
        let (a, b) = thumb::with_target(pc, to, 0xF000, 0xD000).unwrap();
        [a, b]
    }

    /// A bank of `BL` into the common code, `BL` within the bank, `NOP`,
    /// `BX LR`, as linked and as it must be in the slot.
    fn bank() -> (Vec<u8>, Vec<u8>, [u32; 4]) {
        let at = |base: u32, common: u32| {
            let (x, y) = (bl(base, common), bl(base + 4, base + 8));
            bytes(&[x[0], x[1], y[0], y[1], 0xBF00, 0x4770])
        };
        (at(LINK, 0x20_1000), at(RUN, 0x20_1000), [LINK, LINK + 4, LINK + 8, LINK + 10])
    }

    #[test]
    fn a_bank_as_pagelink_writes_it_passes() {
        let (linked, mut slot, pcs) = bank();
        slot.resize(0x2000, 0xFF);
        assert_eq!(compare(LINK, RUN, &linked, &slot, pcs.into_iter()).unwrap(), (2, 1));
    }

    #[test]
    fn what_differs_from_the_elf_is_found() {
        let (linked, slot, pcs) = bank();
        let e = |s: &[u8]| compare(LINK, RUN, &linked, s, pcs.into_iter()).unwrap_err().to_string();
        // Not encoded anew: leads elsewhere when it runs.
        assert!(e(&linked).contains("leads to"), "{}", e(&linked));
        // Another function's start is still the wrong one.
        let mut s = slot.clone();
        s[..4].copy_from_slice(&bytes(&bl(RUN, 0x20_1100)));
        assert!(e(&s).contains("0x201100"));
        // `B.W` for `BL`: the same target, no return.
        let mut s = slot.clone();
        s[3] &= !0x40;
        assert!(e(&s).contains("changed its kind"), "{}", e(&s));
        // Any other byte, and bytes behind the bank.
        let mut s = slot.clone();
        s[8] ^= 1;
        assert!(e(&s).contains("no branch"));
        let mut s = slot.clone();
        s.push(0);
        assert!(e(&s).contains("behind the bank"));
        assert!(e(&slot[..4]).contains("in the slot"));
    }

    /// A 16-bit branch out of the bank has the same bytes in both places.
    #[test]
    fn a_short_branch_out_of_the_bank_is_found() {
        let d = bytes(&[0xE7F0, 0xBF00]);
        assert!(
            compare(LINK, RUN, &d, &d, [LINK].into_iter())
                .unwrap_err()
                .to_string()
                .contains("leaves its bank")
        );
    }
}
