//! What a loop of the sound's code calls has a place in the code cache
//! (PG-4, 2026-12-31).
//!
//! The per-block check ([`crate::perblock`]) knows the functions that its
//! runs counted and its lists name. `speech::tap`, called for every frame of
//! the voice, was in neither: a merge moved it onto its caller's line, and
//! the screen reader ran at a sixth of its speed. This check needs no list of
//! what runs: it reads the loops from the image itself.
//!
//! * The flow graph of each function in a cluster of `hot.toml`, and of each
//!   other function of the sound's modules (`[loops] sound` in
//!   `tests/per-block/rules.toml`), gives its loops, the inner ones apart.
//! * Each function called in such a loop, directly or through functions that
//!   have a place, is in a cluster itself. In a function outside the clusters
//!   it is enough that nothing in the loop shares a line with it.
//! * `[[once]]` in `rules.toml` names what is called there but runs rarely,
//!   with the reason, as `[[rare]]` does for both checks. A `[[once]]` that
//!   no loop needs is an error.
//!
//! Not in it: calls through pointers, and the loops of futures. Those hold an
//! await as a rule and turn once per block or event (the per-block check's);
//! the few that turn per frame are named in `[loops] futures`. The check says
//! with each result how many of both it did not look at ([`Unseen`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result};
use object::{Object as _, ObjectSection as _};
use serde::Deserialize;

use crate::pagelink::{ClusterInfo, Layout};
use crate::rules::glob;
use crate::thumb;

const LINE: u32 = 1024;
const LINES: u32 = 32;
/// Calls followed from a loop: a function called by one that has a place.
const DEPTH: u32 = 3;

/// `[loops]` of `rules.toml`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loops {
    /// Functions outside the clusters whose loops are looked at as well.
    #[serde(default)]
    pub sound: Vec<String>,
    /// Futures whose loops turn per frame.
    #[serde(default)]
    pub futures: Vec<String>,
}

/// Called in a loop, but not in every turn.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Once {
    pub function: String,
    pub reason: String,
}

/// A function of the image.
#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub addr: u32,
    pub size: u32,
}

/// The innermost loops of a function: its lines, and what it calls there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loop {
    pub lines: BTreeSet<u32>,
    pub calls: BTreeSet<u32>,
    /// Calls through pointers it is the innermost loop of.
    pub pointers: usize,
}

/// One instruction: where it goes on in the function, and what it calls.
#[derive(Clone, Debug, Default)]
struct Insn {
    next: Vec<u32>,
    call: Option<u32>,
}

