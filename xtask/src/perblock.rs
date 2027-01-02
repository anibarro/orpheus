//! What runs in every block has a place in the code cache (PG-4).
//!
//! The code cache is direct mapped: two functions 32 KiB apart evict each
//! other, and a function in no `hot.toml` cluster lies where the link
//! happens to put it. Vorbis went from 192 to 288 MHz with a merge that did
//! not touch it (2026-12-25), and the ditherer onto `play-pcm`'s lines.
//!
//! * `tests/per-block/counted.toml` (generated, `cargo xtask per-block
//!   --update`): the functions each codec, the DSP chain, the time stretch
//!   and the synth ran per block on the host, counted with callgrind on the
//!   firmware's own crates at its opt-levels, over two lengths, the
//!   difference taken. A function the host inlined and the firmware did not
//!   is added from the firmware's call graph.
//! * `tests/per-block/rules.toml` (by hand): the runs; the player's own
//!   functions, which the host cannot run; what is called there but runs
//!   rarely, and the exceptions, each with a reason.
//! * `xtask stack --check` ([`check`]): each of these functions that is
//!   paged is in a cluster, no two of those that run in the same block
//!   (`with`) lie on one physical line, and none calls a paged function the
//!   lists do not know.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::args::Args;
use crate::linkgraph::{Kind, demangle};
use crate::pagelink::{ClusterInfo, Layout};
use crate::rules::glob;
use crate::stack::{self, Analysis};
use crate::util::{cargo, log, root};

const DIR: &str = "tests/per-block";
const LINE: u32 = 1024;
const LINES: u32 = 32;
/// Calls per block from which a function counts as run per block. FLAC and
/// ALAC hand out a frame of 4,096 in 16 blocks.
const PER_BLOCK: f64 = 0.05;
/// Or this part of the run's instructions, however few the calls.
const SHARE: f64 = 0.005;

fn playback() -> Vec<String> {
    ["output", "playback", "dsp"].map(String::from).into()
}

/// `rules.toml`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default)]
    pub case: Vec<CaseRule>,
    #[serde(default)]
    pub player: Vec<Player>,
    #[serde(default)]
    pub rare: Vec<Rare>,
    /// Runs per block, but may share its lines.
    #[serde(default)]
    pub share: Vec<Rare>,
    /// What the loops of the sound's code call ([`crate::loops`]).
    #[serde(default)]
    pub loops: crate::loops::Loops,
    #[serde(default)]
    pub once: Vec<crate::loops::Once>,
}

/// A run on the host.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseRule {
    pub name: String,
    /// Arguments of the example `per_block` (orpheus-codec-conformance).
    pub args: Vec<String>,
    /// Two lengths in blocks; the difference is counted.
    pub blocks: [u32; 2],
    /// The cases and [`Player`] groups that run in the same block.
    #[serde(default = "playback")]
    pub with: Vec<String>,
    /// Why its functions may lie anywhere.
    pub anywhere: Option<String>,
}

/// Functions of the firmware crate, which only the player runs.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Player {
    pub name: String,
    /// Patterns (`*`), each of which must match while its feature is on.
    pub functions: Vec<String>,
    #[serde(default)]
    pub with: Vec<String>,
    pub anywhere: Option<String>,
}

/// Called from a counted function, but not per block ([`Rules::rare`]), or
/// allowed to share lines ([`Rules::share`]).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rare {
    pub function: String,
    pub reason: String,
}

/// `counted.toml`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Counted {
    /// Paged functions that the listed ones call and that did not run per
    /// block, or that the player's functions called when this was made.
    pub known: BTreeSet<String>,
    pub case: Vec<Case>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    pub run: BTreeSet<String>,
}

/// A function of the linked image.
#[derive(Clone, Debug, Default)]
pub struct Func {
    pub name: String,
    /// In the common part of the code window (not resident, not in a bank).
    pub paged: bool,
    /// Code outside the resident image, banks and cold pages included.
    pub outside: bool,
    pub addr: u32,
    pub size: u32,
    pub calls: Vec<usize>,
}

