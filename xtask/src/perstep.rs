//! One step of card work, or one gapless join, does not load the same lines
//! of the code cache again and again (PG-4, 2026-12-26).
//!
//! The per-block check ([`crate::perblock`]) asks where the code that runs
//! per block lies. A step of card work beside music runs far more code, most
//! of it once, so what counts is the **order**: two functions on one line
//! that call each other in a loop load a line per call. A conversion step
//! of an EPUB would have loaded 1,614 lines where 52 are enough.
//!
//! * `tests/per-step/rules.toml` (by hand): the runs, the budgets, what the
//!   player has instead of the host's card and file.
//! * `tests/per-step/traces.gz` (generated, `cargo xtask per-step --update`):
//!   for each kind of step the functions in the order they ran on the host
//!   (valgrind, the firmware's crates at its opt-levels), of a few steps
//!   that between them show every pair that alternates.
//! * [`check`] (part of `xtask stack --check`): runs these orders through a
//!   direct-mapped cache with the addresses of the linked image.
//!
//! Constants are known by their bytes ([`constant`]): most have no name, and
//! a name in the host's binary would not be the player's. Literals are the
//! image's own ([`literals`]). Not in it: the other tasks that run while a
//! step waits for the card, and the player's own functions around a step.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead as _, Read as _, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::args::Args;
use crate::linkgraph::demangle;
use crate::pagelink::Layout;
use crate::perblock;
use crate::rules::glob;
use crate::util::{log, root};

const DIR: &str = "tests/per-step";
const LINE: u32 = 1024;
/// Lines of the code cache, and of the constants' (cold code).
const CODE_LINES: u32 = 32;
const RO_LINES: u32 = 16;
/// Parts of a function that are told apart: where in it a visit was, as the
/// host's has another size.
const PARTS: u32 = 32;
/// A pair that alternates this often in a step must be in a step kept.
const OFTEN: u32 = 8;
/// Functions a pair may have between them.
const NEAR: usize = 8;
/// Of a step's visits, how many per cent may be in functions the image no
/// longer has before the traces are out of date.
const LOST: usize = 3;

/// Constants are told apart in pieces of this many bytes, each known by the
/// bytes most often read from it ([`Piece`]).
const PIECE: u64 = 128;
const KNOWN_BY: usize = 16;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub budget: Vec<Budget>,
    #[serde(default)]
    pub over: Vec<Over>,
    #[serde(default)]
    pub chance: Vec<Chance>,
    pub run: Vec<Run>,
    #[serde(default)]
    pub rename: Vec<Rename>,
    #[serde(default)]
    pub stand_in: Vec<StandIn>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Patterns (`*`).
    pub kinds: Vec<String>,
    pub loads: u32,
}

/// A function called often that has no place yet, known: only for as long as
/// it stays on these lines.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chance {
    pub function: String,
    /// First and last physical line.
    pub lines: [u32; 2],
    pub reason: String,
}

/// A kind that cannot keep its budget.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Over {
    pub kind: String,
    pub loads: u32,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub name: String,
    pub package: String,
    pub example: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// The second argument (the first is the image of an empty FAT32 card);
    /// `alac:NAME` and `aac:NAME` are generated.
    pub file: Option<String>,
    /// Checked only in an image with this feature.
    pub feature: Option<String>,
}

/// A type of the host's, by the player's name.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    pub host: String,
    pub player: String,
}

/// A host function in whose place the player runs others.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandIn {
    pub host: String,
    pub player: Vec<String>,
}

/// `traces.gz`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Traces {
    /// Functions, and constants by their bytes ([`constant`]).
    pub names: Vec<String>,
    /// Of `names`, those the image had when this was made.
    pub placed: BTreeSet<usize>,
    pub step: Vec<Step>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub run: String,
    pub kind: String,
    /// Which step of the run.
    pub n: u32,
    /// Name times [`PARTS`], plus the part of the function.
    pub visits: Vec<u32>,
}

/// A function of the image.
#[derive(Clone, Debug, Default)]
pub struct Func {
    pub addr: u32,
    pub size: u32,
    /// Line of code, line of a literal it reads.
    pub literals: BTreeSet<(u32, u32)>,
    /// Where it branches to outside itself.
    pub calls: BTreeSet<u32>,
}

/// The linked image, as far as it is paged.
#[derive(Clone, Debug, Default)]
pub struct Image {
    /// By name; `None`: resident. Library functions are there in several
    /// copies ([`Image::copy`]).
    pub funcs: HashMap<String, Vec<Option<Func>>>,
    /// The constants' window.
    pub consts: Vec<(u32, Vec<u8>)>,
}

/// Where a visit goes in the image.
#[derive(Clone, Debug)]
enum Place {
    /// Resident, or not in the image.
    None,
    /// Address, size, literals.
    At(u32, u32, BTreeSet<(u32, u32)>),
    /// Several functions, the whole of each.
    All(Vec<(u32, u32)>),
}

