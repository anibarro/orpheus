//! `xtask verify-report [FILE]` (VER-11): writes the inventory tables of the
//! verification report from files in the tree, between the lines
//! `<!-- generated: NAME -->` and `<!-- end -->`; everything else in the
//! report is written by hand. The report is a snapshot of one commit, so no
//! gate compares it with a later tree.
//!
//! Percentages are cut, never rounded up: 99.999 % is 99.99.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::args::Args;
use crate::settings_matrix;
use crate::util::root;

/// The report the release refers to.
const REPORT: &str = "docs/verification/report-2026-12.md";

pub fn cmd(args: &mut Args) -> Result<String> {
    let path = args.next_positional().map_or_else(|| root().join(REPORT), PathBuf::from);
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let (out, n) = fill(&text, |name| match name {
        "coverage" => coverage(&read("metrics/coverage.csv")?),
        "fuzz" => fuzz(),
        "regress" => regress(),
        "soak" => soak(&read("metrics/soak/history.csv")?),
        "settings" => settings(),
        "size" => size(&read("metrics/static.csv")?),
        _ => bail!("no table is called `{name}`"),
    })?;
    std::fs::write(&path, out)?;
    Ok(format!("{n} table(s) written into {}", path.display()))
}

fn read(p: &str) -> Result<String> {
    std::fs::read_to_string(root().join(p)).with_context(|| p.to_string())
}

/// Replace the body of every generated block.
fn fill(text: &str, table: impl Fn(&str) -> Result<String>) -> Result<(String, usize)> {
    let (mut out, mut n, mut inside) = (String::new(), 0, false);
    for l in text.lines() {
        if inside && l != "<!-- end -->" {
            continue;
        }
        inside = false;
        out.push_str(l);
        out.push('\n');
        if let Some(name) = l.strip_prefix("<!-- generated: ").and_then(|r| r.strip_suffix(" -->")) {
            let _ = write!(out, "\n{}\n", table(name)?);
            (n, inside) = (n + 1, true);
        }
    }
    if inside {
        bail!("a generated table without `<!-- end -->`");
    }
    Ok((out, n))
}

/// `part` of `total` in percent, two places, cut.
fn pct(part: u64, total: u64) -> String {
    if total == 0 {
        return "–".into();
    }
    let h = part * 10_000 / total;
    format!("{}.{:02}", h / 100, h % 100)
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The newest rows of `source` (the file is in order of recording).
fn newest<'a>(csv: &'a str, source: &str) -> Vec<Vec<&'a str>> {
    let rows: Vec<Vec<&str>> =
        csv.lines().skip(1).map(|l| l.split(',').collect()).filter(|f: &Vec<&str>| f.len() == 12).collect();
    let last = rows.iter().rev().find(|f| f[2] == source).map(|f| f[0]);
    rows.into_iter().filter(|f| f[2] == source && Some(f[0]) == last).collect()
}

fn coverage(csv: &str) -> Result<String> {
    let (host, fuzz) = (newest(csv, "host"), newest(csv, "fuzz"));
    let (Some(h), Some(z)) = (host.first(), fuzz.first()) else { bail!("no `host` or no `fuzz` rows") };
    let n = |f: &[&str], i: usize| f[i].parse::<u64>().unwrap_or(0);
    let mut t = format!(
        "Host tests: commit `{}`, {}. Fuzz corpora alone: commit `{}`, {}.\n\n\
         | Crate | Lines % | Regions % | Regions not reached | Branches % | Fuzz alone, regions % |\n\
         |---|---:|---:|---:|---:|---:|\n",
        h[0], h[1], z[0], z[1]
    );
    let mut rows: Vec<_> = host.iter().collect();
    rows.sort_by_key(|f| (f[3] == "TOTAL", f[3]));
    for f in rows {
        let bold = if f[3] == "TOTAL" { "**" } else { "" };
        let fz = fuzz.iter().find(|z| z[3] == f[3]).map_or("–".into(), |z| pct(n(z, 7), n(z, 6)));
        let _ = writeln!(
            t,
            "| {bold}{}{bold} | {} | {} | {} | {} | {fz} |",
            f[3],
            pct(n(f, 5), n(f, 4)),
            pct(n(f, 7), n(f, 6)),
            thousands(n(f, 6) - n(f, 7)),
            pct(n(f, 10), n(f, 9)),
        );
    }
    Ok(t)
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(files(&p)) } else { out.push(p) }
    }
    out.sort();
    out
}

