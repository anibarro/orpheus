//! The overlay's part of the page linker (docs/plan/02-architecture.md
//! §3.8): code linked at an address in the mode pool, stored in the slot in
//! a page of its own and copied there while a mode lasts.
//!
//! `resident.toml` names its one entry (`[bin.NAME.overlay]`). What the entry
//! reaches and no other hard root reaches goes with it; what both reach is
//! resident as before. The entry stays a hard root, so `check-resident`
//! follows the overlay's code too: a page or a bank in its reach fails.
//!
//! The section overlaps the pool on purpose, which the linker would refuse:
//! it runs with `--no-check-sections`, and [`check`] looks at every other
//! pair of sections instead. The address follows from the pool's, which only
//! the link shows: `pagelink` links again until both agree.

use std::path::Path;

use anyhow::{Context, Result, bail};
use object::{Object, ObjectSection, ObjectSymbol, SectionFlags, elf::SHF_ALLOC};
use orpheus_pager::overlay::Window;
use orpheus_proto::slot::SlotHeader;
use serde::Deserialize;

use crate::linkgraph::{Graph, Kind};
use crate::pagelink::{Place, merged};
use crate::rules::{Rules, optional_pattern, symbol_matches};

/// The output section.
pub const OUT: &str = ".ovl_uac";
/// Input section of the memory it is lent.
const POOL: &str = ".bss.pool";
/// Largest overlay, and how far into the pool it may end (`firmware::uac`,
/// `CODE`: 5 KiB, and up to 5 KiB - 1 to a place where it fits).
pub const MAX: u32 = 5 * 1024;
pub const REACH: u32 = MAX + 5 * 1024 - 1;

/// `[bin.NAME.overlay]` of `resident.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayRule {
    /// The entry, a symbol pattern that is also one of `roots` (`?`: an
    /// image without it has no overlay).
    pub entry: String,
    /// What it reaches but shares with paged code: resident.
    #[serde(default)]
    pub resident: Vec<String>,
}

/// The overlay as planned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overlay {
    /// (node of pass 1, offset), the entry first.
    pub code: Vec<(usize, u32)>,
    /// A multiple of 4.
    pub size: u32,
}

/// Takes the overlay's functions out of `places` ([`Place::Overlay`]).
pub fn plan(
    g: &Graph,
    places: &mut [Place],
    rules: &Rules,
    roots: &[(String, Vec<usize>)],
) -> Result<Option<Overlay>> {
    let Some(rule) = &rules.overlay else { return Ok(None) };
    let entry_pat = optional_pattern(&rule.entry).1;
    let Some((_, entry)) = roots.iter().find(|(p, _)| p == entry_pat) else {
        if rules.roots.iter().any(|r| optional_pattern(r).1 == entry_pat) {
            return Ok(None);
        }
        bail!("overlay: the entry `{entry_pat}` is not one of the roots of resident.toml");
    };
    let &[entry] = entry.as_slice() else {
        bail!("overlay: `{entry_pat}` matches {} functions, not one", entry.len());
    };
    let others: Vec<usize> =
        roots.iter().filter(|(p, _)| p != entry_pat).flat_map(|(_, v)| v.iter().copied()).collect();
    let (inside, outside) = (g.walk(&[entry]), g.walk(&others));
    let named = |n: usize, pats: &[String]| {
        g.nodes[n].symbols.iter().any(|s| {
            let d = crate::linkgraph::demangle(&s.name);
            pats.iter().any(|p| symbol_matches(optional_pattern(p).1, &d) || optional_pattern(p).1 == s.name)
        })
    };
    let member = |n: usize| {
        g.kinds[n] == Kind::Code
            && inside[n].is_some()
            && outside[n].is_none()
            && !merged(&g.nodes[n])
            && !named(n, &rule.resident)
            && rules.resident.select(&g.nodes[n]).is_none()
    };
    if !member(entry) {
        bail!("overlay: another root reaches the entry {}", g.label(entry));
    }
    let mut code = vec![entry];
    code.extend((0..g.nodes.len()).filter(|&n| n != entry && member(n)));
    // From outside only one function may know of it: the one that binds the
    // entry as the handler.
    let mut binders = Vec::new();
    for n in (0..g.nodes.len()).filter(|n| !code.contains(n)) {
        for &m in g.edges[n].iter().filter(|m| code.contains(m)) {
            if m != entry || g.kinds[n] != Kind::Code || g.calls[n].iter().any(|&(t, _)| t == m) {
                bail!(
                    "overlay: {} refers to {}, which is in memory only while a mode lasts",
                    g.label(n),
                    g.label(m)
                );
            }
            binders.push(n);
        }
    }
    if binders.len() > 1 {
        let who: Vec<String> = binders.iter().map(|&n| g.label(n)).collect();
        bail!("overlay: {} functions take the entry's address, one may: {}", who.len(), who.join(", "));
    }
    let mut o = Overlay::default();
    for n in code {
        let s = &g.nodes[n];
        let at = o.size.next_multiple_of(s.align.max(1));
        o.code.push((n, at));
        o.size = at + s.size;
        places[n] = Place::Overlay;
    }
    o.size = o.size.next_multiple_of(4);
    if o.size > MAX {
        bail!("overlay: {} B, at most {MAX}", o.size);
    }
    Ok(Some(o))
}