/// The cache a line goes to (0 code, 1 constants) and its place there.
fn slot(line: u32) -> usize {
    if (orpheus_pager::RO_WIN / LINE..orpheus_pager::RO_WIN_END / LINE).contains(&line) {
        (CODE_LINES + line % RO_LINES) as usize
    } else {
        (line % CODE_LINES) as usize
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loads {
    pub loads: u32,
    /// Different lines: what no placement gets below.
    pub lines: u32,
    /// Faults that only map a page again whose line is still there: code in
    /// turns on more pages than the pager has regions. Under a tenth of a
    /// load's time each (captures of 5cec0ca5).
    pub maps: u32,
    /// (function, the one whose line it took), how often; the lower index
    /// first, both directions together.
    pub pairs: BTreeMap<(usize, usize), u32>,
}

/// The pager's regions (`PagerCore::region_for`): the least recently faulted
/// one goes, but not the one that holds the code.
#[derive(Default)]
struct Regions {
    /// Page and when it last faulted.
    of: [Option<(u32, u32)>; orpheus_pager::POOL_REGIONS],
    clock: u32,
    code: Option<u32>,
}

impl Regions {
    /// Whether `line` could be used without a fault, `there`: it is loaded.
    fn touch(&mut self, line: u32, there: bool) -> bool {
        let page = line / orpheus_pager::LINES_PER_PAGE;
        let mine = self.of.iter().position(|r| r.is_some_and(|r| r.0 == page));
        let ok = there && mine.is_some();
        if !ok {
            self.clock += 1;
            let i = mine.or_else(|| {
                (0..self.of.len())
                    .filter(|&i| self.of[i].is_none_or(|r| Some(r.0) != self.code))
                    .min_by_key(|&i| self.of[i].map_or(0, |r| r.1))
            });
            if let Some(i) = i {
                self.of[i] = Some((page, self.clock));
            }
        }
        if slot(line) < CODE_LINES as usize {
            self.code = Some(page);
        }
        ok
    }
}

/// The step from an empty cache.
fn simulate(visits: &[u32], places: &[Place]) -> Loads {
    let mut cache = [(u32::MAX, usize::MAX); (CODE_LINES + RO_LINES) as usize];
    let mut regions = Regions::default();
    let mut seen = BTreeSet::new();
    let mut out = Loads::default();
    let mut last = u32::MAX;
    for &v in visits {
        let (f, part) = ((v / PARTS) as usize, v % PARTS);
        let mut touch = |line: u32| {
            let c = &mut cache[slot(line)];
            let mapped = regions.touch(line, c.0 == line);
            if c.0 == line {
                out.maps += u32::from(!mapped);
            } else {
                out.loads += 1;
                if c.1 != usize::MAX {
                    *out.pairs.entry((c.1.min(f), c.1.max(f))).or_default() += 1;
                }
                seen.insert(line);
            }
            *c = (line, f);
        };
        match &places[f] {
            Place::None => {}
            Place::At(a, size, lit) => {
                let line = (a + part * size / PARTS) / LINE;
                touch(line);
                lit.range((line, 0)..(line + 1, 0)).for_each(|l| touch(l.1));
            }
            Place::All(v) if last != f as u32 => {
                for (a, size) in v {
                    (a / LINE..=(a + size.max(&1) - 1) / LINE).for_each(&mut touch);
                }
            }
            Place::All(_) => {}
        }
        last = f as u32;
    }
    out.lines = seen.len() as u32;
    out
}

/// The name of a constant: `=` and the bytes read.
fn constant(bytes: &[u8]) -> String {
    bytes.iter().fold(String::from("="), |s, b| s + &format!("{b:02x}"))
}

/// Where constants with these names are. One whose bytes occur on several
/// lines is not placed.
fn find_constants<'a>(names: impl Iterator<Item = &'a String>, image: &Image) -> HashMap<&'a str, u32> {
    let mut want: HashMap<Vec<u8>, &str> = HashMap::new();
    for n in names {
        let Some(h) = n.strip_prefix('=') else { continue };
        let b: Vec<u8> =
            (0..h.len() / 2).filter_map(|i| u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()).collect();
        want.insert(b, n);
    }
    let mut out: HashMap<&str, Option<u32>> = HashMap::new();
    for (at, d) in &image.consts {
        for (i, w) in d.windows(KNOWN_BY).enumerate() {
            if let Some(n) = want.get(w) {
                let a = at + i as u32;
                out.entry(n).and_modify(|x| *x = x.filter(|x| x / LINE == a / LINE)).or_insert(Some(a));
            }
        }
    }
    out.into_iter().filter_map(|(n, a)| Some((n, a?))).collect()
}

/// The literals a function reads (from which line, which line), and where it
/// branches to. Thumb-2, decoded from its start; what lies between its
/// instructions (the literals themselves) may decode to more literals, still
/// within the function, or to branches to no function's start.
fn scan(addr: u32, code: &[u8]) -> Func {
    let end = addr + code.len() as u32;
    let mut calls = BTreeSet::new();
    let hw = |o: usize| code.get(o..o + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let mut out = BTreeSet::new();
    let mut o = 0;
    while let Some(a) = hw(o) {
        let wide = a >> 11 >= 0b11101;
        let b = if wide { hw(o + 2).unwrap_or(0) } else { 0 };
        let pc = (addr + o as u32 + 4) & !3;
        let to = if a >> 11 == 0b01001 {
            Some(pc + 4 * (a & 0xFF))
        } else if a & 0xFF7F == 0xF85F {
            // LDR.W, up or down.
            Some(if a & 0x80 != 0 { pc + (b & 0xFFF) } else { pc.wrapping_sub(b & 0xFFF) })
        } else if a & 0xFF3F == 0xED1F && b & 0x0E00 == 0x0A00 {
            Some(if a & 0x80 != 0 { pc + 4 * (b & 0xFF) } else { pc.wrapping_sub(4 * (b & 0xFF)) })
        } else {
            None
        };
        if a >> 11 == 0b11110 && b & 0x9000 == 0x9000 {
            // BL and B.W: S, I1 = !(J1 ^ S), I2, imm10, imm11.
            let s = a >> 10 & 1;
            let i = |j: u32| !(j ^ s) & 1;
            let v =
                s << 24 | i(b >> 13 & 1) << 23 | i(b >> 11 & 1) << 22 | (a & 0x3FF) << 12 | (b & 0x7FF) << 1;
            let t = (addr + o as u32 + 4).wrapping_add(((v << 7).cast_signed() >> 7).cast_unsigned());
            if !(addr..end).contains(&t) {
                calls.insert(t);
            }
        }
        let from = (addr + o as u32) / LINE;
        if let Some(t) = to.filter(|t| (addr..end).contains(t) && t / LINE != from) {
            out.insert((from, t / LINE));
        }
        o += if wide { 4 } else { 2 };
    }
    Func { addr, size: code.len() as u32, literals: out, calls }
}

impl Image {
    fn load(elf: &Path) -> Result<Self> {
        use object::{Object as _, ObjectSection as _, ObjectSymbol as _, SymbolKind};
        let data = std::fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
        let f = object::File::parse(&*data)?;
        let mut out = Self::default();
        for s in f.symbols().filter(|s| s.kind() == SymbolKind::Text && s.is_definition()) {
            let (addr, size) = (s.address() as u32 & !1, s.size() as u32);
            let func = if orpheus_pager::Page::of(addr).is_some() {
                let sec = s.section_index().and_then(|i| f.section_by_index(i).ok());
                let code = sec.and_then(|c| c.data_range(u64::from(addr), u64::from(size)).ok().flatten());
                Some(Func { addr, size, ..scan(addr, code.unwrap_or_default()) })
            } else {
                None
            };
            out.funcs.entry(demangle(s.name()?)).or_default().push(func);
        }
        let window = u64::from(orpheus_pager::RO_WIN)..u64::from(orpheus_pager::RO_WIN_END);
        for s in f.sections().filter(|s| window.contains(&s.address()) && s.size() > 0) {
            out.consts.push((s.address() as u32, s.data()?.to_vec()));
        }
        Ok(out)
    }

    /// The copy of a function that the most of `callers` call.
    fn copy(&self, name: &str, callers: &[&Func]) -> Option<&Option<Func>> {
        let v = self.funcs.get(name)?;
        let calls = |f: &Option<Func>| {
            f.as_ref().map_or(0, |f| callers.iter().filter(|c| c.calls.contains(&f.addr)).count())
        };
        v.iter().rev().max_by_key(|f| calls(f))
    }
}

/// Each traced name's place, and the names that are neither in the image nor
/// stood in for.
fn places(t: &Traces, rules: &Rules, image: &Image) -> (Vec<Place>, BTreeSet<usize>, Vec<String>) {
    let consts = find_constants(t.names.iter(), image);
    let (mut lost, mut errors) = (BTreeSet::new(), BTreeSet::new());
    let callers: Vec<&Func> =
        t.names.iter().filter_map(|n| image.funcs.get(n)).flatten().filter_map(Option::as_ref).collect();
    let v = t
        .names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            if n.starts_with('=') {
                return consts.get(n.as_str()).map_or(Place::None, |a| Place::At(*a, 1, BTreeSet::new()));
            }
            if let Some(s) = rules.stand_in.iter().find(|s| s.host == *n) {
                let mut all = Vec::new();
                for p in &s.player {
                    match image.copy(p, &callers) {
                        Some(Some(f)) => all.push((f.addr, f.size)),
                        Some(None) => {}
                        None => {
                            errors.insert(format!("per step: rules.toml: the image has no {p}"));
                        }
                    }
                }
                return Place::All(all);
            }
            match image.copy(n, &callers) {
                Some(Some(f)) => Place::At(f.addr, f.size, f.literals.clone()),
                Some(None) => Place::None,
                None => {
                    lost.insert(i);
                    Place::None
                }
            }
        })
        .collect();
    (v, lost, errors.into_iter().collect())
}