fn owner(f: &Func, clusters: &[ClusterInfo]) -> Option<String> {
    clusters.iter().find(|c| (c.va..c.va + c.bytes).contains(&f.addr)).map(|c| c.name.clone())
}

/// The physical lines a pair shares, and the cases.
type Met<'a> = (BTreeSet<u32>, BTreeSet<&'a str>);
type Set<'a> = (&'a str, Vec<usize>, &'a [String], bool);

/// Two functions that run in the same block, on one physical line: each
/// evicts the other every time. Said once per pair, with the cases.
fn shared(rules: &Rules, sets: &[Set<'_>], funcs: &[Func]) -> Vec<String> {
    let skip = |f: &Func| rules.rare.iter().chain(&rules.share).any(|r| glob(&r.function, &f.name));
    let mut out = Vec::new();
    let mut pairs: BTreeMap<(usize, usize), Met<'_>> = BTreeMap::new();
    for (case, own, with, anywhere) in sets {
        if *anywhere {
            continue;
        }
        let mut all: BTreeSet<usize> = own.iter().copied().collect();
        for w in *with {
            match sets.iter().find(|s| s.0 == w) {
                Some(s) => all.extend(&s.1),
                None => out.push(format!("per block: {case} runs with {w}, which rules.toml does not have")),
            }
        }
        // Physical line -> address line -> a function on it.
        let mut on: BTreeMap<u32, BTreeMap<u32, usize>> = BTreeMap::new();
        for &i in all.iter().filter(|&&i| funcs[i].paged && !skip(&funcs[i])) {
            let f = &funcs[i];
            for l in f.addr / LINE..=(f.addr + f.size.max(1) - 1) / LINE {
                on.entry(l % LINES).or_default().entry(l).or_insert(i);
            }
        }
        for (line, there) in on {
            let v: Vec<usize> = there.into_values().collect();
            for w in v.windows(2) {
                let e = pairs.entry((w[0], w[1])).or_default();
                e.0.insert(line);
                e.1.insert(case);
            }
        }
    }
    out.extend(pairs.into_iter().map(|((a, b), (l, cases))| {
        let l: Vec<String> = l.iter().map(ToString::to_string).collect();
        let c: Vec<&str> = cases.into_iter().collect();
        let (a, b) = (&funcs[a].name, &funcs[b].name);
        format!("per block ({}): {a} and {b} share physical line {}", c.join(", "), l.join(", "))
    }));
    out
}

/// What is wrong with the image: one line per function and reason.
#[must_use]
pub fn problems(rules: &Rules, counted: &Counted, funcs: &[Func], clusters: &[ClusterInfo]) -> Vec<String> {
    let mut out = Vec::new();
    for c in &rules.case {
        if !counted.case.iter().any(|k| k.name == c.name) {
            out.push(format!("per block: case {} is not counted: `cargo xtask per-block --update`", c.name));
        }
    }
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, f) in funcs.iter().enumerate() {
        by_name.entry(f.name.as_str()).or_default().push(i);
    }
    // (case, functions, what runs with it, exception)
    let mut sets: Vec<Set<'_>> = Vec::new();
    for k in &counted.case {
        let Some(r) = rules.case.iter().find(|r| r.name == k.name) else {
            out.push(format!("per block: counted case {} is not in rules.toml", k.name));
            continue;
        };
        let fs = k.run.iter().filter_map(|n| by_name.get(n.as_str())).flatten().copied().collect();
        sets.push((&k.name, fs, &r.with, r.anywhere.is_some()));
    }
    for p in &rules.player {
        let fs = (0..funcs.len()).filter(|&i| p.functions.iter().any(|g| glob(g, &funcs[i].name))).collect();
        sets.push((&p.name, fs, &p.with, p.anywhere.is_some()));
    }
    let run: BTreeSet<&str> = sets.iter().flat_map(|s| s.1.iter().map(|&i| funcs[i].name.as_str())).collect();
    let known = |n: &str| {
        run.contains(n) || counted.known.contains(n) || rules.rare.iter().any(|r| glob(&r.function, n))
    };
    let mut new: BTreeMap<&str, &str> = BTreeMap::new();
    for (case, fs, _, anywhere) in &sets {
        for &i in fs {
            let f = &funcs[i];
            if rules.rare.iter().any(|r| glob(&r.function, &f.name)) {
                continue;
            }
            for &m in &f.calls {
                if funcs[m].outside && !known(&funcs[m].name) {
                    new.entry(&funcs[m].name).or_insert(&f.name);
                }
            }
            if f.outside && !f.paged && !anywhere {
                out.push(format!("per block ({case}): {} is in a bank or cold", f.name));
            }
            if !f.paged || *anywhere {
                continue;
            }
            if owner(f, clusters).is_none() {
                out.push(format!(
                    "per block ({case}): {} is in no cluster of hot.toml, its place is chance",
                    f.name
                ));
            }
        }
    }
    out.extend(shared(rules, &sets, funcs));
    for (n, from) in new {
        out.push(format!(
            "per block: {n}, called by {from}, is not known: `cargo xtask per-block --update`, or a [[rare]] with its reason"
        ));
    }
    out.sort();
    out.dedup();
    out
}

