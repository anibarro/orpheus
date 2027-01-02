//! Code banks at link time (docs/plan/02-architecture.md §3.7): which paged
//! code goes into which bank, the branches that leave a bank, and the
//! checks and numbers of the build report.
//!
//! A bank is linked at `orpheus_pager::bank_va(b)`, where nothing is ever
//! mapped, and runs in the bank window (the end of the code window). An
//! absolute reference (`ABS32`, `MOVW`/`MOVT`) means the link address
//! everywhere and stays. A branch is relative to where it runs: one that
//! leaves its bank is encoded again for the window in the page store
//! ([`patch`]); one that stays in it is right as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use object::{Object, ObjectSection, RelocationFlags};
use orpheus_pager::{Banks, MAX_BANK_PAGES, MAX_BANKS, MAX_CODE_PAGES, PAGE_SIZE, bank_va, code_page_va};
use serde::{Deserialize, Serialize};

use crate::linkgraph::{Graph, Kind};
use crate::pagelink::Place;
use crate::rules::{Cluster, Patterns, Rules};
use crate::thumb::{self, rel};

/// Output section of bank `b`.
pub fn section_name(b: usize) -> String {
    format!(".pb_b{b}")
}

/// `[bin.NAME.banks]` of `resident.toml`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankRules {
    /// Pages at the end of the code window that the banks share.
    pub window_pages: u32,
    /// Never in a bank, whatever names or reaches it: small functions that
    /// common code calls often (per row, per character, per key) or that
    /// bank code calls through a pointer in a loop (`dyn`): a call through
    /// a link address costs a fault even with its bank in the window.
    #[serde(default)]
    pub common: Vec<String>,
    #[serde(default)]
    pub bank: Vec<BankRule>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankRule {
    pub name: String,
    pub symbols: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// What lies at the start of the bank, in this order: code that calls
    /// itself in turns, so that it shares no line of the cache (`xtask
    /// per-step`). Each must match, unless it starts with `?`.
    #[serde(default)]
    pub first: Vec<String>,
}

/// One bank as assigned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bank {
    pub name: String,
    /// (node, offset), in the order of the offsets.
    pub code: Vec<(usize, u32)>,
    pub size: u32,
    /// Bytes named by the rules, and bytes that only they reach.
    pub named: u32,
    pub absorbed: u32,
}

/// Why paged code node `n` cannot run in a bank.
fn refused(g: &Graph, n: usize, hot: &[Cluster], window: u32) -> Option<&'static str> {
    let s = &g.nodes[n];
    if s.size > window {
        Some("larger than the bank window")
    } else if hot.iter().any(|c| c.rank(s).is_some()) {
        Some("in a hot.toml cluster")
    } else if keeps_own_address(&g.instructions(n)) {
        Some("computes an address in itself (ADR) that is not a branch table's")
    } else {
        None
    }
}

/// Whether a function (its [`Graph::instructions`]) computes an address
/// from PC that may outlive the bank's stay in the window (`ADR`, `ADD Rd,
/// PC`, `MOV Rd, PC`): it would be a run address, which means another bank's
/// bytes later. The address of the function's own branch table is no such
/// address: no source text can name the table, only the compiler's `TBB`/
/// `TBH` uses it, and this function runs with its bank in the window. Either
/// the branch reads through the register close behind (`TBB [Rn, Rm]`), or
/// it is a `TBB [PC, Rm]` whose table starts at that address (LLVM leaves
/// the `ADR` in when it shortens the branch).
fn keeps_own_address(code: &[(u32, u16, u16)]) -> bool {
    let table = |at: u32| {
        code.iter().any(|&(pc, a, b)| crate::linkgraph::table_branch(a, b) && a & 15 == 15 && pc + 4 == at)
    };
    code.iter().enumerate().any(|(i, &(pc, a, b))| {
        let (rd, at) = if a & 0xF800 == 0xA000 {
            ((a >> 8) & 7, ((pc + 4) & !3) + u32::from(a & 0xFF) * 4)
        } else if (a & 0xFBFF == 0xF20F || a & 0xFBFF == 0xF2AF) && b & 0x8000 == 0 {
            ((b >> 8) & 15, thumb::adr_w_target(pc, a, b))
        } else {
            return thumb::insn_len(a) == 2 && (a & 0xFF78 == 0x4478 || a & 0xFF78 == 0x4678);
        };
        !table(at)
            && !code[i + 1..]
                .iter()
                .take(6)
                .any(|&(_, x, y)| crate::linkgraph::table_branch(x, y) && x & 15 == rd)
    })
}