/// One line per kind over its budget, and what is out of date.
#[must_use]
pub fn problems(rules: &Rules, t: &Traces, image: &Image, features: &[String]) -> Vec<String> {
    let (place, lost, mut out) = places(t, rules, image);
    let mut needed = BTreeSet::new();
    let mut seen_kinds = BTreeSet::new();
    let gone: BTreeSet<usize> = lost.intersection(&t.placed).copied().collect();
    for r in &rules.run {
        if r.feature.as_ref().is_some_and(|f| !features.contains(f)) {
            continue;
        }
        let steps: Vec<&Step> = t.step.iter().filter(|s| s.run == r.name).collect();
        if steps.is_empty() {
            out.push(format!("per step: {} is not traced: `cargo xtask per-step --update`", r.name));
        }
        // Kind -> the worst of its steps.
        let mut worst: BTreeMap<&str, (Loads, u32)> = BTreeMap::new();
        let mut old: BTreeMap<usize, usize> = BTreeMap::new();
        for s in steps {
            let mut away: BTreeMap<usize, usize> = BTreeMap::new();
            for v in &s.visits {
                let f = (v / PARTS) as usize;
                if gone.contains(&f) {
                    *away.entry(f).or_default() += 1;
                }
            }
            if away.values().sum::<usize>() * 100 > s.visits.len() * LOST {
                old.extend(away);
            }
            let l = simulate(&s.visits, &place);
            if worst.get(s.kind.as_str()).is_none_or(|w| w.0.loads < l.loads) {
                worst.insert(&s.kind, (l, s.n));
            }
        }
        if let Some((f, _)) = old.iter().max_by_key(|x| x.1) {
            out.push(format!(
                "per step: {}: the image no longer has {} ({} in all): `cargo xtask per-step --update`",
                r.name,
                t.names[*f],
                old.len()
            ));
        }
        for (kind, (l, n)) in worst {
            let Some(b) = rules.budget.iter().find(|b| b.kinds.iter().any(|k| glob(k, kind))) else {
                out.push(format!("per step: rules.toml has no budget for {kind}"));
                continue;
            };
            seen_kinds.insert(kind);
            let over = rules.over.iter().find(|o| o.kind == kind);
            let budget = over.map_or(b.loads, |o| o.loads);
            if l.loads > b.loads {
                needed.insert(kind);
            }
            if l.loads > budget {
                out.push(format!(
                    "per step ({}, {kind}, step {n}): {} line loads, budget {}; its code is {} lines; {}{}",
                    r.name,
                    l.loads,
                    budget,
                    l.lines,
                    pairs(&l, &t.names, 3),
                    propose(t, &place, &l).map_or(String::new(), |m| format!("; {m}"))
                ));
            }
        }
    }
    for o in rules.over.iter().filter(|o| seen_kinds.contains(&*o.kind) && !needed.contains(&*o.kind)) {
        out.push(format!("per step: {} keeps its budget: take its [[over]] out of rules.toml", o.kind));
    }
    out
}

/// Where one function of the worst pair would do least harm: the smaller of
/// the two on every line, over all steps it runs in.
fn propose(t: &Traces, place: &[Place], l: &Loads) -> Option<String> {
    let ((a, b), _) = l.pairs.iter().filter(|p| p.0.0 != p.0.1).max_by_key(|p| p.1)?;
    let size = |f: usize| match &place[f] {
        Place::At(_, s, _) if !t.names[f].starts_with('=') => Some(*s),
        _ => None,
    };
    let f = [*a, *b].into_iter().filter(|&f| size(f).is_some()).min_by_key(|&f| size(f))?;
    let Place::At(addr, size, _) = place[f] else { return None };
    if (orpheus_pager::RO_WIN..orpheus_pager::FAR).contains(&addr) {
        return Some(format!(
            "{} ({size} B) is cold code among the constants, on 16 lines: nearer to the end of `[cold]` (resident.toml) it is back in the code window",
            t.names[f]
        ));
    }
    let steps: Vec<&Step> =
        t.step.iter().filter(|s| s.visits.iter().any(|v| (v / PARTS) as usize == f)).collect();
    let total = |p: &[Place]| steps.iter().map(|s| simulate(&s.visits, p).loads).sum::<u32>();
    let now = total(place);
    let mut try_at = place.to_vec();
    let window = addr / LINE / CODE_LINES * CODE_LINES;
    let (loads, line) = (0..CODE_LINES)
        .map(|line| {
            try_at[f] = Place::At((window + line) * LINE, size, BTreeSet::new());
            (total(&try_at), line)
        })
        .min()?;
    let last = (line + (size.max(1) - 1) / LINE) % CODE_LINES;
    let how = if addr >= orpheus_pager::FAR {
        "move it or what is before it in the bank's `first` (resident.toml)"
    } else {
        "a cluster with that `at_lines`, or into one that is there (hot.toml)"
    };
    (loads < now).then(|| {
        format!(
            "best place for {} ({size} B): lines {line} to {last}, {now} -> {loads} loads over the {} steps it runs in: {how}",
            t.names[f],
            steps.len()
        )
    })
}

/// The pairs that load most.
fn pairs(l: &Loads, names: &[String], n: usize) -> String {
    let mut v: Vec<_> = l.pairs.iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    let v: Vec<String> = v
        .into_iter()
        .take(n)
        .map(|((a, b), c)| {
            if a == b {
                format!("{} evicts itself {c} times", names[*a])
            } else {
                format!("{} and {} evict each other {c} times", names[*a], names[*b])
            }
        })
        .collect();
    v.join("; ")
}

fn rules() -> Result<Rules> {
    let p = root().join(DIR).join("rules.toml");
    let t = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
    toml::from_str(&t).with_context(|| format!("parse {}", p.display()))
}

fn traces() -> Result<Traces> {
    let p = root().join(DIR).join("traces.gz");
    let f = std::fs::File::open(&p)
        .with_context(|| format!("read {}: `cargo xtask per-step --update`", p.display()))?;
    let mut s = String::new();
    flate2::read::GzDecoder::new(f).read_to_string(&mut s)?;
    serde_json::from_str(&s).with_context(|| format!("parse {}", p.display()))
}

/// For `xtask stack --check`.
pub fn check(elf: &Path, layout: &Layout) -> Result<Vec<String>> {
    let (rules, traces, image) = (rules()?, traces()?, Image::load(elf)?);
    let mut out = problems(&rules, &traces, &image, &layout.features);
    let fixed: Vec<(u32, u32)> = layout.clusters.iter().map(|c| (c.va, c.va + c.bytes)).collect();
    out.extend(unplaced(&traces, &places(&traces, &rules, &image).0, &fixed, &rules.chance));
    Ok(out)
}