/// The instructions reached from the start of a function.
fn body(f: &Func, hw: &dyn Fn(u32) -> Option<u16>) -> BTreeMap<u32, Insn> {
    let inside = |a: u32| (f.addr..f.addr + f.size).contains(&a);
    let mut out: BTreeMap<u32, Insn> = BTreeMap::new();
    // (address, instructions left in the IT block)
    let mut todo = vec![(f.addr, 0u32)];
    while let Some((pc, it)) = todo.pop() {
        if !inside(pc) || out.contains_key(&pc) {
            continue;
        }
        let Some(h1) = hw(pc) else { continue };
        let len = thumb::insn_len(h1);
        let h2 = if len == 4 { hw(pc + 2).unwrap_or(0) } else { 0 };
        let (mut to, mut call, mut falls, mut then) = (Vec::new(), None, true, it.saturating_sub(1));
        // A branch that is always taken, unless in an IT block.
        let ends = it > 0;
        let mut branch = |t: u32| if inside(t) { to.push(t) } else { call = Some(t) };
        if len == 2 {
            match h1 {
                0xD000..=0xDDFF => branch(thumb::bcond16_target(pc, h1)),
                0xDE00..=0xDEFF => falls = false,
                0xE000..=0xE7FF => {
                    branch(thumb::b16_target(pc, h1));
                    falls = ends;
                }
                0xBD00..=0xBDFF => falls = ends,
                0xBF00..=0xBFFF if h1 & 15 != 0 => then = 4 - (h1 & 15).trailing_zeros(),
                _ if h1 & 0xF500 == 0xB100 => {
                    branch(pc + 4 + (u32::from(h1 >> 9 & 1) << 6 | u32::from(h1 >> 3 & 31) << 1));
                }
                _ if h1 & 0xFF87 == 0x4700 || h1 & 0xFF87 == 0x4687 => falls = ends,
                _ => {}
            }
        } else if h1 & 0xF800 == 0xF000 && h2 & 0x8000 != 0 {
            match h2 & 0xD000 {
                0xD000 => call = Some(thumb::bl_target(pc, h1, h2)),
                0x9000 => {
                    branch(thumb::bl_target(pc, h1, h2));
                    falls = ends;
                }
                0x8000 if h1 >> 6 & 15 < 14 => branch(thumb::bcond_w_target(pc, h1, h2)),
                0x8000 if h1 & 0xFFF0 == 0xF7F0 && h2 & 0xF000 == 0xA000 => falls = false,
                _ => {}
            }
        } else if crate::linkgraph::table_branch(h1, h2) {
            falls = false;
            if h1 & 15 == 15 {
                to = table(f, pc + 4, h2 & 0x10 != 0, hw);
            }
        } else if (h1 == 0xE8BD && h2 & 0x8000 != 0) || (h1 & 0xFF70 == 0xF850 && h2 >> 12 == 15) {
            falls = ends;
        }
        if falls && inside(pc + len) {
            to.push(pc + len);
        }
        todo.extend(to.iter().map(|&t| (t, if t == pc + len { then } else { 0 })));
        out.insert(pc, Insn { next: to, call });
    }
    // What was jumped to but could not be read.
    let known: BTreeSet<u32> = out.keys().copied().collect();
    for i in out.values_mut() {
        i.next.retain(|t| known.contains(t));
    }
    out
}