/// The image as [`problems`] wants it.
fn functions(an: &Analysis) -> Vec<Func> {
    use orpheus_pager::Page;
    (0..an.secs.len())
        .map(|i| {
            let s = &an.secs[i];
            let code = an.kinds[i] == Kind::Code;
            let page = Page::of(s.addr);
            Func {
                name: an.cg.names[i].clone(),
                paged: code && matches!(page, Some(Page::Code(_))),
                outside: code && page.is_some(),
                addr: s.addr,
                size: s.size,
                calls: an.cg.calls[i].iter().map(|&(m, _)| m).collect(),
            }
        })
        .collect()
}

fn read<T: for<'a> Deserialize<'a>>(name: &str) -> Result<T> {
    let p = root().join(DIR).join(name);
    let t = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
    toml::from_str(&t).with_context(|| format!("parse {}", p.display()))
}

/// What the loops call has a place ([`crate::loops`]).
fn loops(rules: &Rules, elf: &Path, layout: &Layout) -> Result<(Vec<String>, crate::loops::Unseen)> {
    let rare: Vec<&str> = rules.rare.iter().map(|r| r.function.as_str()).collect();
    crate::loops::check(elf, layout, &rules.loops, &rules.once, &rare)
}

/// For `xtask stack --check`.
pub fn check(an: &Analysis, elf: &Path, layout: &Layout) -> Result<Vec<String>> {
    let rules: Rules = read("rules.toml")?;
    let mut out = problems(&rules, &read("counted.toml")?, &functions(an), &layout.clusters);
    let (wrong, unseen) = loops(&rules, elf, layout)?;
    // With a pass too: it says nothing about these.
    log(&format!("  loops {unseen}"));
    out.extend(wrong);
    Ok(out)
}

/// Calls and own instructions of each function.
type Counts = BTreeMap<String, (u64, u64)>;

/// The functions in a callgrind file.
fn parse_callgrind(text: &str) -> Counts {
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut out: Counts = BTreeMap::new();
    let (mut cur, mut callee, mut inclusive) = (String::new(), String::new(), false);
    let mut name = |s: &str| -> String {
        let (id, rest) = s.split_once(' ').unwrap_or((s, ""));
        if !rest.is_empty() {
            // `'2`: a level of recursion.
            let n = rest.rsplit_once('\'').filter(|(_, d)| d.parse::<u32>().is_ok()).map_or(rest, |(n, _)| n);
            names.insert(id.into(), n.into());
        }
        names.get(id).cloned().unwrap_or_default()
    };
    for l in text.lines() {
        if let Some(s) = l.strip_prefix("fn=") {
            cur = name(s);
        } else if let Some(s) = l.strip_prefix("cfn=") {
            callee = name(s);
        } else if let Some(s) = l.strip_prefix("calls=") {
            let n = s.split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            out.entry(callee.clone()).or_default().0 += n;
            // The next line is the callee's inclusive cost.
            inclusive = true;
        } else if l.starts_with(|c: char| c.is_ascii_digit() || "+-*".contains(c))
            && !std::mem::take(&mut inclusive)
        {
            let n = l.split(' ').nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
            out.entry(cur.clone()).or_default().1 += n;
        }
    }
    out
}