/// A paged function called this often in one step needs a place of its own:
/// without one, any link may put it on the line of its caller.
const CALLED_OFTEN: u32 = 100;

/// The functions called often that lie in no cluster and no bank, but for
/// those of `chance` on the lines it names. An entry whose function has a
/// place is an error.
fn unplaced(t: &Traces, place: &[Place], fixed: &[(u32, u32)], chance: &[Chance]) -> Vec<String> {
    let placed = |a: u32| fixed.iter().any(|&(from, to)| (from..to).contains(&a));
    let on = |a: u32, size: u32| [a / 1024 % 32, (a + size.max(1) - 1) / 1024 % 32];
    let mut most: BTreeMap<usize, (u32, &Step)> = BTreeMap::new();
    for s in &t.step {
        let mut calls: BTreeMap<usize, u32> = BTreeMap::new();
        let mut last = None;
        for f in s.visits.iter().map(|v| (v / PARTS) as usize) {
            if last != Some(f) {
                *calls.entry(f).or_default() += 1;
                last = Some(f);
            }
        }
        for (f, n) in calls {
            let e = most.entry(f).or_insert((n, s));
            if n > e.0 {
                *e = (n, s);
            }
        }
    }
    let window = orpheus_pager::CODE_WIN_END - 0x10_0000..orpheus_pager::FAR;
    let mut out: Vec<String> = most
        .into_iter()
        .filter(|(f, (n, _))| *n > CALLED_OFTEN && !t.names[*f].starts_with('='))
        .filter_map(|(f, (n, s))| match &place[f] {
            Place::At(a, size, _) if window.contains(a) && !placed(*a) => {
                let known = chance.iter().find(|c| c.function == t.names[f]);
                if known.is_some_and(|c| c.lines == on(*a, *size)) {
                    return None;
                }
                let moved = known.map_or(String::new(), |c| {
                    format!(" (moved from lines {:?} of its [[chance]] to {:?})", c.lines, on(*a, *size))
                });
                Some(format!(
                    "per step ({}, {}): {} ({size} B) runs {n} times and has no place: into a cluster of hot.toml, clear of what calls it{moved}",
                    s.run, s.kind, t.names[f]
                ))
            }
            _ => None,
        })
        .collect();
    for c in chance {
        let f = t.names.iter().position(|n| *n == c.function);
        if f.is_some_and(|f| matches!(&place[f], Place::At(a, ..) if placed(*a))) {
            out.push(format!("per step: [[chance]] {} has a place: the entry is not needed", c.function));
        }
    }
    out
}

/// Visits of one step, and of a run: (number, kind, visits).
type Raw = (u32, String, Vec<u32>);

/// Of the steps of one kind, those to keep: the one with the most functions,
/// then whichever shows most pairs that alternate at least half as often as
/// in any step, until every pair is shown.
fn select(steps: &[Raw]) -> Vec<usize> {
    let near: Vec<HashMap<(u32, u32), u32>> = steps.iter().map(|s| alternating(&s.2)).collect();
    let mut most: HashMap<(u32, u32), u32> = HashMap::new();
    for m in &near {
        for (&k, &c) in m {
            let e = most.entry(k).or_default();
            *e = (*e).max(c);
        }
    }
    let funcs = |s: &Raw| s.2.iter().map(|v| v / PARTS).collect::<BTreeSet<_>>().len();
    let Some(first) = (0..steps.len()).max_by_key(|&i| (funcs(&steps[i]), std::cmp::Reverse(i))) else {
        return Vec::new();
    };
    let mut keep = vec![first];
    let mut open: BTreeSet<(u32, u32)> = most.iter().filter(|x| *x.1 >= OFTEN).map(|x| *x.0).collect();
    let shows = |i: usize, k: &(u32, u32)| near[i].get(k).is_some_and(|c| 2 * c >= most[k]);
    open.retain(|k| !shows(first, k));
    while !open.is_empty() {
        let Some(i) = (0..steps.len())
            .max_by_key(|&i| (open.iter().filter(|k| shows(i, k)).count(), std::cmp::Reverse(i)))
        else {
            break;
        };
        open.retain(|k| !shows(i, k));
        keep.push(i);
    }
    keep.sort_unstable();
    keep
}

/// How often a function came back with another in between, for every pair
/// with at most [`NEAR`] functions between.
fn alternating(visits: &[u32]) -> HashMap<(u32, u32), u32> {
    let mut out = HashMap::new();
    let mut recent: Vec<u32> = Vec::new();
    for v in visits {
        let f = v / PARTS;
        if recent.last() == Some(&f) {
            continue;
        }
        if let Some(at) = recent.iter().rposition(|&x| x == f) {
            for &g in &recent[at + 1..] {
                *out.entry((f, g)).or_default() += 1;
            }
            recent.remove(at);
        } else if recent.len() > NEAR {
            recent.remove(0);
        }
        recent.push(f);
    }
    out
}

/// What was read of a piece of the constants: how often at which offset. The
/// host's linker has other neighbours in a piece than the player's: known by
/// what is read most, a table is not taken for the text it follows.
#[derive(Default)]
struct Piece(BTreeMap<u64, u32>);

impl Piece {
    fn read(&mut self, at: u64) {
        *self.0.entry(at).or_default() += 1;
    }

    fn name(&self, ro: &[u8]) -> String {
        let most = self.0.iter().max_by_key(|&(at, n)| (n, std::cmp::Reverse(at)));
        let o = most.map_or(0, |x| *x.0 as usize);
        constant(ro.get(o..o + KNOWN_BY).unwrap_or_default())
    }
}

/// A host binary.
struct Host {
    /// Address, size, name.
    syms: Vec<(u64, u64, String)>,
    mark: u64,
    /// The constants' section.
    ro: (u64, Vec<u8>),
}

fn host(exe: &Path, rules: &Rules) -> Result<Host> {
    use object::{Object as _, ObjectSection as _, ObjectSymbol as _, SymbolKind};
    let data = std::fs::read(exe)?;
    let f = object::File::parse(&*data)?;
    let ro = f.section_by_name(".rodata").context(".rodata")?;
    let ro = (ro.address(), ro.data()?.to_vec());
    let mut mark = None;
    let mut v = Vec::new();
    for s in f.symbols().filter(|s| s.kind() == SymbolKind::Text && s.is_definition()) {
        let name = s.name()?;
        if name == "orpheus_step_mark" {
            mark = Some(s.address());
        }
        let mut n = demangle(name);
        for r in &rules.rename {
            n = n.replace(&r.host, &r.player);
        }
        v.push((s.address(), s.size().max(1), n));
    }
    v.sort();
    v.dedup_by_key(|x| x.0);
    let mark = mark.with_context(|| format!("{} has no orpheus_step_mark", exe.display()))?;
    Ok(Host { syms: v, mark, ro })
}