/// The targets of a TBB (TBH: `wide`): its table is at `at` and ends where
/// the first of its targets begins.
fn table(f: &Func, at: u32, wide: bool, hw: &dyn Fn(u32) -> Option<u16>) -> Vec<u32> {
    let mut out = Vec::new();
    let (mut a, mut end) = (at, f.addr + f.size);
    while a < end {
        let Some(h) = hw(a & !1) else { break };
        let v = if wide { h } else { h >> (8 * (a & 1)) & 0xFF };
        let t = at + 2 * u32::from(v);
        if t < f.addr + f.size && t > a {
            end = end.min(t);
            out.push(t);
        }
        a += if wide { 2 } else { 1 };
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The cycles among `nodes`: strongly connected parts (Tarjan, without
/// recursion).
fn cycles(b: &BTreeMap<u32, Insn>, nodes: &BTreeSet<u32>) -> Vec<BTreeSet<u32>> {
    let mut num: BTreeMap<u32, usize> = BTreeMap::new();
    let mut low: BTreeMap<u32, usize> = BTreeMap::new();
    let (mut stack, mut on, mut out) = (Vec::new(), BTreeSet::new(), Vec::new());
    for &root in nodes {
        if num.contains_key(&root) {
            continue;
        }
        let mut work = vec![(root, 0usize)];
        while let Some((x, p)) = work.pop() {
            if p == 0 {
                low.insert(x, num.len());
                num.insert(x, num.len());
                stack.push(x);
                on.insert(x);
            }
            let next = &b[&x].next;
            let mut down = None;
            for (q, y) in next.iter().enumerate().skip(p).filter(|(_, y)| nodes.contains(y)) {
                if !num.contains_key(y) {
                    down = Some((q, *y));
                    break;
                }
                if on.contains(y) {
                    let l = low[&x].min(num[y]);
                    low.insert(x, l);
                }
            }
            if let Some((q, y)) = down {
                work.push((x, q + 1));
                work.push((y, 0));
                continue;
            }
            if low[&x] == num[&x] {
                let mut c = BTreeSet::new();
                while let Some(y) = stack.pop() {
                    on.remove(&y);
                    c.insert(y);
                    if y == x {
                        break;
                    }
                }
                if c.len() > 1 || next.contains(&x) {
                    out.push(c);
                }
            }
            if let Some(&(up, _)) = work.last() {
                let l = low[&up].min(low[&x]);
                low.insert(up, l);
            }
        }
    }
    out
}

/// The loops of `f`, each with the calls it is the innermost loop of.
#[must_use]
pub fn loops(f: &Func, hw: &dyn Fn(u32) -> Option<u16>) -> (Vec<Loop>, BTreeSet<u32>) {
    let b = body(f, hw);
    let all = b.values().filter_map(|i| i.call).collect();
    let mut before: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (&a, i) in &b {
        for &t in &i.next {
            before.entry(t).or_default().push(a);
        }
    }
    let mut out = Vec::new();
    let mut todo = cycles(&b, &b.keys().copied().collect());
    while let Some(c) = todo.pop() {
        // Without its entries the loop is open: what still turns is inside.
        let entry = |a: &u32| before.get(a).is_none_or(|p| p.iter().any(|x| !c.contains(x)));
        let mut rest: BTreeSet<u32> = c.iter().copied().filter(|a| !entry(a)).collect();
        if rest.len() == c.len() {
            rest.pop_first();
        }
        let kids = cycles(&b, &rest);
        let calls =
            c.iter().filter(|a| !kids.iter().any(|k| k.contains(a))).filter_map(|a| b[a].call).collect();
        // `blx rN`.
        let through = |a: &&u32| hw(**a).is_some_and(|h| h & 0xFF87 == 0x4780);
        let pointers = c.iter().filter(|a| !kids.iter().any(|k| k.contains(a))).filter(through).count();
        out.push(Loop { lines: c.iter().map(|a| a / LINE).collect(), calls, pointers });
        todo.extend(kids);
    }
    (out, all)
}

/// A future's own function: its loops turn at an await.
fn future(name: &str) -> bool {
    name.contains("{closure#") || name.contains("Future>::poll") || name.contains("TaskStorage")
}

/// Leads to a panic: not in a turn that goes on.
fn fails(name: &str) -> bool {
    [
        "core::panicking",
        "slice_index_fail",
        "mismatch_fail",
        "unwrap_failed",
        "expect_failed",
        "panic_already",
    ]
    .iter()
    .any(|p| name.contains(p))
}

/// What the check needs of an image.
pub struct Image<'a> {
    pub funcs: Vec<Func>,
    pub clusters: &'a [ClusterInfo],
    pub hw: &'a dyn Fn(u32) -> Option<u16>,
}

impl Image<'_> {
    fn at(&self, a: u32) -> Option<usize> {
        let i = self.funcs.partition_point(|f| f.addr <= a).checked_sub(1)?;
        (a < self.funcs[i].addr + self.funcs[i].size).then_some(i)
    }

    fn cluster(&self, f: &Func) -> Option<&str> {
        self.clusters.iter().find(|c| (c.va..c.va + c.bytes).contains(&f.addr)).map(|c| c.name.as_str())
    }
}

fn lines(f: &Func) -> impl Iterator<Item = u32> + use<> {
    f.addr / LINE..=(f.addr + f.size.max(1) - 1) / LINE
}

fn paged(f: &Func) -> bool {
    (0x20_0000..0x30_0000).contains(&f.addr)
}

/// What a pass says nothing about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unseen {
    /// Futures in a cluster or of the sound's code with a loop that calls
    /// something, which `[loops] futures` does not name. Told by the name, so
    /// closures and functions made for one are among them.
    pub futures: BTreeSet<String>,
    /// Calls through pointers in the loops that were looked at.
    pub pointers: usize,
}