/// Where an overlay of `len` bytes lies in a pool at `pool`: on the first
/// 1 KiB step from which it crosses no 8 KiB boundary.
pub fn place(pool: u32, len: u32) -> Result<u32> {
    let first = pool.next_multiple_of(1024);
    (0..8)
        .map(|i| first + 1024 * i)
        .find(|&a| Window::new(a, len).is_some() && a + len <= pool + REACH)
        .with_context(|| {
            format!("overlay: no place for {len} B in the first {REACH} B of the pool at {pool:#x}")
        })
}

/// The value of the symbol `name` in `elf`.
pub fn symbol(elf: &Path, name: &str) -> Result<u32> {
    let data = std::fs::read(elf)?;
    let f = object::File::parse(&*data)?;
    let s = f.symbols().find(|s| s.name() == Ok(name)).with_context(|| format!("no symbol {name}"))?;
    Ok(u32::try_from(s.address())?)
}

/// (name, address, bytes) of every section with memory of its own.
fn allocated(elf: &Path) -> Result<Vec<(String, u32, u32)>> {
    let data = std::fs::read(elf)?;
    let f = object::File::parse(&*data)?;
    let mut v = Vec::new();
    for s in f.sections() {
        let alloc =
            matches!(s.flags(), SectionFlags::Elf { sh_flags } if sh_flags & u64::from(SHF_ALLOC) != 0);
        if alloc && s.size() > 0 {
            v.push((s.name()?.to_string(), u32::try_from(s.address())?, u32::try_from(s.size())?));
        }
    }
    Ok(v)
}

fn overlap(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 < b.0.saturating_add(b.1) && b.0 < a.0.saturating_add(a.1)
}

/// Every pair of sections but the overlay and the pool's section: the
/// linker does not look (`--no-check-sections`).
fn overlaps(sections: &[(String, u32, u32)]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, a) in sections.iter().enumerate() {
        for b in &sections[i + 1..] {
            let expected = |x: &str, y: &str| x == OUT && y == ".bss";
            if overlap((a.1, a.2), (b.1, b.2)) && !expected(&a.0, &b.0) && !expected(&b.0, &a.0) {
                out.push(format!("{} at {:#x} and {} at {:#x}", a.0, a.1, b.0, b.1));
            }
        }
    }
    out
}