/// Run an example under valgrind; `names` grows.
fn trace(
    exe: &Path,
    args: &[String],
    rules: &Rules,
    names: &mut Vec<String>,
    tmp: &Path,
) -> Result<Vec<Raw>> {
    let Host { syms, mark, ro } = host(exe, rules)?;
    let said = tmp.join("kinds.txt");
    let mut child = Command::new("valgrind")
        .args(["--tool=lackey", "--basic-counts=no", "--trace-mem=yes", "--vex-guest-chase=no"])
        .arg(exe)
        .args(args)
        .current_dir(root())
        .stdout(std::fs::File::create(&said)?)
        .stderr(Stdio::piped())
        .spawn()
        .context("run valgrind (package `valgrind`)")?;
    let pid = child.id();
    // Of a function by its number, of a piece of the constants by its own.
    let (mut index, mut pieces) = (HashMap::<usize, u32>::new(), BTreeMap::<u64, (u32, Piece)>::new());
    let mut number: HashMap<String, u32> = names.iter().cloned().zip(0..).collect();
    let mut name = |n: String| {
        *number.entry(n).or_insert_with_key(|n| {
            names.push(n.clone());
            names.len() as u32 - 1
        })
    };
    let (mut base, mut cur, mut steps, mut last) = (None, None::<Vec<u32>>, Vec::new(), u32::MAX);
    let mut text = String::new();
    for l in std::io::BufReader::new(child.stderr.take().context("stderr")?).lines() {
        let l = l?;
        // `I  ADDR,SIZE`, ` L ADDR,SIZE`, ` S …`, ` M …`.
        let at = |p: &str| u64::from_str_radix(l.strip_prefix(p)?.trim().split(',').next()?, 16).ok();
        let (a, read) = match (at("I "), at(" L ")) {
            (Some(a), _) => (a, false),
            (_, Some(a)) => (a, true),
            _ => {
                if !l.starts_with(" S ") && !l.starts_with(" M ") {
                    text.push_str(&l);
                    text.push('\n');
                }
                continue;
            }
        };
        let base = match base {
            Some(b) => b,
            None => {
                // The program is position independent; valgrind has mapped it.
                let maps = std::fs::read_to_string(format!("/proc/{pid}/maps"))?;
                let exe = exe.to_string_lossy();
                let b = maps
                    .lines()
                    .find(|m| m.ends_with(&*exe))
                    .and_then(|m| u64::from_str_radix(m.split('-').next()?, 16).ok())
                    .context("where valgrind put the program")?;
                *base.insert(b)
            }
        };
        let a = a.wrapping_sub(base);
        if a == mark {
            match cur.take() {
                Some(s) => steps.push(s),
                None => cur = Some(Vec::new()),
            }
            last = u32::MAX;
            continue;
        }
        let Some(c) = &mut cur else { continue };
        if read {
            let Some(o) = a.checked_sub(ro.0).filter(|&o| o < ro.1.len() as u64) else { continue };
            // Its name when all its reads are known.
            let (n, piece) = pieces
                .entry(o / PIECE)
                .or_insert_with(|| (name(format!("piece {}", o / PIECE)), Piece::default()));
            piece.read(o);
            let n = *n;
            if last != n * PARTS {
                c.push(n * PARTS);
                last = n * PARTS;
            }
            continue;
        }
        let i = syms.partition_point(|s| s.0 <= a);
        let Some((at, size, n)) = i.checked_sub(1).map(|i| &syms[i]) else { continue };
        if a >= at + size {
            continue;
        }
        let f = *index.entry(i - 1).or_insert_with(|| name(n.clone()));
        let v = f * PARTS + ((a - at) * u64::from(PARTS) / size) as u32;
        if v != last {
            c.push(v);
            last = v;
        }
    }
    if !child.wait()?.success() {
        bail!("{} {args:?}: {text}", exe.display());
    }
    let named: HashMap<u32, u32> = pieces.values().map(|(n, p)| (*n, name(p.name(&ro.1)))).collect();
    for v in steps.iter_mut().flatten() {
        if let Some(n) = named.get(&(*v / PARTS)) {
            *v = n * PARTS + *v % PARTS;
        }
    }
    let said = std::fs::read_to_string(&said)?;
    let said: Vec<(u32, &str)> = said
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(n, k)| Some((n.parse().ok()?, k)))
        .collect();
    if said.is_empty() || said.len() != steps.len() {
        bail!("{} {args:?}: {} steps, {} said", exe.display(), steps.len(), said.len());
    }
    Ok(said.into_iter().zip(steps).map(|((n, k), v)| (n, k.to_string(), v)).collect())
}

/// The first argument of a run: its card or its file.
fn subject(r: &Run, exe: &Path, tmp: &Path) -> Result<Vec<String>> {
    let name = |p: &Path| p.to_string_lossy().into_owned();
    let card = tmp.join("card.img");
    let _ = std::fs::remove_file(&card);
    // Sparse.
    std::fs::File::create(&card)?.set_len(1 << 30)?;
    let o = Command::new("mkfs.fat")
        .args(["-F", "32", "-s", "8"])
        .arg(&card)
        .output()
        .context("run mkfs.fat (package `dosfstools`)")?;
    if !o.status.success() {
        bail!("mkfs.fat: {}", String::from_utf8_lossy(&o.stderr));
    }
    let Some(f) = &r.file else { return Ok(vec![name(&card)]) };
    if !f.starts_with("alac:") && !f.starts_with("aac:") {
        return Ok(vec![name(&card), name(&root().join(f))]);
    }
    let p = tmp.join(f.replace(':', "-"));
    crate::util::run(Command::new(exe).arg(f).arg(&p))?;
    Ok(vec![name(&card), name(&p)])
}

/// `cargo xtask per-step [--update [--only RUN]] [--elf FILE] [--places FILE]`;
/// the ELF's layout.json beside it. `--trace RUN [--with FILE] [--each]`: every step of
/// one run, a book of one's own in it, the loads of each step.
pub fn cmd(args: &mut Args) -> Result<String> {
    let update = args.flag("update");
    let elf = match args.value("elf") {
        Some(e) => e.into(),
        None => {
            crate::buildstate::require("firmware")?;
            crate::pagelink::artefacts("firmware").elf
        }
    };
    let layout = Layout::load(&elf.with_file_name("layout.json"))?;
    let (rules, image) = (rules()?, Image::load(&elf)?);
    // One run, every step of it, perhaps with a file of one's own; nothing
    // is written.
    let run = args.value("trace");
    let one = run.is_some();
    let t = match run {
        Some(run) => every(&rules, &run, args.value("with"))?,
        None => {
            if update {
                make(&rules, &image, args.value("only"))?;
            }
            traces()?
        }
    };
    let (place, _, _) = places(&t, &rules, &image);
    let mut by: BTreeMap<(&str, &str), Vec<Loads>> = BTreeMap::new();
    for s in &t.step {
        by.entry((&s.run, &s.kind)).or_default().push(simulate(&s.visits, &place));
    }
    for ((run, kind), v) in by {
        let Some(w) = v.iter().max_by_key(|l| l.loads) else { continue };
        if args.flag("each") {
            log(&format!("    {}", v.iter().map(|l| l.loads.to_string()).collect::<Vec<_>>().join(" ")));
        }
        log(&format!(
            "  {run:13} {kind:8} {:5} loads, {:3} lines, {:4} only mapped ({} steps)",
            w.loads,
            w.lines,
            w.maps,
            v.len()
        ));
        if w.loads > w.lines + w.lines / 4 {
            log(&format!("      {}", pairs(w, &t.names, 3)));
        }
    }
    for o in &rules.over {
        log(&format!("  over: {}, {} loads: {}", o.kind, o.loads, o.reason));
    }
    for c in &rules.chance {
        log(&format!("  by chance: {} on lines {:?}: {}", c.function, c.lines, c.reason));
    }
    if let Some(p) = args.value("places") {
        // For trying out an order without a link.
        let at: BTreeMap<&str, Vec<(u32, u32)>> = t
            .names
            .iter()
            .zip(&place)
            .filter_map(|(n, p)| match p {
                Place::None => None,
                Place::At(a, s, _) => Some((n.as_str(), vec![(*a, *s)])),
                Place::All(v) => Some((n.as_str(), v.clone())),
            })
            .collect();
        std::fs::write(&p, serde_json::to_string(&at)?)?;
    }
    if one {
        return Ok("one run traced, nothing written".into());
    }
    let e = problems(&rules, &t, &image, &layout.features);
    if !e.is_empty() {
        bail!("{}", e.join("\n"));
    }
    Ok("every step and join within its line loads".into())
}