/// Assign paged code to the banks of `rules` and take it out of `places`
/// ([`Place::Bank`]). A function belongs to the first bank whose patterns
/// name it; one that nothing but one bank's code reaches joins that bank.
/// What two banks, or a bank and the rest, reach stays common code: a
/// call into a bank costs, a call out of one does not.
///
/// The names in a bank must fit the window; what joined them goes back to
/// the common code, largest first, until the bank fits.
pub fn assign(
    g: &Graph,
    places: &mut [Place],
    rules: &Rules,
    hot: &[Cluster],
) -> Result<(Vec<Bank>, Vec<String>)> {
    let conf = &rules.banks;
    let mut warnings = Vec::new();
    if conf.bank.is_empty() {
        return Ok((Vec::new(), warnings));
    }
    if conf.window_pages == 0 || conf.window_pages > MAX_BANK_PAGES || conf.bank.len() > MAX_BANKS {
        bail!("banks: window_pages must be 1–{MAX_BANK_PAGES}, at most {MAX_BANKS} banks");
    }
    let window = conf.window_pages * PAGE_SIZE;
    let paged = |n: usize| g.kinds[n] == Kind::Code && matches!(places[n], Place::Paged(_));
    let pats: Vec<Patterns> = conf
        .bank
        .iter()
        .map(|b| Patterns { symbols: b.symbols.clone(), exclude: b.exclude.clone(), ..Patterns::default() })
        .collect();
    let common = Patterns { symbols: conf.common.clone(), ..Patterns::default() };
    let mut owner: Vec<Option<usize>> = vec![None; g.nodes.len()];
    let mut able = vec![false; g.nodes.len()];
    for n in (0..g.nodes.len()).filter(|&n| paged(n) && common.select(&g.nodes[n]).is_none()) {
        let named = pats.iter().position(|p| p.select(&g.nodes[n]).is_some());
        match refused(g, n, hot, window) {
            None => {
                able[n] = true;
                owner[n] = named;
            }
            Some(why) => {
                if let Some(b) = named {
                    warnings.push(format!(
                        "{} ({} B) is named in bank {} but stays common: {why}",
                        g.label(n),
                        g.nodes[n].size,
                        conf.bank[b].name
                    ));
                }
            }
        }
    }
    // Reach without entering named code: from everything that is neither
    // named nor could join a bank or be part of its data, and per bank.
    let reach = |from: Vec<usize>| {
        let mut seen = vec![false; g.nodes.len()];
        let mut todo = from;
        while let Some(n) = todo.pop() {
            if std::mem::replace(&mut seen[n], true) {
                continue;
            }
            todo.extend(g.edges[n].iter().copied().filter(|&m| !seen[m] && owner[m].is_none()));
        }
        seen
    };
    let by_bank: Vec<Vec<bool>> = (0..conf.bank.len())
        .map(|b| reach((0..g.nodes.len()).filter(|&n| owner[n] == Some(b)).collect()))
        .collect();
    // What no bank reaches is a start of its own, with everything that
    // cannot join (resident code, clusters, RAM).
    let rest = reach(
        (0..g.nodes.len())
            .filter(|&n| {
                owner[n].is_none()
                    && ((g.kinds[n] == Kind::Code && !able[n])
                        || g.kinds[n] == Kind::Ram
                        || by_bank.iter().all(|r| !r[n]))
            })
            .collect(),
    );
    let mut joined: Vec<Vec<usize>> = vec![Vec::new(); conf.bank.len()];
    for n in (0..g.nodes.len()).filter(|&n| able[n] && owner[n].is_none() && !rest[n]) {
        let mut banks = (0..conf.bank.len()).filter(|&b| by_bank[b][n]);
        if let (Some(b), None) = (banks.next(), banks.next()) {
            joined[b].push(n);
        }
    }
    let mut out = Vec::new();
    for (b, rule) in conf.bank.iter().enumerate() {
        let named: Vec<usize> = (0..g.nodes.len()).filter(|&n| owner[n] == Some(b)).collect();
        let first: Vec<Patterns> = rule
            .first
            .iter()
            .map(|p| Patterns { symbols: vec![p.trim_start_matches('?').into()], ..Patterns::default() })
            .collect();
        let turn =
            |n: usize| first.iter().position(|p| p.select(&g.nodes[n]).is_some()).unwrap_or(first.len());
        // Smallest last, so that the largest leaves first.
        let mut join = std::mem::take(&mut joined[b]);
        join.sort_by_key(|&n| (g.nodes[n].size, n));
        let bank = loop {
            let mut all: Vec<usize> = named.iter().chain(&join).copied().collect();
            all.sort_by_key(|&n| (turn(n), g.nodes[n].addr, n));
            let (mut code, mut cur) = (Vec::new(), 0u32);
            for n in all {
                let s = &g.nodes[n];
                cur = cur.next_multiple_of(s.align.max(1));
                code.push((n, cur));
                cur += s.size;
            }
            if cur <= window {
                let bytes = |v: &[usize]| v.iter().map(|&n| g.nodes[n].size).sum();
                break Bank {
                    name: rule.name.clone(),
                    code,
                    size: cur,
                    named: bytes(&named),
                    absorbed: bytes(&join),
                };
            }
            if join.pop().is_none() {
                bail!(
                    "bank {} needs {cur} B, the bank window holds {window} B: split it (resident.toml)",
                    rule.name
                );
            }
        };
        // A bank of a feature that is not in this build takes no number.
        if bank.code.is_empty() {
            continue;
        }
        for (p, name) in first.iter().zip(&rule.first).filter(|x| !x.1.starts_with('?')) {
            if !bank.code.iter().any(|&(n, _)| p.select(&g.nodes[n]).is_some()) {
                bail!("bank {}: `first` names {name}, which is not in it", rule.name);
            }
        }
        for &(n, _) in &bank.code {
            places[n] = Place::Bank(bank.name.clone());
        }
        out.push(bank);
    }
    Ok((out, warnings))
}