impl std::fmt::Display for Unseen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "not looked at: the loops of {} futures and closures (recorder, tape and others), {} calls through pointers",
            self.futures.len(),
            self.pointers
        )
    }
}

/// See [`Unseen`].
#[must_use]
pub fn unseen(rules: &Loops, image: &Image<'_>) -> Unseen {
    let mut u = Unseen::default();
    for f in image.funcs.iter().filter(|f| paged(f)) {
        if image.cluster(f).is_none() && !rules.sound.iter().any(|p| glob(p, &f.name)) {
            continue;
        }
        let of = loops(f, image.hw).0;
        if future(&f.name) && !rules.futures.iter().any(|p| glob(p, &f.name)) {
            if of.iter().any(|l| l.pointers > 0 || !l.calls.is_empty()) {
                u.futures.insert(f.name.clone());
            }
        } else {
            u.pointers += of.iter().map(|l| l.pointers).sum::<usize>();
        }
    }
    u
}

/// What is wrong with the image: one line per function without a place.
#[must_use]
pub fn problems(rules: &Loops, once: &[Once], rare: &[&str], image: &Image<'_>) -> Vec<String> {
    let mut found: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut used: BTreeSet<usize> = BTreeSet::new();
    let mut calls: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    let known = |s: &BTreeSet<u32>, me: usize| -> BTreeSet<usize> {
        let it = s.iter().filter_map(|&a| image.at(a));
        it.filter(|&i| i != me && !fails(&image.funcs[i].name)).collect()
    };
    for (i, f) in image.funcs.iter().enumerate().filter(|(_, f)| paged(f)) {
        let home = image.cluster(f);
        let listed = rules.futures.iter().any(|p| glob(p, &f.name));
        if !listed && (future(&f.name) || home.is_none() && !rules.sound.iter().any(|p| glob(p, &f.name))) {
            continue;
        }
        for l in loops(f, image.hw).0 {
            // Everything called in a turn, nearest first.
            let mut turn: Vec<usize> = Vec::new();
            let mut todo: Vec<(usize, u32)> = known(&l.calls, i).into_iter().map(|c| (c, 1)).collect();
            while !todo.is_empty() {
                let mut next = Vec::new();
                for (c, d) in std::mem::take(&mut todo) {
                    let g = &image.funcs[c];
                    if turn.contains(&c) {
                        continue;
                    }
                    if let Some(k) = once.iter().position(|o| glob(&o.function, &g.name)) {
                        used.insert(k);
                        continue;
                    }
                    if rare.iter().any(|r| glob(r, &g.name)) {
                        continue;
                    }
                    turn.push(c);
                    if d < DEPTH && paged(g) && image.cluster(g).is_some() {
                        let e = calls.entry(c).or_insert_with(|| known(&loops(g, image.hw).1, c));
                        next.extend(e.iter().map(|&c| (c, d + 1)));
                    }
                }
                todo = next;
            }
            for &c in turn.iter().filter(|&&c| image.funcs[c].addr >= 0x20_0000) {
                let g = &image.funcs[c];
                if paged(g) && image.cluster(g).is_some() {
                    continue;
                }
                let others = turn.iter().filter(|&&o| o != c && paged(&image.funcs[o]));
                let near: BTreeSet<u32> =
                    others.flat_map(|&o| lines(&image.funcs[o])).chain(l.lines.iter().copied()).collect();
                let hit: BTreeSet<u32> = lines(g)
                    .filter(|a| near.iter().any(|b| b != a && b % LINES == a % LINES))
                    .map(|a| a % LINES)
                    .collect();
                let what = if !paged(g) {
                    "is cold or in a bank".to_owned()
                } else if !hit.is_empty() {
                    format!("is in no cluster and shares physical line {hit:?} with it")
                } else if home.is_some() {
                    "is in no cluster of hot.toml, its place is chance".to_owned()
                } else {
                    continue;
                };
                let e = found.entry(g.name.clone()).or_insert_with(|| (f.name.clone(), what.clone()));
                if !hit.is_empty() && !e.1.contains("shares") {
                    *e = (f.name.clone(), what);
                }
            }
        }
    }
    let mut out: Vec<String> =
        found.into_iter().map(|(n, (f, what))| format!("loop of {f}: {n} {what}")).collect();
    // (A feature that is off may leave an entry without its function.)
    for (k, o) in once.iter().enumerate().filter(|(k, _)| !used.contains(k)) {
        if image.funcs.iter().any(|f| glob(&o.function, &f.name)) {
            out.push(format!("rules.toml: [[once]] {} ({k}): no loop calls it", o.function));
        }
    }
    out
}