/// All steps of one run; `with` is one more argument for its example.
fn every(rules: &Rules, run: &str, with: Option<String>) -> Result<Traces> {
    let tmp = root().join("target/per-step");
    std::fs::create_dir_all(&tmp)?;
    let r =
        rules.run.iter().find(|r| r.name == run).with_context(|| format!("no run {run} in rules.toml"))?;
    let exe = perblock::build_example(&r.package, &r.example)?;
    let a: Vec<String> =
        subject(r, &exe, &tmp)?.into_iter().chain(r.args.iter().cloned()).chain(with).collect();
    let mut names = Vec::new();
    let step = trace(&exe, &a, rules, &mut names, &tmp)?
        .into_iter()
        .map(|(n, kind, visits)| Step { run: run.into(), kind, n, visits })
        .collect();
    Ok(Traces { names, step, ..Traces::default() })
}

/// Trace every run anew, or only those `only` names (a pattern); the rest
/// stays as it is.
fn make(rules: &Rules, image: &Image, only: Option<String>) -> Result<()> {
    let tmp = root().join("target/per-step");
    std::fs::create_dir_all(&tmp)?;
    let mut t = Traces::default();
    let mut names = Vec::new();
    let mut kept = Vec::new();
    let anew = |run: &str| only.as_ref().is_none_or(|p| glob(p, run));
    if only.is_some() {
        let old = traces()?;
        kept.extend(old.step.into_iter().filter(|s| !anew(&s.run)));
        names = old.names;
    }
    for r in rules.run.iter().filter(|r| anew(&r.name)) {
        let exe = perblock::build_example(&r.package, &r.example)?;
        let a: Vec<String> = subject(r, &exe, &tmp)?.into_iter().chain(r.args.iter().cloned()).collect();
        let raw = trace(&exe, &a, rules, &mut names, &tmp).with_context(|| r.name.clone())?;
        let mut kinds: BTreeMap<&str, Vec<Raw>> = BTreeMap::new();
        for s in &raw {
            kinds.entry(&s.1).or_default().push(s.clone());
        }
        for (k, steps) in kinds {
            let keep = select(&steps);
            log(&format!("  {} {k}: {} of {} steps kept", r.name, keep.len(), steps.len()));
            kept.extend(keep.into_iter().map(|i| Step {
                run: r.name.clone(),
                kind: k.into(),
                n: steps[i].0,
                visits: steps[i].2.clone(),
            }));
        }
    }
    // Only the names the steps kept use, in their order.
    let mut new: BTreeMap<u32, u32> = BTreeMap::new();
    for v in kept.iter_mut().flat_map(|s| s.visits.iter_mut()) {
        let f = *new.entry(*v / PARTS).or_insert_with(|| {
            t.names.push(names[(*v / PARTS) as usize].clone());
            t.names.len() as u32 - 1
        });
        *v = f * PARTS + *v % PARTS;
    }
    t.step = kept;
    let (_, lost, _) = places(&t, rules, image);
    t.placed = (0..t.names.len()).filter(|i| !lost.contains(i)).collect();
    let mut much: BTreeMap<usize, usize> = BTreeMap::new();
    for v in t.step.iter().flat_map(|s| &s.visits) {
        *much.entry((v / PARTS) as usize).or_default() += 1;
    }
    for i in lost.iter().filter(|i| much.get(i).is_some_and(|&n| n > 500)) {
        log(&format!("  not in the image, {} visits: {}", much[i], t.names[*i]));
    }
    let f = std::fs::File::create(root().join(DIR).join("traces.gz"))?;
    let mut z = flate2::write::GzEncoder::new(f, flate2::Compression::best());
    z.write_all(serde_json::to_string(&t)?.as_bytes())?;
    z.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type F = (&'static str, u32, u32);

    /// 2026-12-31: a piece of the constants was known by what was read from
    /// it first. The host had a table of the inflater behind the end of a
    /// file name, the player has them apart: an image with `remote`,
    /// `otp-entry` and `usb-audio` failed with 369 loads because the name
    /// lay on the line of another table.
    #[test]
    fn regress_a_table_was_taken_for_the_text_before_it() {
        let mut ro = b"library.bin/.orpheus/tmp".to_vec();
        ro.extend(100..160);
        let mut p = Piece::default();
        for at in 0..24 {
            p.read(at);
        }
        for i in 0..90 {
            p.read(24 + 8 * (i % 3));
        }
        assert_eq!(p.name(&ro), constant(&ro[24..40]));
    }

    fn image(f: &[F]) -> Image {
        let func = |x: &F| Func { addr: x.1, size: x.2, ..Func::default() };
        Image { funcs: f.iter().map(|x| (x.0.into(), vec![Some(func(x))])).collect(), consts: Vec::new() }
    }
    fn at(addr: u32, size: u32) -> Place {
        Place::At(addr, size, BTreeSet::new())
    }

    fn rules() -> Rules {
        toml::from_str(
            "[[budget]]\nkinds = [\"join\"]\nloads = 150\n[[budget]]\nkinds = [\"*\"]\nloads = 60\n\
             [[run]]\nname = \"epub\"\npackage = \"p\"\nexample = \"e\"\nfeature = \"books\"\n\
             [[stand_in]]\nhost = \"FileDisk::read\"\nplayer = [\"Card::read\", \"Sd::read\"]\n",
        )
        .unwrap()
    }

    fn one(names: &[&str], visits: Vec<u32>) -> Traces {
        let names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        Traces {
            placed: (0..names.len()).collect(),
            names,
            step: vec![Step { run: "epub".into(), kind: "bconv".into(), n: 36, visits }],
        }
    }

    /// 2026-12-26: `On::text` (bank `books`) and `OutBuf::put` (common, as
    /// it is called through a table) lay on physical line 4: a conversion
    /// step of an EPUB loads a line at each call, 1,614 in all, where its
    /// code has 52. The addresses are that image's.
    #[test]
    fn regress_text_of_an_epub_evicted_its_sink() {
        let visits: Vec<u32> = (0..1400).map(|i| (i % 2) * PARTS).collect();
        let t = one(&["On::text", "OutBuf::put"], visits);
        let books = ["books".to_string()];
        let f = [("On::text", 0x41_13db, 0x40), ("OutBuf::put", 0x2b_9311, 0x54)];
        let p = problems(&rules(), &t, &image(&f), &books);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].contains("epub, bconv, step 36): 1400 line loads, budget 60; its code is 2 lines"),
            "{p:?}"
        );
        assert!(p[0].contains("On::text and OutBuf::put evict each other 1399 times"), "{p:?}");
        // One line further: both stay.
        let g = [f[0], ("OutBuf::put", 0x2b_9711, 0x54)];
        assert_eq!(problems(&rules(), &t, &image(&g), &books), Vec::<String>::new());
        // An image without the reader.
        assert_eq!(problems(&rules(), &t, &image(&f), &[]), Vec::<String>::new());
    }

    /// 2026-12-26: `AdtsHeader::parse` and `View::copy_to` on line 3: the
    /// first 78 frame headers of an AAC file loaded 157 lines at its start.
    #[test]
    fn regress_adts_headers_evicted_their_reader() {
        let t = |kind: &str| {
            let mut t =
                one(&["AdtsHeader::parse", "View::copy_to"], (0..157).map(|i| (i % 2) * PARTS).collect());
            t.step[0].kind = kind.into();
            t
        };
        let f = [("AdtsHeader::parse", 0x20_0d00, 0x80), ("View::copy_to", 0x26_0d69, 0x78)];
        let p = problems(&rules(), &t("join"), &image(&f), &["books".into()]);
        assert!(p.len() == 1 && p[0].contains("157 line loads, budget 150"), "{p:?}");
    }

    #[test]
    fn the_two_caches_and_the_parts_of_a_function() {
        // Cold code (constants' cache, 16 lines) and code on "line 4".
        let v: Vec<u32> = (0..100).map(|i| (i % 2) * PARTS).collect();
        let two = |a, b| simulate(&v, &[at(a, 64), at(b, 64)]).loads;
        assert_eq!(two(0x20_1000, 0x30_1000), 2);
        assert_eq!(two(0x20_1000, 0x20_9000), 100);
        assert_eq!(two(0x30_1000, 0x30_9000), 100);
        assert_eq!(two(0x20_1000, 0x20_5000), 2);
        // A function of 4 KiB: its first and last part.
        let l = simulate(&[0, PARTS - 1, 0], &[at(0x20_0000, 4096)]);
        assert_eq!((l.loads, l.lines), (2, 2));
        // Longer than the cache: it evicts itself.
        let l = simulate(&[0, PARTS - 1, 0], &[at(0x20_0000, 34 * 1024)]);
        assert_eq!((l.loads, l.pairs[&(0, 0)]), (3, 2));
        // Resident.
        assert_eq!(simulate(&[0, 1], &[Place::None]), Loads::default());
    }

    /// Seen in the player's captures of a conversion (2026-12-26): seven
    /// pages in turns, six regions: a fault at every call, nothing loaded.
    #[test]
    fn regress_a_loop_over_more_pages_than_regions() {
        let run = |pages: u32| {
            let v: Vec<u32> = (0..pages * 20).map(|i| i % pages * PARTS).collect();
            // Page and line both one further.
            let p: Vec<Place> = (0..pages).map(|i| at(0x20_0000 + i * (0x2000 + LINE), 64)).collect();
            simulate(&v, &p)
        };
        assert_eq!((run(6).loads, run(6).maps), (6, 0));
        let l = run(7);
        assert_eq!(l.loads, 7);
        assert!(l.maps > 100, "{l:?}");
    }

    /// The message says where the smaller one of the pair could go.
    #[test]
    fn a_free_line_is_proposed() {
        let books = ["books".to_string()];
        // `a` on lines 0 to 3, `c` on 5, `b` against `a`.
        let v: Vec<u32> = (0..90).flat_map(|_| [0, PARTS - 1, PARTS, 2 * PARTS]).collect();
        let t = one(&["a", "b", "c"], v);
        let img = image(&[("a", 0x20_0000, 4000), ("b", 0x20_8000, 80), ("c", 0x20_1400, 100)]);
        let p = problems(&rules(), &t, &img, &books);
        assert!(p.len() == 1, "{p:?}");
        assert!(
            p[0].contains("best place for b (80 B): lines 1 to 1, 182 -> 4 loads over the 1 steps"),
            "{p:?}"
        );
        assert!(p[0].ends_with("(hot.toml)"), "{p:?}");
        // Cold code and a constant.
        let img = image(&[("a", 0x30_0000, 4000), ("b", 0x30_4000, 80), ("c", 0x20_1400, 100)]);
        let p = problems(&rules(), &t, &img, &books);
        assert!(p[0].contains("b (80 B) is cold code among the constants"), "{p:?}");
        // Against itself, a larger function than the cache: nothing to say.
        let l = simulate(&[0, PARTS - 1, 0], &[at(0x20_0000, 34 * 1024)]);
        assert_eq!(propose(&t, &[at(0x20_0000, 34 * 1024)], &l), None);
    }

    /// Merges of 2026-12-26: `Bits::float32`, 260 calls in a join and in
    /// no cluster, came to lie on `setup::book`'s line: 249 loads.
    #[test]
    fn regress_a_function_called_often_had_no_place() {
        let t = one(&["a", "b", "=00"], (0..303).map(|i| (i % 3) * PARTS).collect());
        let p = [at(0x20_0000, 64), at(0x20_8000, 64), at(0x30_0000, 1)];
        let e = unplaced(&t, &p, &[(0x20_0000, 0x20_0400)], &[]);
        assert!(e.len() == 1 && e[0].contains("b (64 B) runs 101 times"), "{e:?}");
        assert!(unplaced(&t, &p, &[(0x20_0000, 0x20_9000)], &[]).is_empty());
        // In a bank, or resident.
        assert!(unplaced(&t, &[at(0x40_0000, 64), at(0x10_0000, 64), at(0x30_0000, 1)], &[], &[]).is_empty());
        let few = one(&["a", "b"], (0..200).map(|i| (i % 2) * PARTS).collect());
        assert!(unplaced(&few, &p, &[], &[]).is_empty());
    }

    /// Known without a place: on its lines only, and no longer than needed.
    #[test]
    fn a_place_by_chance_holds_while_it_does_not_move() {
        let t = one(&["a", "b", "=00"], (0..303).map(|i| (i % 3) * PARTS).collect());
        let known = |lines| [Chance { function: "b".into(), lines, reason: "test".into() }];
        let p = [at(0x20_0000, 64), at(0x20_8400, 1016), at(0x30_0000, 1)];
        let a = [(0x20_0000, 0x20_0400)];
        assert!(unplaced(&t, &p, &a, &known([1, 1])).is_empty());
        let e = unplaced(&t, &p, &a, &known([2, 2]));
        assert!(e.len() == 1 && e[0].contains("moved from lines [2, 2]"), "{e:?}");
        let e = unplaced(&t, &p, &[(0x20_0000, 0x20_9000)], &known([1, 1]));
        assert!(e.len() == 1 && e[0].contains("the entry is not needed"), "{e:?}");
    }

    #[test]
    fn over_the_budget_with_a_reason() {
        let mut r = rules();
        r.over.push(Over { kind: "bconv".into(), loads: 70, reason: "its code".into() });
        let t = one(&["a", "b"], (0..65).map(|i| (i % 2) * PARTS).collect());
        let books = ["books".to_string()];
        let clash = image(&[("a", 0x20_0000, 64), ("b", 0x20_8000, 64)]);
        assert_eq!(problems(&r, &t, &clash, &books), Vec::<String>::new());
        let clear = image(&[("a", 0x20_0000, 64), ("b", 0x20_0400, 64)]);
        let p = problems(&r, &t, &clear, &books);
        assert!(p.len() == 1 && p[0].contains("bconv keeps its budget"), "{p:?}");
        r.over[0].loads = 64;
        assert!(problems(&r, &t, &clash, &books)[0].contains("65 line loads, budget 64"));
    }

    #[test]
    fn literals_and_constants() {
        // At 0x3F0 of a line: ldr r0, [pc, #16]; ldr.w r1, [pc, #20];
        // vldr s0, [pc, #-4] (its own line's); nop, and the literals.
        let mut code = Vec::new();
        for h in [0x4804u16, 0xF8DF, 0x1014, 0xED1F, 0x0A01, 0xBF00] {
            code.extend(h.to_le_bytes());
        }
        code.resize(0x40, 0);
        let l = scan(0x20_03F0, &code);
        assert_eq!(l.literals, [(0x800, 0x801)].into());
        assert!(l.calls.is_empty());
        // bl +0x1000, b.w -4 (into itself), b.w -0x100: from 4, 8, 12 on.
        let mut code = Vec::new();
        for h in [0xF001u16, 0xF800, 0xF7FF, 0xBFFE, 0xF7FF, 0xBF80] {
            code.extend(h.to_le_bytes());
        }
        assert_eq!(scan(0x20_0000, &code).calls, [0x20_1004, 0x20_000C - 0x100].into());
        // Two functions on lines 0 and 2, the first one's literal on 2.
        let p = [Place::At(0x20_0000, 64, [(0x800, 0x822)].into()), at(0x20_0800, 64)];
        assert_eq!(simulate(&[0, PARTS, 0, PARTS], &p).loads, 5);

        // A table of the host's found by its bytes; one that is there twice
        // is not placed, unless both are on one line.
        let table: Vec<u8> = (0..=255).collect();
        let mut img =
            Image { consts: vec![(0x30_4000, vec![0; 2000]), (0x30_8010, table)], ..Image::default() };
        let n = [constant(&(32..48).collect::<Vec<u8>>()), constant(&[0; 16]), constant(&[9; 16])];
        let f = |img: &Image| find_constants(n.iter(), img).into_values().collect::<Vec<_>>();
        assert_eq!(f(&img), [0x30_8030]);
        img.consts.push((0x30_8110, (0..=255).collect()));
        assert_eq!(f(&img).len(), 1);
        img.consts.push((0x31_8110, (0..=255).collect()));
        assert!(f(&img).is_empty());
    }

    /// Of two copies of a library function the one the step's code calls.
    #[test]
    fn copies_of_a_function() {
        let mut img = image(&[("step", 0x20_0000, 64), ("trim", 0x20_8000, 64)]);
        let other = |addr| Some(Func { addr, size: 64, ..Func::default() });
        img.funcs.get_mut("trim").unwrap().push(other(0x20_1000));
        let t = one(&["step", "trim"], vec![0, PARTS, 0, PARTS]);
        let loads = |img: &Image| simulate(&t.step[0].visits, &places(&t, &rules(), img).0).loads;
        assert_eq!(loads(&img), 4);
        let step = img.funcs.get_mut("step").unwrap()[0].as_mut().unwrap();
        step.calls.insert(0x20_1000);
        assert_eq!(loads(&img), 2);
    }

    #[test]
    fn stand_ins_and_traces_out_of_date() {
        let books = ["books".to_string()];
        let mut names = vec!["step", "FileDisk::read", "new_name"];
        let visits: Vec<u32> = (0..60).map(|i| (i % 3) * PARTS).collect();
        let t = one(&names, visits.clone());
        // The card's two functions are on the step's line.
        let f = [
            ("step", 0x20_0000, 100),
            ("Card::read", 0x20_8000, 100),
            ("Sd::read", 0x20_8100, 2048),
            ("new_name", 0x20_2000, 100),
        ];
        let p = problems(&rules(), &t, &image(&f), &books);
        assert!(p.is_empty(), "{p:?}");
        let (place, lost, e) = places(&t, &rules(), &image(&f));
        assert!(e.is_empty() && lost.is_empty());
        // step and Card::read 20 times each, two more lines, new_name.
        assert_eq!(simulate(&t.step[0].visits, &place).loads, 20 + 20 + 2 + 1);
        // Gone from the image since it was traced.
        let p = problems(&rules(), &t, &image(&f[..3]), &books);
        assert!(p.len() == 1 && p[0].contains("no longer has new_name (1 in all)"), "{p:?}");
        // Never there: the host's own.
        let mut t2 = t.clone();
        t2.placed.remove(&2);
        assert_eq!(problems(&rules(), &t2, &image(&f[..3]), &books), Vec::<String>::new());
        let p = problems(&rules(), &t, &image(&[f[0], f[1], f[3]]), &books);
        assert!(p.len() == 1 && p[0].contains("the image has no Sd::read"), "{p:?}");
        names.clear();
        let p = problems(&rules(), &Traces::default(), &image(&f), &books);
        assert!(p.len() == 1 && p[0].contains("epub is not traced"), "{p:?}");
    }

    /// A pair that alternates in one step only is in a step that is kept.
    #[test]
    fn the_steps_kept_show_every_pair() {
        let s = |n, v: Vec<u32>| (n, "bconv".to_string(), v.into_iter().map(|f| f * PARTS).collect());
        let alt = |a, b, n: usize| [a, b].repeat(n);
        let steps = [
            s(0, (0..9).collect()),
            s(1, alt(1, 2, 5)),
            s(2, alt(1, 2, 40)),
            s(3, [alt(1, 2, 30), alt(5, 6, 30)].concat()),
            s(4, vec![1, 2]),
        ];
        assert_eq!(select(&steps), [0, 3]);
        assert_eq!(select(&steps[..3]), [0, 2]);
        assert!(select(&[]).is_empty());
        let m = alternating(&[0, PARTS, 1, PARTS, 0]);
        assert_eq!((m[&(0, 1)], m[&(1, 0)]), (2, 1));
    }

    /// The checked-in files belong together.
    #[test]
    fn rules_and_traces_agree() {
        let (r, t) = (super::rules().unwrap(), traces().unwrap());
        for run in &r.run {
            assert!(t.step.iter().any(|s| s.run == run.name), "{}", run.name);
        }
        assert!(r.over.iter().all(|o| o.reason.len() > 20));
        assert!(t.step.iter().all(|s| s.visits.iter().all(|v| ((v / PARTS) as usize) < t.names.len())));
    }
}