/// The pager's description of `banks`; none without banks.
pub fn map(banks: &[Bank], rules: &BankRules) -> Banks {
    let mut m = Banks::default();
    if !banks.is_empty() {
        m.first = (MAX_CODE_PAGES - rules.window_pages) as u8;
        m.pages = rules.window_pages as u8;
        for (s, b) in m.size.iter_mut().zip(banks) {
            *s = b.size.div_ceil(PAGE_SIZE) as u8;
        }
    }
    m
}

/// Where bank code runs: the first byte of the bank window.
fn run_base(map: &Banks) -> u32 {
    code_page_va(u32::from(map.first))
}

fn hw(d: &[u8], off: usize) -> Option<u16> {
    d.get(off..off + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

/// Encode the branches that leave their bank for where they run. `code`
/// is each bank's linked bytes. Every other relocation in a bank must be
/// one that means the same at the run address. Returns how many branches.
pub fn patch(elf: &Path, map: &Banks, code: &mut BTreeMap<usize, Vec<u8>>) -> Result<u32> {
    let bytes = std::fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    let f = object::File::parse(&*bytes)?;
    let mut done = 0;
    for (&b, data) in code.iter_mut() {
        let name = section_name(b);
        let sec = f.section_by_name(&name).with_context(|| format!("no section {name}"))?;
        let base = bank_va(b as u32);
        let sites = sec.relocations().map(|(at, r)| match r.flags() {
            RelocationFlags::Elf { r_type } => Ok((u32::try_from(at)?, r_type)),
            _ => bail!("{name}: a relocation that is not ELF's"),
        });
        done += patch_bank(&name, base, run_base(map), data, sites)?;
    }
    Ok(done)
}

fn patch_bank(
    name: &str,
    base: u32,
    run: u32,
    data: &mut [u8],
    sites: impl Iterator<Item = Result<(u32, u32)>>,
) -> Result<u32> {
    let mut done = 0;
    let own = base..base + data.len() as u32;
    for site in sites {
        let (place, ty) = site?;
        if matches!(
            ty,
            rel::NONE
                | rel::V4BX
                | rel::ABS32
                | rel::TARGET1
                | rel::PREL31
                | rel::THM_MOVW_ABS_NC
                | rel::THM_MOVT_ABS
        ) {
            continue;
        }
        let off = place.checked_sub(base).context("relocation before its bank")? as usize;
        let (Some(a), h2) = (hw(data, off), hw(data, off + 2).unwrap_or(0)) else {
            bail!("{name}: relocation at {place:#x} outside the bank")
        };
        let target = match ty {
            rel::THM_CALL | rel::THM_JUMP24 => thumb::bl_target(place, a, h2),
            rel::THM_JUMP19 => thumb::bcond_w_target(place, a, h2),
            rel::THM_JUMP11 => thumb::b16_target(place, a),
            rel::THM_JUMP8 => thumb::bcond16_target(place, a),
            rel::THM_PC8 => thumb::ldr16_lit_target(place, a),
            rel::THM_PC12 => thumb::ldr_w_lit_target(place, a, h2),
            rel::THM_ALU_PREL_11_0 => thumb::adr_w_target(place, a, h2),
            _ => bail!("{name}: relocation type {ty} at {place:#x} is not known to work in a bank"),
        };
        if own.contains(&target) {
            continue;
        }
        if !matches!(ty, rel::THM_CALL | rel::THM_JUMP24) {
            bail!("{name}: relocation type {ty} at {place:#x} leaves the bank (to {target:#x})");
        }
        let Some((a, h2)) = thumb::with_target(run + (place - base), target, a, h2) else {
            bail!("{name}: the branch at {place:#x} cannot reach {target:#x} from the bank window")
        };
        data[off..off + 2].copy_from_slice(&a.to_le_bytes());
        data[off + 2..off + 4].copy_from_slice(&h2.to_le_bytes());
        done += 1;
    }
    Ok(done)
}

/// Whether a function starts at `addr`: a code section's first byte or a
/// symbol in one (a library's section may hold several functions).
fn starts_function(g: &Graph, addr: u32) -> bool {
    g.node_at(addr).is_some_and(|n| {
        let s = &g.nodes[n];
        g.kinds[n] == Kind::Code && (s.addr == addr || s.symbols.iter().any(|y| y.addr & !1 == addr))
    })
}

/// Whether `t` is a link address of bank `b` itself: from its own code a
/// call must stay in the window (through the link address it would work,
/// at the price of a fault). Another bank's is a change of bank.
fn own_link(b: u8, t: u32) -> bool {
    match orpheus_pager::Page::of(t) {
        Some(orpheus_pager::Page::Bank(o, _)) => o == b,
        _ => orpheus_pager::PagerCore::is_far(t),
    }
}

/// Decode every long branch of the banks as it runs, from the bytes of the
/// page store and without the relocations [`patch`] used: each must lead
/// into its own function or to the start of one. Also: nothing else may
/// be linked where the banks run. Returns how many branches.
pub fn verify(g: &Graph, map: &Banks, code: &BTreeMap<usize, Vec<u8>>) -> Result<u32> {
    let run = run_base(map);
    let window = run..run + u32::from(map.pages) * PAGE_SIZE;
    if map.pages > 0
        && let Some(n) = (0..g.nodes.len()).find(|&n| {
            let s = &g.nodes[n];
            s.addr < window.end && s.addr + s.size > window.start
        })
    {
        bail!("{} at {:#x} is linked in the bank window", g.label(n), g.nodes[n].addr);
    }
    let mut seen = 0;
    for n in 0..g.nodes.len() {
        let s = &g.nodes[n];
        let Some(orpheus_pager::Page::Bank(b, _)) = orpheus_pager::Page::of(s.addr) else { continue };
        let base = bank_va(u32::from(b));
        let data = code.get(&usize::from(b)).with_context(|| format!("no code of bank {b}"))?;
        for (pc, _, _) in g.instructions(n) {
            let off = (pc - base) as usize;
            let (Some(a), Some(h2)) = (hw(data, off), hw(data, off + 2)) else { continue };
            if a & 0xF800 != 0xF000 || h2 & 0x8000 == 0 {
                continue;
            }
            let at = run + (pc - base);
            let t = match h2 & 0xD000 {
                0xD000 | 0x9000 => thumb::bl_target(at, a, h2),
                0x8000 if (a >> 6) & 15 < 14 => thumb::bcond_w_target(at, a, h2),
                0xC000 => bail!("{}: BLX to ARM state at {pc:#x}", g.label(n)),
                _ => continue,
            };
            seen += 1;
            let link = if window.contains(&t) { t - run + base } else { t };
            let ok = (s.addr..s.addr + s.size).contains(&link) || starts_function(g, link);
            if !ok || (!window.contains(&t) && own_link(b, t)) {
                bail!("{}: the branch at {pc:#x} leads to {t:#x} when it runs", g.label(n));
            }
        }
    }
    Ok(seen)
}

/// Direct calls from one bank into another: each is a change of bank there
/// and back, which nobody may notice in a loop. A warning each.
pub fn cross_calls(g: &Graph) -> Vec<String> {
    let bank = |n: usize| match orpheus_pager::Page::of(g.nodes[n].addr) {
        Some(orpheus_pager::Page::Bank(b, _)) if g.kinds[n] == Kind::Code => Some(b),
        _ => None,
    };
    let mut out = BTreeSet::new();
    for from in 0..g.nodes.len() {
        let Some(a) = bank(from) else { continue };
        for &(to, _) in &g.calls[from] {
            if bank(to).is_some_and(|b| b != a) {
                out.insert(format!(
                    "{} calls {} in another bank: a change of bank each time (if often: [banks] common)",
                    g.label(from),
                    g.label(to)
                ));
            }
        }
    }
    out.into_iter().collect()
}

/// A bank in `layout.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BankInfo {
    pub name: String,
    pub va: u32,
    pub bytes: u32,
    pub pages: u32,
    /// Bytes named by `resident.toml`, bytes only they reach, bytes free.
    pub named: u32,
    pub absorbed: u32,
    pub free: u32,
    /// Direct calls into this bank: pairs of functions, by where the caller
    /// is (`common`, `resident`, a bank's name).
    pub calls_from: BTreeMap<String, u32>,
    /// Functions of this bank that code or data outside it refers to: the
    /// places where the bank changes. With who refers to them.
    pub entries: BTreeMap<String, Vec<String>>,
    /// Functions of this bank whose address a table holds (`dyn`): every
    /// call through one costs a fault, from this bank's code too. None of
    /// them may run per row or per character ([`BankRules::common`]).
    #[serde(default)]
    pub pointers: BTreeSet<String>,
}

/// The build report's part: `g` is the final link.
pub fn report(g: &Graph, banks: &[Bank], rules: &BankRules) -> Vec<BankInfo> {
    let place = |n: usize| match orpheus_pager::Page::of(g.nodes[n].addr) {
        Some(orpheus_pager::Page::Bank(b, _)) => banks[usize::from(b)].name.clone(),
        Some(_) => "common".into(),
        None => "resident".into(),
    };
    let mut out: Vec<BankInfo> = banks
        .iter()
        .enumerate()
        .map(|(b, k)| BankInfo {
            name: k.name.clone(),
            va: bank_va(b as u32),
            bytes: k.size,
            pages: k.size.div_ceil(PAGE_SIZE),
            named: k.named,
            absorbed: k.absorbed,
            free: rules.window_pages * PAGE_SIZE - k.size,
            ..BankInfo::default()
        })
        .collect();
    let bank_of = |n: usize| match orpheus_pager::Page::of(g.nodes[n].addr) {
        Some(orpheus_pager::Page::Bank(b, _)) if g.kinds[n] == Kind::Code => Some(usize::from(b)),
        _ => None,
    };
    for from in 0..g.nodes.len() {
        for to in g.calls[from].iter().map(|&(t, _)| t).collect::<BTreeSet<_>>() {
            if let Some(b) = bank_of(to)
                && bank_of(from) != Some(b)
            {
                *out[b].calls_from.entry(place(from)).or_default() += 1;
            }
        }
        for &to in &g.edges[from] {
            if let Some(b) = bank_of(to)
                && g.kinds[from] != Kind::Code
            {
                out[b].pointers.insert(g.label(to));
            }
            if let Some(b) = bank_of(to)
                && bank_of(from) != Some(b)
            {
                out[b].entries.entry(g.label(to)).or_default().push(g.label(from));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linkmap::{InputSection, MapSymbol};
    use crate::pagelink::{classify, resolve_roots};

    fn node(out: &str, name: &str, size: u32) -> InputSection {
        InputSection {
            out: out.into(),
            file: "/x/a.o".into(),
            name: format!("{out}.{name}"),
            addr: 0,
            size,
            align: 4,
            symbols: vec![MapSymbol { addr: 1, size, name: name.into() }],
        }
    }

    fn rules(extra: &str) -> Rules {
        Rules::parse(
            &format!(
                r#"
roots = ["root"]
[bin.t.banks]
window_pages = 2
[[bin.t.banks.bank]]
name = "books"
symbols = ["books::*"]
exclude = ["books::poll"]
[[bin.t.banks.bank]]
name = "absent"
symbols = ["not_built::*"]
[[bin.t.banks.bank]]
name = "games"
symbols = ["games::*"]
{extra}"#
            ),
            "t",
        )
        .unwrap()
    }

    fn placed(g: &Graph, r: &Rules, hot: &[Cluster]) -> (Vec<Place>, Vec<Bank>, Vec<String>) {
        let (mut p, _) = classify(g, r, &resolve_roots(g, r));
        let (b, w) = assign(g, &mut p, r, hot).unwrap();
        (p, b, w)
    }

    fn members(g: &Graph, b: &Bank) -> Vec<String> {
        b.code.iter().map(|&(n, _)| g.label(n)).collect()
    }

    #[test]
    fn a_branch_tables_address_stays_in_the_function() {
        // `Js::outs` as linked: addw r1, pc, #4; tbb [pc, r0]; the table.
        let own = [(0x3A_B438, 0xF20F, 0x0104), (0x3A_B43C, 0xE8DF, 0xF000)];
        assert!(!keeps_own_address(&own));
        // Hoisted out of a loop, the branch far behind or before.
        let mut far = vec![(0x26_2376, 0xF20F, 0x0112)];
        far.extend((0..6).map(|i| (0x26_237A + 2 * i, 0xBF00, 0)));
        far.push((0x26_2386, 0xE8DF, 0xF010));
        assert!(!keeps_own_address(&far));
        // Another address than the table's, or no branch there.
        assert!(keeps_own_address(&[(0x3A_B438, 0xF20F, 0x0108), (0x3A_B43C, 0xE8DF, 0xF000)]));
        assert!(keeps_own_address(&[(0x3A_B438, 0xF20F, 0x0104), (0x3A_B43C, 0xBF00, 0)]));
        // The short form: adr r1, #4 at a multiple of four.
        assert!(!keeps_own_address(&[(0x1000, 0xA101, 0), (0x1002, 0xBF00, 0), (0x1004, 0xE8DF, 0xF000)]));
        assert!(keeps_own_address(&[(0x1000, 0xA102, 0), (0x1002, 0xBF00, 0), (0x1004, 0xE8DF, 0xF000)]));
        // `TBB [Rn, Rm]` through the register; another register's.
        assert!(!keeps_own_address(&[(0x1000, 0xA110, 0), (0x1002, 0xE8D1, 0xF000)]));
        assert!(keeps_own_address(&[(0x1000, 0xA110, 0), (0x1002, 0xE8D2, 0xF000)]));
        // `add r1, pc`.
        assert!(keeps_own_address(&[(0x1000, 0x4479, 0)]));
    }

    /// PG-4, 2026-12-26: a bank's code lay in the link's order, and two
    /// functions of the reader that call each other 32 KiB apart.
    #[test]
    fn first_is_at_the_start_of_the_bank_in_its_order() {
        let g = sample();
        let first = |f: &str| rules(&format!("first = [{f}]"));
        // (The last bank of `rules` is `games`.)
        let r = first("\"games::draw\"");
        assert_eq!(placed(&g, &r, &[]).1[1].code[0].1, 0);
        let mut r = rules("");
        let names = |r: &Rules| members(&g, &placed(&g, r, &[]).1[0]);
        let usual = names(&r);
        assert!(usual.len() >= 2 && usual[0] == "books::draw", "{usual:?}");
        r.banks.bank[0].first = vec!["only_books".into(), "?gone".into()];
        let now = names(&r);
        assert_eq!(now[..2], ["only_books".to_string(), "books::draw".into()]);
        assert_eq!(now.len(), usual.len());
        let code = &placed(&g, &r, &[]).1[0].code;
        assert!(code.windows(2).all(|w| w[1].1 >= w[0].1 + g.nodes[w[0].0].size));
        r.banks.bank[0].first.push("gone".into());
        let (mut p, _) = classify(&g, &r, &resolve_roots(&g, &r));
        assert!(assign(&g, &mut p, &r, &[]).unwrap_err().to_string().contains("`first` names gone"));
    }

    /// 0 root, 1 ui, 2 books::draw, 3 only_books, 4 shared by both banks,
    /// 5 used by a bank and the ui, 6 games::draw, 7 a table of books' that
    /// points to 8, 9 excluded, 10 called by the excluded one only.
    fn sample() -> Graph {
        Graph::from_parts(
            vec![
                node(".text", "root", 40),
                node(".text", "ui", 100),
                node(".text", "books::draw", 5000),
                node(".text", "only_books", 3000),
                node(".text", "both", 200),
                node(".text", "bank_and_ui", 200),
                node(".text", "games::draw", 900),
                node(".rodata", "vtable", 16),
                node(".text", "through_vtable", 60),
                node(".text", "books::poll", 80),
                node(".text", "poll_helper", 90),
            ],
            &[(1, 2), (1, 6), (1, 5), (2, 3), (2, 4), (2, 5), (6, 4), (3, 7), (7, 8), (1, 9), (9, 10)],
        )
    }

    #[test]
    fn a_bank_takes_what_only_it_reaches() {
        let g = sample();
        let (p, b, w) = placed(&g, &rules(""), &[]);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(b.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["books", "games"]);
        assert_eq!(members(&g, &b[0]), ["books::draw", "only_books", "through_vtable"]);
        assert_eq!((b[0].named, b[0].absorbed, b[0].size), (5000, 3060, 8060));
        assert_eq!(members(&g, &b[1]), ["games::draw"]);
        assert_eq!(p[3], Place::Bank("books".into()));
        assert!(matches!(p[0], Place::Resident(_)));
        for n in [1, 4, 5, 9, 10] {
            assert_eq!(p[n], Place::Paged("default".into()), "{}", g.label(n));
        }
        let m = map(&b, &rules("").banks);
        assert_eq!((m.first, m.pages, &m.size[..3]), (126, 2, &[1, 1, 0][..]));
    }

    #[test]
    fn an_overfull_bank_gives_back_the_largest_it_absorbed() {
        let mut g = sample();
        g.nodes[2].size = 13_600;
        let (p, b, _) = placed(&g, &rules(""), &[]);
        assert_eq!(members(&g, &b[0]), ["books::draw", "through_vtable"]);
        assert_eq!(p[3], Place::Paged("default".into()));
        // Named code alone too large: an error that says so.
        let mut g = sample();
        g.nodes[2].size = 16_000;
        g.nodes[6].symbols[0].name = "books::more".into();
        let r = rules("");
        let (mut p, _) = classify(&g, &r, &resolve_roots(&g, &r));
        let e = assign(&g, &mut p, &r, &[]).unwrap_err().to_string();
        assert!(e.contains("bank books needs 16900 B"), "{e}");
    }

    #[test]
    fn common_code_joins_no_bank() {
        let g = sample();
        let mut r = rules("");
        let (_, with, _) = placed(&g, &r, &[]);
        let name = g.nodes[with[0].code[0].0].symbols[0].name.clone();
        r.banks.common = vec![name.clone()];
        let (p, b, w) = placed(&g, &r, &[]);
        assert!(w.is_empty(), "{w:?}");
        let n = g.nodes.iter().position(|s| s.symbols[0].name == name).unwrap();
        assert!(matches!(p[n], Place::Paged(_)));
        assert!(b.iter().all(|b| b.code.iter().all(|c| c.0 != n)));
    }

    #[test]
    fn clusters_and_oversized_code_stay_common_with_a_warning() {
        let mut g = sample();
        g.nodes[2].size = 16_385;
        let hot = Cluster { name: "frame".into(), symbols: vec!["games::*".into()], ..Cluster::default() };
        let (p, b, w) = placed(&g, &rules(""), &[hot]);
        assert!(b.is_empty(), "{b:?}");
        assert!(matches!(p[2], Place::Paged(_)) && matches!(p[6], Place::Paged(_)));
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("larger than the bank window") && w[1].contains("hot.toml"), "{w:?}");
        assert_eq!(map(&b, &rules("").banks), Banks::default());
    }

    /// The branches of a bank, by encoding: out of the bank they are
    /// encoded for the window, inside it they stay.
    /// PG-4, 2026-12-25: the first call from one bank into another
    /// (`test_command` typing on the USB keyboard) failed the link.
    #[test]
    fn a_bank_may_call_another_but_not_itself_by_link_address() {
        assert!(own_link(4, bank_va(4) + 0x3016));
        assert!(!own_link(4, bank_va(3) + 0x8BC0));
        assert!(!own_link(4, code_page_va(3)));
        // The gates belong to nobody's code.
        assert!(own_link(4, orpheus_pager::GATE));
    }

    #[test]
    fn branches_are_encoded_for_where_they_run() {
        let (base, run) = (bank_va(3), code_page_va(112));
        let mut d = Vec::new();
        for (off, t, call) in
            [(0u32, 0x0010_2344u32, true), (4, base + 0x40, true), (8, 0x0020_0010, false), (12, base, false)]
        {
            let blank = if call { (0xF000u16, 0xD000u16) } else { (0xF000, 0x9000) };
            let (a, b) = thumb::with_target(base + off, t, blank.0, blank.1).unwrap();
            assert_eq!(thumb::bl_target(base + off, a, b), t);
            d.extend(a.to_le_bytes());
            d.extend(b.to_le_bytes());
        }
        d.resize(0x80, 0);
        let before = d.clone();
        let sites = [(0, rel::THM_CALL), (4, rel::THM_CALL), (8, rel::THM_JUMP24), (12, rel::THM_JUMP24)];
        let sites = || sites.iter().map(|&(o, t)| Ok((base + o, t))).chain([Ok((base + 0x20, rel::ABS32))]);
        assert_eq!(patch_bank("b", base, run, &mut d, sites()).unwrap(), 2);
        let at = |o: usize| thumb::bl_target(run + o as u32, hw(&d, o).unwrap(), hw(&d, o + 2).unwrap());
        assert_eq!([at(0), at(4), at(8), at(12)], [0x0010_2344, run + 0x40, 0x0020_0010, run]);
        // Call or jump: the kind of branch is kept.
        assert_eq!((hw(&d, 2).unwrap() & 0xD000, hw(&d, 10).unwrap() & 0xD000), (0xD000, 0x9000));
        assert_eq!((&d[4..8], &d[12..]), (&before[4..8], &before[12..]));
        // A short branch or an unknown relocation out of the bank stops the
        // build.
        for ty in [rel::REL32, 999] {
            let e = patch_bank("b", base, run, &mut d, [Ok((base, ty))].into_iter()).unwrap_err();
            assert!(e.to_string().contains("not known to work"), "{e}");
        }
        d[0x30..0x34].copy_from_slice(&[0x3F, 0xF4, 0x00, 0x80]);
        let r = patch_bank("b", base, run, &mut d, [Ok((base + 0x30, rel::THM_JUMP19))].into_iter());
        assert!(r.unwrap_err().to_string().contains("leaves the bank"));
    }
}