/// One run: blocks done, and the functions.
fn callgrind(exe: &Path, args: &[String], n: u32, out: &Path) -> Result<(u32, Counts)> {
    let r = Command::new("valgrind")
        .arg("--tool=callgrind")
        .arg(format!("--callgrind-out-file={}", out.display()))
        .arg(exe)
        .args(args)
        .arg(n.to_string())
        .current_dir(root())
        .output()
        .context("run valgrind (package `valgrind`)")?;
    let text = String::from_utf8_lossy(&r.stdout);
    let Some(done) = text.split("blocks=").nth(1).and_then(|s| s.split_whitespace().next()?.parse().ok())
    else {
        bail!("per_block {args:?} {n}: {text}{}", String::from_utf8_lossy(&r.stderr));
    };
    let c = parse_callgrind(&std::fs::read_to_string(out)?);
    std::fs::remove_file(out)?;
    Ok((done, c))
}

/// Per block, from the difference of two runs: the functions called at least
/// [`PER_BLOCK`] times, or with [`SHARE`] of the instructions.
fn per_block(a: &(u32, Counts), b: &(u32, Counts)) -> Result<BTreeSet<String>> {
    if b.0 <= a.0 {
        bail!("the longer run did no more blocks ({} and {})", a.0, b.0);
    }
    let blocks = f64::from(b.0 - a.0);
    let sum = |m: &Counts| m.values().map(|v| v.1).sum::<u64>();
    let all = sum(&b.1).saturating_sub(sum(&a.1)) as f64;
    Ok(b.1
        .iter()
        .filter(|(n, (calls, own))| {
            let before = a.1.get(*n).copied().unwrap_or_default();
            calls.saturating_sub(before.0) as f64 / blocks >= PER_BLOCK
                || all > 0.0 && own.saturating_sub(before.1) as f64 >= SHARE * all
        })
        .map(|(n, _)| n.clone())
        .collect())
}

/// An example with the firmware's profile (`fw/Cargo.toml`).
pub(crate) fn build_example(package: &str, example: &str) -> Result<std::path::PathBuf> {
    let fw: toml::Table = toml::from_str(&std::fs::read_to_string(root().join("fw/Cargo.toml"))?)?;
    let release =
        fw.get("profile").and_then(|p| p.get("release")).context("fw/Cargo.toml: [profile.release]")?;
    let level = |t: &toml::Value| t.get("opt-level").map(ToString::to_string);
    let mut c = cargo();
    c.args(["build", "--release", "--quiet", "-p", package, "--example", example]);
    let mut set = |k: &str, v: &str| {
        c.args(["--config", &format!("profile.release.{k}={v}")]);
    };
    set("lto", "\"fat\"");
    set("codegen-units", "1");
    set("debug", "1");
    set("opt-level", &level(release).context("fw/Cargo.toml: opt-level")?);
    if let Some(p) = release.get("package").and_then(toml::Value::as_table) {
        for (name, t) in p.iter().filter(|(n, _)| n.starts_with("orpheus-")) {
            if let Some(l) = level(t) {
                set(&format!("package.{name}.opt-level"), &l);
            }
        }
    }
    let dir = root().join("target/per-block");
    c.arg("--target-dir").arg(&dir);
    // As fw/.cargo/config.toml.
    c.env("RUSTFLAGS", "-C llvm-args=-inline-threshold=50").env("CARGO_INCREMENTAL", "0");
    crate::util::run(&mut c)?;
    Ok(dir.join("release/examples").join(example))
}