/// The overlay in the slot image against the ELF: address, bytes, CRC and
/// the rest of its page. Returns what it takes there (0: there is none).
pub fn in_slot(elf: &Path, slot: &[u8], h: &SlotHeader) -> Result<usize> {
    let data = std::fs::read(elf)?;
    let f = object::File::parse(&*data)?;
    let sec = f.section_by_name(OUT);
    let Some(at) = h.overlay_off() else {
        return if sec.is_some() { bail!("the ELF has {OUT}, the slot has none") } else { Ok(0) };
    };
    let sec = sec.with_context(|| format!("the slot has an overlay, the ELF no {OUT}"))?;
    let (at, code, page) = (at as usize, sec.data()?, orpheus_pager::PAGE_SIZE as usize);
    let stored = slot.get(at..at + page).context("the slot ends inside the overlay")?;
    if (u64::from(h.overlay_addr), h.overlay_len as usize) != (sec.address(), code.len())
        || !stored.starts_with(code)
        || stored[code.len()..].iter().any(|&b| b != 0xFF)
        || h.overlay_crc != orpheus_proto::hash::crc32(code)
    {
        bail!("the overlay in the slot is not the linked one");
    }
    Ok(page)
}

/// The final link: no two sections share an address but the overlay's and
/// `POOL`'s, and what the overlay reaches is there while it runs.
pub fn check(elf: &Path, g: &Graph, planned: Option<&Overlay>) -> Result<()> {
    let sections = allocated(elf)?;
    let bad = overlaps(&sections);
    if !bad.is_empty() {
        bail!("sections overlap: {}", bad.join("; "));
    }
    let there = sections.iter().find(|s| s.0 == OUT);
    let Some(o) = planned else {
        return if there.is_some() { bail!("{OUT} in an image without an overlay") } else { Ok(()) };
    };
    let &(_, addr, len) = there.with_context(|| format!("no {OUT} in the final link"))?;
    if len != o.size || place(symbol(elf, "__pool_start")?, len)? != addr {
        bail!("{OUT}: {len} B at {addr:#x}, planned {} B elsewhere", o.size);
    }
    let pool: Vec<_> = g.nodes.iter().filter(|s| s.name == POOL).collect();
    let [pool] = pool.as_slice() else { bail!("{} sections {POOL}, not one", pool.len()) };
    if addr < pool.addr || addr + len > pool.addr + pool.size {
        bail!("{OUT} at {addr:#x} does not lie in the pool at {:#x}", pool.addr);
    }
    for (n, s) in g.nodes.iter().enumerate() {
        let inside = s.out == OUT;
        if !inside && s.name != POOL && overlap((addr, len), (s.addr, s.size)) {
            bail!("{OUT} overlaps {}", g.label(n));
        }
        if !inside {
            continue;
        }
        for &m in &g.edges[n] {
            if orpheus_pager::Page::of(g.nodes[m].addr).is_some() {
                bail!("overlay: {} reaches the paged {}", g.label(n), g.label(m));
            }
        }
    }
    Ok(())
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

    const RULES: &str = r#"
[bin.t]
roots = ["vector", "?card::on_packet"]
[bin.t.overlay]
entry = "?card::on_packet"
resident = ["div"]
"#;

    /// 0 vector, 1 card::on_packet, 2 its helper, 3 shared with the vector,
    /// 4 a division that paged code uses too, 5 paged, the binder, 6 a
    /// static of the handler, 7 other paged code.
    fn sample(more: &[(usize, usize)]) -> Graph {
        let mut e = vec![(0, 3), (1, 2), (1, 3), (1, 4), (1, 6), (2, 4), (5, 4), (7, 5)];
        e.extend(more);
        let mut g = Graph::from_parts(
            vec![
                node(".text", "vector", 40),
                node(".text", "card::on_packet", 101),
                node(".text", "card::helper", 300),
                node(".text", "shared", 20),
                node(".text", "div", 200),
                node(".text", "card::run", 900),
                node(".bss", "STATE", 64),
                node(".text", "ui", 100),
            ],
            &e,
        );
        // The binder takes the entry's address; it does not call it.
        g.edges[5].push(1);
        g.edges[5].sort_unstable();
        g
    }

    fn planned(g: &Graph) -> Result<(Vec<Place>, Option<Overlay>)> {
        let r = Rules::parse(RULES, "t").unwrap();
        let roots = resolve_roots(g, &r);
        let (mut p, _) = classify(g, &r, &roots);
        let o = plan(g, &mut p, &r, &roots)?;
        Ok((p, o))
    }

    #[test]
    fn what_only_the_handler_reaches_is_the_overlay() {
        let (p, o) = planned(&sample(&[])).unwrap();
        let o = o.unwrap();
        assert_eq!(o.code, [(1, 0), (2, 104)]);
        assert_eq!(o.size, 404);
        assert_eq!((&p[1], &p[2]), (&Place::Overlay, &Place::Overlay));
        // Shared with another root, or used by paged code: resident.
        assert!(matches!(&p[3], Place::Resident(_)) && matches!(&p[4], Place::Resident(_)));
        assert!(matches!(&p[5], Place::Paged(_)));
    }

    #[test]
    fn no_overlay_without_its_entry() {
        let g = Graph::from_parts(vec![node(".text", "vector", 40)], &[]);
        assert_eq!(planned(&g).unwrap().1, None);
    }

    #[test]
    fn nothing_outside_may_refer_into_it() {
        // Paged code calls the helper; a call of the entry; a second binder.
        for (more, why) in [(vec![(7, 2)], "card::helper"), (vec![(7, 1)], "card::on_packet")] {
            let e = planned(&sample(&more)).unwrap_err().to_string();
            assert!(e.contains("ui refers to") && e.contains(why), "{e}");
        }
        let mut g = sample(&[]);
        g.edges[7].insert(0, 1);
        let e = planned(&g).unwrap_err().to_string();
        assert!(e.contains("2 functions take the entry's address"), "{e}");
        // A table that holds its address.
        g = sample(&[]);
        g.kinds[7] = Kind::Rodata;
        g.edges[7].insert(0, 1);
        assert!(planned(&g).unwrap_err().to_string().contains("ui refers to card::on_packet"));
    }

    #[test]
    fn too_large_fails() {
        let mut g = sample(&[]);
        g.nodes[2].size = MAX;
        assert!(planned(&g).unwrap_err().to_string().contains("at most 5120"));
    }

    /// Wherever the linker puts the pool: aligned, over no 8 KiB boundary,
    /// in the bytes that `firmware::uac` keeps free.
    #[test]
    fn every_pool_address_has_a_place() {
        for pool in (0x0010_F000..0x0011_3000).step_by(8) {
            for len in [4, 1024, 4_132, 4_312, MAX] {
                let a = place(pool, len).unwrap();
                assert!(a >= pool && a.is_multiple_of(1024) && a + len <= pool + REACH, "{pool:#x} {len}");
                assert_eq!(a / 8192, (a + len - 1) / 8192, "{pool:#x} {len}");
            }
        }
        assert!(place(0x0011_0000, MAX + 4096).is_err());
    }

    #[test]
    fn only_the_pool_may_lie_under_it() {
        let s = |n: &str, a: u32, l: u32| (n.to_string(), a, l);
        let mut v = vec![s(".text", 0x100000, 0x100), s(".bss", 0x101000, 0x8000), s(OUT, 0x101400, 0x1000)];
        assert!(overlaps(&v).is_empty());
        v.push(s(".pg_code", 0x200000, 0x2000));
        v.push(s(".pr_g0", 0x201FFC, 0x100));
        assert_eq!(overlaps(&v).len(), 1);
        v[2].1 = 0x100080;
        assert!(overlaps(&v).iter().any(|e| e.contains(".text at 0x100000 and .ovl_uac")));
    }
}