fn stem(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn fuzz() -> Result<String> {
    let mut projects = vec![root().join("sim")];
    for top in ["crates", "crates/codecs"] {
        projects.extend(std::fs::read_dir(root().join(top))?.flatten().map(|e| e.path()));
    }
    projects.sort();
    let mut t = String::from("| Part | Targets | Inputs kept | Size, KB |\n|---|---|---:|---:|\n");
    let mut sum = (0, 0, 0);
    for p in projects {
        let targets: Vec<String> = files(&p.join("fuzz/fuzz_targets")).iter().map(|f| stem(f)).collect();
        if targets.is_empty() {
            continue;
        }
        let inputs: Vec<PathBuf> =
            targets.iter().flat_map(|n| files(&root().join("tests/fuzz-corpus").join(n))).collect();
        let bytes: u64 = inputs.iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
        let _ = writeln!(
            t,
            "| {} | {} | {} | {} |",
            p.strip_prefix(root()).unwrap_or(&p).display(),
            targets.join(", "),
            thousands(inputs.len() as u64),
            thousands(bytes / 1000)
        );
        sum = (sum.0 + targets.len(), sum.1 + inputs.len() as u64, sum.2 + bytes);
    }
    let _ = writeln!(
        t,
        "| **Total** | **{}** | **{}** | **{}** |",
        sum.0,
        thousands(sum.1),
        thousands(sum.2 / 1000)
    );
    Ok(t)
}

/// The names of the functions `regress_…` in a source text.
fn regress_names(src: &str) -> impl Iterator<Item = &str> {
    src.lines()
        .filter_map(|l| l.trim_start().strip_prefix("fn "))
        .filter(|r| r.starts_with("regress_"))
        .map(|r| r.split(['(', '<']).next().unwrap_or(r))
}

fn regress() -> Result<String> {
    let mut tests: BTreeMap<String, u64> = BTreeMap::new();
    let list = read("docs/regressions.md")?;
    let mut unlisted = 0;
    for top in ["crates", "fw", "sim", "xtask"] {
        for f in files(&root().join(top)).iter().filter(|f| f.extension().is_some_and(|e| e == "rs")) {
            if f.components().any(|c| c.as_os_str() == "target") {
                continue;
            }
            let src = std::fs::read_to_string(f)?;
            let n = regress_names(&src).count() as u64;
            unlisted += regress_names(&src).filter(|t| !list.contains(*t)).count();
            let rel = f.strip_prefix(root())?;
            let depth = if rel.starts_with("crates/codecs") {
                3
            } else {
                usize::from(top == "crates" || top == "fw") + 1
            };
            let part: PathBuf = rel.components().take(depth).collect();
            *tests.entry(part.display().to_string()).or_default() += n;
        }
    }
    let mut t = String::from("| Part | Tests named `regress_…` |\n|---|---:|\n");
    for (p, n) in tests.iter().filter(|(_, n)| **n > 0) {
        let _ = writeln!(t, "| {p} | {n} |");
    }
    let _ = writeln!(t, "| **Total** | **{}** |", tests.values().sum::<u64>());
    let mut kept: BTreeMap<String, u64> = BTreeMap::new();
    let dir = root().join("tests/regress");
    for f in files(&dir) {
        let area =
            f.strip_prefix(&dir)?.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
        *kept.entry(area.unwrap_or_default()).or_default() += 1;
    }
    let list: Vec<String> = kept.iter().map(|(a, n)| format!("{a} {n}")).collect();
    let _ = write!(
        t,
        "\n{unlisted} of them are not named in the list.\n\nInputs kept in `tests/regress/`: {} files in {} areas ({}).\n",
        kept.values().sum::<u64>(),
        kept.len(),
        list.join(", ")
    );
    Ok(t)
}

fn soak(csv: &str) -> Result<String> {
    let mut lines = csv.lines();
    let head: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let col = |n: &str| head.iter().position(|h| *h == n).with_context(|| format!("no column `{n}`"));
    let (date, sc, min, pass, under) =
        (col("date")?, col("scenario")?, col("minutes")?, col("pass")?, col("underruns_total")?);
    // runs, passed, tenths of a minute, longest, underruns, last date
    let mut by: BTreeMap<&str, (u64, u64, u64, u64, u64, &str)> = BTreeMap::new();
    for l in lines {
        let f: Vec<&str> = l.split(',').collect();
        let tenths = f[min].replace('.', "").parse::<u64>()?;
        let e = by.entry(f[sc]).or_default();
        *e = (
            e.0 + 1,
            e.1 + u64::from(f[pass] == "1"),
            e.2 + tenths,
            e.3.max(tenths),
            e.4 + f[under].parse::<u64>()?,
            f[date],
        );
    }
    let mut t = String::from(
        "| Scenario | Runs | Passed | All runs, min | Longest, min | Underruns | Last run |\n|---|---:|---:|---:|---:|---:|---|\n",
    );
    for (s, (runs, ok, sum, max, under, last)) in by {
        let _ = writeln!(
            t,
            "| `{s}` | {runs} | {ok} | {}.{} | {}.{} | {under} | {}-{}-{} |",
            sum / 10,
            sum % 10,
            max / 10,
            max % 10,
            &last[..4],
            &last[4..6],
            &last[6..8]
        );
    }
    Ok(t)
}

fn settings() -> Result<String> {
    let m = settings_matrix::load(&root().join("tests/settings/effects.toml"))?;
    let r = settings_matrix::analyse(&m, &settings_matrix::tree(), &root());
    let mut by: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (id, ctx, why) in &r.excluded {
        by.entry(why).or_default().push(format!("{id} {ctx}"));
    }
    let mut t = format!("{}.\n\n| Not covered | Why |\n|---|---|\n", r.summary());
    for (why, list) in by {
        let _ = writeln!(t, "| {} | {} |", list.join(", "), why.replace('|', "\\|"));
    }
    Ok(t)
}

/// The static figures of every recorded firmware, the browser build left out.
fn size(csv: &str) -> Result<String> {
    let mut builds: Vec<(&str, &str)> = Vec::new();
    let mut v: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for l in csv.lines().skip(1) {
        let f: Vec<&str> = l.splitn(5, ',').collect();
        let (Some(rest), true) = (f.get(4), f.get(2) != Some(&"web")) else { continue };
        if !builds.contains(&(f[0], f[1])) {
            builds.push((f[0], f[1]));
        }
        if f[3] != "stack_frame" && f[3] != "region_bytes" {
            let (key, value) = rest.rsplit_once(',').unwrap_or(("", rest));
            v.insert((f[0], if f[3] == "stack_static" { key.trim_matches('"') } else { f[3] }), value);
        }
    }
    let mut t = String::from(
        "| Commit | Date | Resident, B | `.bss`, B | Code pages | Constant pages | Slot, B | Static stack, worst case, B |\n\
         |---|---|---:|---:|---:|---:|---:|---:|\n",
    );
    for (c, d) in builds.into_iter().filter(|(c, _)| !c.ends_with("-dirty")) {
        let _ = write!(t, "| `{c}` | {d} |");
        for k in ["resident_bytes", "bss_bytes", "code_pages", "rodata_pages", "slot_bytes", "nested"] {
            let s = v.get(&(c, k)).and_then(|s| s.parse().ok()).map_or("not recorded".into(), thousands);
            let _ = write!(t, " {s} |");
        }
        t.push('\n');
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_are_cut_never_rounded_up() {
        assert_eq!(pct(226_272, 260_566), "86.83"); // 86.8386…
        assert_eq!(pct(99_999, 100_000), "99.99");
        assert_eq!(pct(5, 5), "100.00");
        assert_eq!(pct(0, 0), "–");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(123), "123");
    }

    #[test]
    fn only_the_generated_blocks_change() {
        let t = "a\n<!-- generated: x -->\nold\n<!-- end -->\nb\n";
        let (once, n) = fill(t, |name| Ok(format!("[{name}]\n"))).unwrap();
        assert_eq!((once.as_str(), n), ("a\n<!-- generated: x -->\n\n[x]\n\n<!-- end -->\nb\n", 1));
        assert_eq!(fill(&once, |name| Ok(format!("[{name}]\n"))).unwrap().0, once);
        assert!(fill("<!-- generated: x -->\n", |_| Ok(String::new())).is_err());
    }

    #[test]
    fn the_last_recorded_run_of_a_source_counts() {
        let csv =
            "h\na,d1,host,c,2,1,2,1,0,2,1,0\nb,d2,fuzz,c,2,1,4,1,0,2,1,0\nz,d3,host,c,2,2,3,2,0,2,1,0\n";
        let t = coverage(csv).unwrap();
        assert!(
            t.contains("commit `z`, d3") && t.contains("| c | 100.00 | 66.66 | 1 | 50.00 | 25.00 |"),
            "{t}"
        );
    }

    #[test]
    fn every_table_can_be_made_from_the_tree() {
        for t in [
            coverage(&read("metrics/coverage.csv").unwrap()),
            fuzz(),
            regress(),
            soak(&read("metrics/soak/history.csv").unwrap()),
            settings(),
            size(&read("metrics/static.csv").unwrap()),
        ] {
            assert!(t.unwrap().lines().filter(|l| l.starts_with('|')).count() > 2);
        }
    }
}