/// `cargo xtask per-block [--update] [--bin NAME | --elf FILE]`.
pub fn cmd(args: &mut Args) -> Result<String> {
    let update = args.flag("update");
    let only_loops = args.flag("loops");
    let (elf, map) = stack::artefact_paths(args)?;
    if only_loops {
        // Of any image: it needs no map.
        let (r, layout): (Rules, _) =
            (read("rules.toml")?, Layout::load(&elf.with_file_name("layout.json"))?);
        let (e, unseen) = loops(&r, &elf, &layout)?;
        for f in &unseen.futures {
            log(&format!("  not looked at: {f}"));
        }
        if !e.is_empty() {
            bail!("{}", e.join("; "));
        }
        return Ok(format!("what the loops of the sound's code call has a place; {unseen}"));
    }
    let an = stack::load(&elf, &map)?;
    let layout = Layout::load(&elf.with_file_name("layout.json"))?;
    if !update {
        let e = check(&an, &elf, &layout)?;
        if !e.is_empty() {
            bail!("{}", e.join("; "));
        }
        let r: Rules = read("rules.toml")?;
        let any = r.case.iter().map(|c| (&c.name, &c.anywhere));
        for (n, why) in any.chain(r.player.iter().map(|p| (&p.name, &p.anywhere))) {
            if let Some(why) = why {
                log(&format!("  anywhere: {n}: {why}"));
            }
        }
        for x in &r.once {
            log(&format!("  once: {}: {}", x.function, x.reason));
        }
        for (what, list) in [("rare", &r.rare), ("shares", &r.share)] {
            for x in list {
                log(&format!("  {what}: {}: {}", x.function, x.reason));
            }
        }
        return Ok("every counted function has its place".into());
    }
    let rules: Rules = read("rules.toml")?;
    let old: Counted = read("counted.toml").unwrap_or_default();
    let funcs = functions(&an);
    let exe = build_example("orpheus-codec-conformance", "per_block")?;
    let host = host_names(&exe)?;
    let tmp = root().join("target/per-block");
    let mut new = Counted::default();
    let results: Vec<Result<BTreeSet<String>>> = std::thread::scope(|s| {
        let mut out = Vec::new();
        // Four at a time.
        for (k, chunk) in rules.case.chunks(4).enumerate() {
            let hs: Vec<_> = chunk
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let (exe, file) = (&exe, tmp.join(format!("cg-{k}-{i}")));
                    s.spawn(move || {
                        let a = callgrind(exe, &c.args, c.blocks[0], &file)?;
                        let b = callgrind(exe, &c.args, c.blocks[1], &file)?;
                        per_block(&a, &b).with_context(|| c.name.clone())
                    })
                })
                .collect();
            out.extend(hs.into_iter().map(|h| h.join().unwrap_or_else(|_| bail!("a run panicked"))));
        }
        out
    });
    for (c, r) in rules.case.iter().zip(results) {
        let run = complete(&r?, &host, &rules, &funcs);
        log(&format!("  {}: {} functions per block", c.name, run.len()));
        new.case.push(Case { name: c.name.clone(), run });
    }
    new.known = known(&rules, &new, &funcs);
    // A count proves the others; `FlacDecoder::metadata` stood here as "once
    // a file" and was called in every block.
    for f in funcs.iter().filter(|f| f.outside && !host.contains(&f.name)) {
        if let Some(r) = rules.rare.iter().find(|r| glob(&r.function, &f.name)) {
            log(&format!("  not in the host's binary, so not counted: is it rare? {}: {}", f.name, r.reason));
        }
    }
    for k in &new.case {
        let was = old.case.iter().find(|o| o.name == k.name);
        for n in k.run.iter().filter(|n| was.is_none_or(|w| !w.run.contains(*n))) {
            log(&format!("  + {}: {n}", k.name));
        }
    }
    for n in new.known.difference(&old.known) {
        log(&format!("  called, not per block as far as counted: {n}"));
    }
    let text = format!(
        "# Generated by `cargo xtask per-block --update`; do not edit. What it is for\n# and how it is made: xtask/src/perblock.rs, 07 §5.6.\n{}",
        toml::to_string_pretty(&new)?
    );
    std::fs::write(root().join(DIR).join("counted.toml"), text)?;
    Ok(format!("{} cases, {} known callees", new.case.len(), new.known.len()))
}