/// For `xtask stack --check` and `per-block`.
pub fn check(
    elf: &Path,
    layout: &Layout,
    rules: &Loops,
    once: &[Once],
    rare: &[&str],
) -> Result<(Vec<String>, Unseen)> {
    let data = std::fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    let file = object::File::parse(&*data)?;
    let mut code: Vec<(u32, &[u8])> = Vec::new();
    for s in file.sections().filter(|s| s.address() != 0) {
        if let Ok(d) = s.data()
            && !d.is_empty()
        {
            code.push((u32::try_from(s.address())?, d));
        }
    }
    let hw = |a: u32| {
        let (at, d) = code.iter().find(|(s, d)| (*s..*s + d.len() as u32).contains(&a))?;
        let o = (a - at) as usize;
        Some(u16::from_le_bytes([*d.get(o)?, *d.get(o + 1)?]))
    };
    let mut funcs: Vec<Func> = layout
        .sections
        .iter()
        .filter(|s| s.kind == "code" && s.size > 0)
        .map(|s| Func { name: s.symbol.clone(), addr: s.addr & !1, size: s.size })
        .collect();
    funcs.sort_by_key(|f| f.addr);
    let image = Image { funcs, clusters: &layout.clusters, hw: &hw };
    Ok((problems(rules, once, rare, &image), unseen(rules, &image)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: u32 = 0x20_0000;

    fn bl(place: u32, target: u32) -> [u16; 2] {
        let (a, b) = thumb::with_target(place, target, 0xF000, 0xF800).unwrap_or_default();
        [a, b]
    }

    /// `alone` (line 0): a loop that calls `input` (line 3, placed); behind
    /// it a call of `end`. `input` calls `next`, `next` calls `tap`.
    fn image(tap: u32) -> (Vec<Func>, BTreeMap<u32, u16>) {
        let f = |name: &str, line: u32, size| Func { name: name.into(), addr: B + line * LINE, size };
        let funcs =
            vec![f("alone", 0, 14), f("end", 1, 2), f("input", 3, 6), f("next", 4, 6), f("tap", tap, 2)];
        let mut m = BTreeMap::new();
        let mut put = |at: u32, v: &[u16]| {
            for (k, h) in v.iter().enumerate() {
                m.insert(at + 2 * k as u32, *h);
            }
        };
        // nop; bl input; bne -> the bl; bl end; bx lr
        put(B, &[0xBF00]);
        put(B + 2, &bl(B + 2, B + 3 * LINE));
        put(B + 6, &[0xD1FC]);
        put(B + 8, &bl(B + 8, B + LINE));
        put(B + 12, &[0x4770]);
        for (from, to) in [(3, 4), (4, tap)] {
            let a = B + from * LINE;
            put(a, &bl(a, B + to * LINE));
            put(a + 4, &[0x4770]);
        }
        put(B + LINE, &[0x4770]);
        put(B + tap * LINE, &[0x4770]);
        (funcs, m)
    }

    fn placed(line: u32) -> ClusterInfo {
        ClusterInfo { name: format!("c{line}"), sections: 1, va: B + line * LINE, bytes: LINE }
    }

    fn run(tap: u32, clusters: &[u32], once: &[&str]) -> Vec<String> {
        let (funcs, m) = image(tap);
        let clusters: Vec<ClusterInfo> = clusters.iter().map(|&l| placed(l)).collect();
        let once: Vec<Once> =
            once.iter().map(|o| Once { function: (*o).into(), reason: "test".into() }).collect();
        let hw = |a: u32| m.get(&a).copied();
        problems(&Loops::default(), &once, &[], &Image { funcs, clusters: &clusters, hw: &hw })
    }

    /// Bug (2026-12-31, 97aa4ae9): `speech::tap`, called for every frame of
    /// the voice, was in no cluster and in no list, and came onto the line of
    /// the mixer: the screen reader at a sixth of its speed.
    #[test]
    fn regress_the_voices_tap_had_no_place() {
        let e = run(35, &[0, 3, 4], &[]);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].contains("loop of alone: tap is in no cluster and shares physical line {3}"), "{e:?}");
        // On a line of its own it is no better: the next link moves it.
        let e = run(9, &[0, 3, 4], &[]);
        assert!(
            e.len() == 1 && e[0].contains("tap is in no cluster of hot.toml, its place is chance"),
            "{e:?}"
        );
        assert!(run(9, &[0, 3, 4, 9], &[]).is_empty());
    }

    #[test]
    fn exceptions_are_needed() {
        assert!(run(35, &[0, 3, 4], &["tap"]).is_empty());
        // `end` is called behind the loop: no entry needed.
        let e = run(9, &[0, 3, 4, 9], &["end"]);
        assert!(e.len() == 1 && e[0].contains("no loop calls it"), "{e:?}");
    }

    /// A future's loop and a call through a pointer are not looked at: the
    /// result says so.
    #[test]
    fn a_pass_says_what_it_did_not_see() {
        // 0: bl X; 4: blx r3; 6: bne 0.
        let mut v = Vec::from(bl(B, B + LINE));
        v.extend([0x4798, 0xD1FB]);
        let hw = |a: u32| v.get((a.checked_sub(B)? / 2) as usize).copied();
        let of = |name: &str, futures: &[&str]| {
            let rules =
                Loops { sound: vec!["*".into()], futures: futures.iter().map(|s| (*s).into()).collect() };
            let funcs = vec![Func { name: name.into(), addr: B, size: 8 }];
            let u = unseen(&rules, &Image { funcs, clusters: &[], hw: &hw });
            (u.futures.len(), u.pointers)
        };
        assert_eq!(of("mix", &[]), (0, 1));
        assert_eq!(of("capture::{closure#0}", &[]), (1, 0));
        assert_eq!(of("capture::{closure#0}", &["capture*"]), (0, 1));
    }

    #[test]
    fn inner_loops_apart_and_tables_followed() {
        // 0: bl X; 4: bl Y; 8: bne 4; a: bne 0; c: tbb [pc, r0]; 10: 1 entry
        // to 12: b 0.
        let f = Func { name: "f".into(), addr: B, size: 0x14 };
        let (x, y) = (B + 0x400, B + 0x800);
        let mut v = Vec::new();
        v.extend(bl(B, x));
        v.extend(bl(B + 4, y));
        v.extend([0xD1FC, 0xD1F9, 0xE8DF, 0xF000, 0x0101, 0xE7F5]);
        let hw = |a: u32| v.get((a.checked_sub(B)? / 2) as usize).copied();
        let (l, all) = loops(&f, &hw);
        assert_eq!(all, [x, y].into());
        let mut calls: Vec<Vec<u32>> = l.iter().map(|l| l.calls.iter().copied().collect()).collect();
        calls.sort();
        assert_eq!(calls, [vec![x], vec![y]]);
    }
}