/// The functions the host binary has.
fn host_names(exe: &Path) -> Result<BTreeSet<String>> {
    use object::{Object as _, ObjectSymbol as _};
    let data = std::fs::read(exe)?;
    let f = object::File::parse(&*data)?;
    Ok(f.symbols().filter_map(|s| s.name().ok()).map(demangle).collect())
}

/// The counted functions the firmware has, and what these call there that
/// the host had inlined (`VorbisDecoder::step`), less the rare ones.
fn complete(
    run: &BTreeSet<String>,
    host: &BTreeSet<String>,
    rules: &Rules,
    funcs: &[Func],
) -> BTreeSet<String> {
    let mut todo: Vec<usize> = (0..funcs.len()).filter(|&i| run.contains(&funcs[i].name)).collect();
    let mut out: BTreeSet<String> = todo.iter().map(|&i| funcs[i].name.clone()).collect();
    while let Some(i) = todo.pop() {
        for &m in &funcs[i].calls {
            let f = &funcs[m];
            if f.outside
                && !host.contains(&f.name)
                && f.name.contains("orpheus_")
                && !rules.rare.iter().any(|r| glob(&r.function, &f.name))
                && out.insert(f.name.clone())
            {
                todo.push(m);
            }
        }
    }
    out
}

/// Every other paged function the listed ones call.
fn known(rules: &Rules, counted: &Counted, funcs: &[Func]) -> BTreeSet<String> {
    let run = |n: &str| counted.case.iter().any(|c| c.run.contains(n));
    let player = |n: &str| rules.player.iter().any(|p| p.functions.iter().any(|g| glob(g, n)));
    funcs
        .iter()
        .filter(|f| run(&f.name) || player(&f.name))
        .flat_map(|f| f.calls.iter().map(|&m| &funcs[m]))
        .filter(|f| f.outside && !run(&f.name) && !player(&f.name))
        .filter(|f| !rules.rare.iter().any(|r| glob(&r.function, &f.name)))
        .map(|f| f.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cluster(name: &str, line: u32, lines: u32) -> ClusterInfo {
        ClusterInfo { name: name.into(), sections: 1, va: 0x20_0000 + line * LINE, bytes: lines * LINE }
    }

    fn func(name: &str, line: u32, size: u32, calls: &[usize]) -> Func {
        Func {
            name: name.into(),
            paged: true,
            outside: true,
            addr: 0x20_0000 + line * LINE,
            size,
            calls: calls.to_vec(),
        }
    }

    /// Found while writing the check (2026-12-26): FLAC's residual, a third
    /// of its work, runs once per 16 blocks and was not in the list.
    #[test]
    fn regress_per_frame_code_of_flac_not_counted() {
        let run = |k: u64| {
            let f = [
                ("residual", (k, 9_000 * k)),
                ("decode", (16 * k, 16_000 * k)),
                ("open", (1, 50_000)),
                ("log", (k / 4, k)),
            ];
            (16 * k as u32, f.map(|(n, v)| (n.to_string(), v)).into_iter().collect())
        };
        let got = per_block(&run(1), &run(5)).unwrap();
        assert_eq!(got.into_iter().collect::<Vec<_>>(), ["decode", "residual"]);
        // Few calls, much work.
        let one = |k: u32, c: u64| {
            (
                k,
                BTreeMap::from([
                    ("big".to_string(), (c, 1000 * c)),
                    ("rest".to_string(), (9 * u64::from(k), 9)),
                ]),
            )
        };
        assert!(per_block(&one(100, 1), &one(200, 3)).unwrap().contains("big"));
        assert!(per_block(&run(1), &run(1)).is_err());
    }

    fn lists(run: &[&str]) -> (Rules, Counted) {
        let rules = toml::from_str(
            "[[case]]\nname = \"vorbis\"\nargs = []\nblocks = [1, 2]\nwith = [\"playback\"]\n\
             [[player]]\nname = \"playback\"\nfunctions = [\"play_block\"]\n\
             [[rare]]\nfunction = \"setup::*\"\nreason = \"once a file\"\n",
        )
        .unwrap();
        let run = run.iter().map(|s| (*s).to_string()).collect();
        (rules, Counted { known: BTreeSet::new(), case: vec![Case { name: "vorbis".into(), run }] })
    }

    /// 2026-12-25: a merge that did not touch Vorbis moved its `step` and
    /// `audio_packet`, which were in no cluster, onto `play-block`'s lines:
    /// 1,351 to 1,855 line loads a second, 192 to 288 MHz, found on the
    /// player.
    #[test]
    fn regress_per_block_code_placed_by_chance() {
        let (r, c) = lists(&["decode", "step"]);
        let hot = [cluster("play-block", 23, 11), cluster("vorbis-frame", 40, 10)];
        let play = func("play_block", 23, 11 * LINE, &[]);
        // `decode` in its cluster; `step` in none, clear of the others.
        let f = [func("decode", 40, 100, &[1]), func("step", 204, 1376, &[]), play.clone()];
        let p = problems(&r, &c, &f, &hot);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("step is in no cluster"), "{p:?}");
        // On `play-block`'s lines (31 and 0): both are said.
        let f = [func("decode", 40, 100, &[1]), func("step", 223, 1376, &[]), play.clone()];
        let p = problems(&r, &c, &f, &hot);
        assert!(p.iter().any(|e| e.contains("play_block and step share physical line 0, 31")), "{p:?}");
        // In the cluster: nothing.
        let f = [func("decode", 40, 100, &[1]), func("step", 41, 1376, &[]), play];
        assert_eq!(problems(&r, &c, &f, &hot), Vec::<String>::new());
    }

    /// 2026-12-26, on the player: FLAC with the equaliser on went from 579
    /// to 834 line loads a second, 96 to 144 MHz, and 96 kHz files stopped.
    /// `FlacDecoder::metadata`, called in every block to find nothing to do,
    /// lay in one cluster (`gapless-join`) and `Ditherer::quantize` in
    /// another (`play-bits`), both on line 6: neither is `play-pcm`'s.
    #[test]
    fn regress_two_clusters_of_one_block_on_a_line() {
        let (mut r, c) = lists(&["decode", "metadata", "quantize"]);
        let hot =
            [cluster("gapless-join", 0, 12), cluster("play-bits", 34, 5), cluster("vorbis-frame", 40, 10)];
        let f = |quantize| {
            [
                func("decode", 40, 100, &[1]),
                func("metadata", 5, 1100, &[]),
                func("quantize", quantize, 504, &[]),
            ]
        };
        let p = problems(&r, &c, &f(38), &hot);
        assert_eq!(p, ["per block (vorbis): metadata and quantize share physical line 6"]);
        assert_eq!(problems(&r, &c, &f(36), &hot), Vec::<String>::new());
        r.share.push(Rare { function: "metadata".into(), reason: "once per block".into() });
        assert_eq!(problems(&r, &c, &f(38), &hot), Vec::<String>::new());
        r.case[0].with.push("dps".into());
        assert!(problems(&r, &c, &f(36), &hot)[0].contains("runs with dps, which"));
    }

    /// 2026-12-31, found in the disassembly: `log_due`, asked after every
    /// block, was in no cluster and on line 31 with `play_file`'s loop, two
    /// line loads a block, 172 to 375 blocks a second. It was not in the list
    /// of what a block runs, so nothing failed.
    #[test]
    fn regress_the_question_for_a_log_had_no_place() {
        let rules: toml::Table = toml::from_str(include_str!("../../tests/per-block/rules.toml")).unwrap();
        let hot: toml::Table = toml::from_str(include_str!("../../hot.toml")).unwrap();
        let has = |t: &toml::Table, list: &str, name: &str, of: &str| {
            t[list].as_array().unwrap().iter().any(|e| {
                e["name"].as_str() == Some(name)
                    && e[of]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s.as_str() == Some("firmware::audio::log_due"))
            })
        };
        assert!(has(&rules, "player", "playback", "functions"), "it is not counted");
        assert!(has(&hot, "cluster", "play-pcm", "symbols"), "it has no place");
    }

    /// A function split off a counted one, or new in it, is not in the
    /// lists: an error until it is counted or given a reason.
    #[test]
    fn a_new_callee_is_not_known() {
        let (r, c) = lists(&["decode"]);
        let hot = [cluster("vorbis-frame", 40, 10)];
        let f = [
            func("decode", 40, 100, &[1, 2, 3]),
            func("step", 41, 9, &[]),
            func("setup::book", 90, 9, &[]),
            {
                let mut m = func("memcpy", 0, 9, &[]);
                (m.paged, m.outside) = (false, false);
                m
            },
        ];
        let p = problems(&r, &c, &f, &hot);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("step, called by decode, is not known"), "{p:?}");
    }

    #[test]
    fn exceptions_banks_and_missing_cases() {
        let (mut r, c) = lists(&["decode"]);
        let mut f = [func("decode", 50, 100, &[]), func("play_block", 18, 100, &[])];
        let hot = [cluster("play-pcm", 18, 5)];
        assert_eq!(problems(&r, &c, &f, &hot).len(), 2);
        r.case[0].anywhere = Some("larger than the cache".into());
        assert_eq!(problems(&r, &c, &f, &hot), Vec::<String>::new());
        r.case[0].anywhere = None;
        f[0].paged = false;
        let p = problems(&r, &c, &f, &hot);
        assert!(p.len() == 1 && p[0].contains("in a bank or cold"), "{p:?}");
        r.case.push(CaseRule { name: "opus".into(), ..CaseRule::default() });
        assert!(problems(&r, &c, &[], &hot)[0].contains("case opus is not counted"));
    }

    #[test]
    fn callgrind_files() {
        let t = "version: 1\nfn=(1) main\n0 10\ncfn=(2) dec::step\ncalls=3 0\n0 900\n+1 5\nfn=(2)\n0 300\n\
                 cfn=(3) dec::walk'2\ncalls=6 0\n0 60\nfn=(3)\n0 60\n";
        let c = parse_callgrind(t);
        assert_eq!(c["main"], (0, 15));
        assert_eq!(c["dec::step"], (3, 300));
        assert_eq!(c["dec::walk"], (6, 60));
        let b = (40, BTreeMap::from([("dec::step".to_string(), (35, 0)), ("open".to_string(), (1, 0))]));
        let run = per_block(&(8, BTreeMap::from([("dec::step".to_string(), (3, 0))])), &b).unwrap();
        assert_eq!(run.into_iter().collect::<Vec<_>>(), ["dec::step"]);
        assert!(per_block(&b, &b).is_err());
    }

    /// The checked-in lists belong together, and every exception says why.
    #[test]
    fn lists_are_complete() {
        let r: Rules = read("rules.toml").unwrap();
        let c: Counted = read("counted.toml").unwrap();
        let names = |v: Vec<&String>| v.into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(
            names(r.case.iter().map(|x| &x.name).collect()),
            names(c.case.iter().map(|x| &x.name).collect())
        );
        assert!(c.case.iter().all(|k| !k.run.is_empty()));
        let why = r.case.iter().filter_map(|c| c.anywhere.as_ref());
        let why = why.chain(r.player.iter().filter_map(|p| p.anywhere.as_ref()));
        assert!(
            why.chain(r.rare.iter().map(|x| &x.reason))
                .chain(r.share.iter().map(|x| &x.reason))
                .all(|w| w.len() > 10)
        );
    }
}
