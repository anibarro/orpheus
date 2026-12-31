//! `xtask test asan`, `xtask test miri` and `xtask test host32` (07 §3.5,
//! VER-5).
//!
//! * `asan`: the host workspace's lib, bin and integration tests built by the
//!   nightly toolchain (`util::nightly`) with `-Zsanitizer=address` and
//!   `-Zbuild-std` (std instrumented too; mixing is refused by rustc) for
//!   `x86_64-unknown-linux-gnu` in `target/asan/`; LeakSanitizer is part of
//!   ASan on x86_64 Linux and on (`detect_leaks=1`). Then every cargo-fuzz
//!   target under `cargo fuzz run` (ASan is its default sanitizer) over its
//!   corpus directories with `-runs=0` (each input once, no fuzzing). The
//!   log goes to `target/orpheus/asan/`; each sanitizer report is listed
//!   with the test binary or fuzz target that produced it. `--lean` runs one
//!   package at a time without debug info and deletes each package's test
//!   binaries and scratch files after its run (for a nearly full disk), and
//!   refuses to start if that would leave out a test target or a feature of
//!   the workspace's own build ([`left_out`]).
//! * `miri [--crate NAME] [--target TRIPLE] [--limit SECONDS]`: every unit
//!   test of the workspace's libraries alone under `cargo miri test`; what is
//!   over the limit or needs files is named ([`miri`]).
//! * `host32 [--crate NAME]`: the host tests with a `usize` of 32 bits
//!   ([`host32`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::cover::{corpus_dirs, fs_seeds, fuzz_dirs};
use crate::util::{log, nightly, nightly_cargo, out_dir, root};

const HOST: &str = "x86_64-unknown-linux-gnu";

/// `cargo … -p NAME` with the features a build of the whole workspace gives
/// NAME. Without it a package tested alone has its default features only:
/// until 2026-12-26 `asan --lean` left out the tests behind the others
/// (`orpheus-apps`, `orpheus-ui`, `orpheus-rec`) and said nothing.
fn workspace_features(c: &mut Command) -> &mut Command {
    c.args(["-Zfeature-unification", "--config", "resolver.feature-unification=\"workspace\""])
}

/// The test targets a `cargo test` command would build: (package, kind and
/// name of the target) and the features its package gets.
type Targets = BTreeMap<(String, String), BTreeSet<String>>;

/// The test targets in cargo's `--unit-graph` output (nothing is built).
fn unit_graph_tests(json: &str) -> Result<Targets> {
    let g: serde_json::Value = serde_json::from_str(json)?;
    let mut v = Targets::new();
    for i in g["roots"].as_array().into_iter().flatten() {
        let u = &g["units"][usize::try_from(i.as_u64().unwrap_or(u64::MAX))?];
        if u["mode"] != "test" {
            continue;
        }
        // `path+file:///…/orpheus-fs#0.1.0`, or `…/speex#orpheus-codec-speex@0.1.0`
        // where the directory has another name.
        let id = u["pkg_id"].as_str().unwrap_or_default();
        let (path, tail) = id.rsplit_once('#').unwrap_or((id, ""));
        let name = tail.split_once('@').map_or_else(|| path.rsplit('/').next().unwrap_or(path), |(n, _)| n);
        let t = &u["target"];
        let target = format!(
            "{} {}",
            t["kind"][0].as_str().unwrap_or_default(),
            t["name"].as_str().unwrap_or_default()
        );
        let features = u["features"].as_array().into_iter().flatten();
        v.insert(
            (name.to_string(), target),
            features.filter_map(|f| f.as_str().map(str::to_string)).collect(),
        );
    }
    Ok(v)
}

/// The test targets of `cargo test <sel>`.
fn test_targets(tc: &str, sel: &[String], unified: bool) -> Result<Targets> {
    let mut c = nightly_cargo(tc);
    c.current_dir(root()).arg("test").args(sel).args(["--no-run", "-Zunstable-options", "--unit-graph"]);
    if unified {
        workspace_features(&mut c);
    }
    let o = c.output()?;
    if !o.status.success() {
        bail!("cargo --unit-graph {}: {}", sel.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    unit_graph_tests(&String::from_utf8_lossy(&o.stdout))
}

/// What `got` leaves out of `all`, by name: a test target that is not there,
/// or one built without some of its features (its tests behind them are
/// compiled out, and nothing says so).
fn left_out(all: &Targets, got: &Targets) -> Vec<String> {
    all.iter()
        .filter_map(|(k, want)| {
            let what = match got.get(k) {
                None => "not built".to_string(),
                Some(have) => {
                    let less: Vec<&str> = want.difference(have).map(String::as_str).collect();
                    if less.is_empty() {
                        return None;
                    }
                    format!("without {}", less.join(", "))
                }
            };
            Some(format!("{} {}: {what}", k.0, k.1))
        })
        .collect()
}

/// Tests a log announces (`running N tests`) and tests it has results for.
fn test_counts(lines: &[String]) -> (usize, usize) {
    let num = |s: &str| s.trim().split(' ').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
    let mut n = (0, 0);
    for l in lines {
        if let Some(r) = l.strip_prefix("running ").filter(|r| r.ends_with(" test") || r.ends_with(" tests"))
        {
            n.0 += num(r);
        } else if let Some(r) = l.strip_prefix("test result: ").and_then(|r| r.split_once(". ")) {
            // passed; failed; ignored (measured are benches, filtered were not announced)
            n.1 += r.1.split(';').take(3).map(num).sum::<usize>();
        }
    }
    n
}

/// Run `c` with stdout+stderr merged, echoed and saved to `log_path`;
/// returns (success, the output lines).
fn run_logged(c: &mut Command, log_path: &Path) -> Result<(bool, Vec<String>)> {
    let (r, w) = std::io::pipe()?;
    c.stdout(w.try_clone()?).stderr(w);
    let mut child: Child = c.spawn()?;
    // The command keeps its copies of the pipe's write end: close them, or
    // the reader below never sees end of file.
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut f = std::fs::File::create(log_path)?;
    let mut lines = Vec::new();
    for line in BufReader::new(r).lines() {
        let line = line.unwrap_or_default();
        eprintln!("{line}");
        let _ = writeln!(f, "{line}");
        lines.push(line);
    }
    Ok((child.wait()?.success(), lines))
}

/// Sanitizer reports in a log: (`where`, the `SUMMARY:` or `ERROR:` line).
/// `where` is the test binary (`Running …`) or the given default.
fn findings(lines: &[String], default_where: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = default_where.to_string();
    let mut last_test = String::new();
    for l in lines {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("Running ") {
            cur = rest.to_string();
        } else if t.starts_with("test ") && t.ends_with("...") {
            last_test = t.trim_start_matches("test ").trim_end_matches(" ...").to_string();
        } else if t.contains("ERROR: AddressSanitizer")
            || t.contains("ERROR: LeakSanitizer")
            || t.contains("runtime error:")
        {
            let at = if last_test.is_empty() {
                cur.clone()
            } else {
                format!("{cur} (last test started: {last_test})")
            };
            out.push((at, t.to_string()));
        } else if t.starts_with("SUMMARY: AddressSanitizer") || t.starts_with("SUMMARY: LeakSanitizer") {
            // One finding per report: the summary joins its `ERROR:` line.
            match out.last_mut() {
                Some((at, msg)) if at.starts_with(cur.as_str()) && !msg.contains("SUMMARY:") => {
                    msg.push_str(" / ");
                    msg.push_str(t);
                }
                _ => out.push((cur.clone(), t.to_string())),
            }
        }
    }
    out
}

pub fn asan(fuzz_only: bool, lean: bool) -> Result<String> {
    let tc = nightly()?;
    let dir = out_dir().join("asan");
    std::fs::create_dir_all(&dir)?;
    let target_dir = root().join("target").join("asan");
    let mut problems: Vec<String> = Vec::new();
    let mut found: Vec<(String, String)> = Vec::new();
    let mut tests = 0;
    let asan_options = "detect_leaks=1:detect_stack_use_after_return=1:check_initialization_order=1:\
                        strict_init_order=1:abort_on_error=1:symbolize=1";

    if !fuzz_only {
        // (label, cargo package selection and target kinds)
        let kinds = |has_lib: bool| {
            let k: &[&str] = if has_lib { &["--lib", "--bins", "--tests"] } else { &["--bins", "--tests"] };
            k.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
        };
        let whole: Vec<String> = std::iter::once("--workspace".to_string()).chain(kinds(true)).collect();
        let groups: Vec<(String, Vec<String>)> = if lean {
            // The packages, and what must run of them, from the workspace's
            // own build plan.
            let all = test_targets(&tc, &whole, false)?;
            let names: BTreeSet<&String> = all.keys().map(|(p, _)| p).collect();
            let groups: Vec<(String, Vec<String>)> = names
                .into_iter()
                .map(|p| {
                    let lib = all.keys().any(|(q, t)| q == p && t.contains("lib "));
                    (p.clone(), ["-p".to_string(), p.clone()].into_iter().chain(kinds(lib)).collect())
                })
                .collect();
            let mut got = Targets::new();
            for (_, sel) in &groups {
                got.append(&mut test_targets(&tc, sel, true)?);
            }
            let missing = left_out(&all, &got);
            if !missing.is_empty() {
                bail!("--lean would leave out tests of the workspace: {}", missing.join("; "));
            }
            log(&format!(
                "asan: {} packages, {} test targets, as in a build of the workspace",
                groups.len(),
                all.len()
            ));
            groups
        } else {
            vec![("workspace".into(), whole)]
        };
        log(&format!(
            "asan: host tests (lib, bins, integration tests; -Zbuild-std){}",
            if lean { ", one package at a time" } else { "" }
        ));
        let host_log = dir.join("host.log");
        let _ = std::fs::remove_file(&host_log);
        for (label, sel) in &groups {
            let asan_cargo = |extra: &[&str]| {
                let mut c = nightly_cargo(&tc);
                c.current_dir(root())
                    .arg("test")
                    .args(sel)
                    .args(["--no-fail-fast", "-Zbuild-std", "--target", HOST, "--target-dir"])
                    .arg(&target_dir);
                workspace_features(&mut c)
                    .args(extra)
                    .env("RUSTFLAGS", "-Zsanitizer=address")
                    .env("ASAN_OPTIONS", asan_options)
                    .env("CARGO_INCREMENTAL", "0")
                    // The test harness unwinds; with the profile's `panic = "abort"`
                    // -Zbuild-std builds a std that refuses to link.
                    .env("CARGO_PROFILE_DEV_PANIC", "unwind")
                    // Symbols name the frames; line tables cost GBs here.
                    .env("CARGO_PROFILE_DEV_DEBUG", if lean { "0" } else { "line-tables-only" })
                    .env("CARGO_PROFILE_TEST_DEBUG", if lean { "0" } else { "line-tables-only" })
                    .env_remove("RUSTC_WRAPPER");
                c
            };
            let exes = if lean {
                let built = asan_cargo(&["--no-run", "--message-format=json-render-diagnostics"]).output()?;
                crate::cover::executables(&built.stdout)
            } else {
                Vec::new()
            };
            let part = dir.join(format!("host-{label}.log"));
            let (ok, lines) = run_logged(&mut asan_cargo(&[]), &part)?;
            if let (Ok(t), Ok(mut f)) = (
                std::fs::read_to_string(&part),
                std::fs::OpenOptions::new().create(true).append(true).open(&host_log),
            ) {
                let _ = f.write_all(t.as_bytes());
            }
            let _ = std::fs::remove_file(&part);
            let (announced, done) = test_counts(&lines);
            tests += done;
            if done == 0 {
                problems.push(format!("host tests ({label}): 0 tests ran"));
            }
            if done < announced {
                problems
                    .push(format!("host tests ({label}): {announced} tests started, {done} with a result"));
            }
            let f = findings(&lines, &format!("host tests ({label})"));
            if !ok && f.is_empty() {
                let failed: Vec<&String> = lines
                    .iter()
                    .filter(|l| l.contains("error: test failed") || l.contains("error: could not compile"))
                    .collect();
                problems.push(format!(
                    "host tests ({label}) failed without a sanitizer report: {}",
                    failed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" | ")
                ));
            }
            found.extend(f);
            if lean {
                // Free the disk: this package's test binaries and the test
                // scratch files (the fuzz seed images stay for mount_walk).
                for e in exes {
                    let _ = std::fs::remove_file(e);
                }
                let tmp = target_dir.join(HOST).join("tmp");
                if let Ok(rd) = std::fs::read_dir(&tmp) {
                    for e in rd.filter_map(Result::ok) {
                        if e.file_name() != "orpheus-fs" {
                            let _ = std::fs::remove_dir_all(e.path());
                        }
                    }
                }
                if let Ok(rd) = std::fs::read_dir(tmp.join("orpheus-fs")) {
                    for e in rd.filter_map(Result::ok) {
                        if e.file_name() != "fuzz-seeds" {
                            let _ = std::fs::remove_dir_all(e.path());
                        }
                    }
                }
            }
        }
    }

    log("asan: fuzz targets over their corpora (cargo fuzz run … -runs=0)");
    let empty = target_dir.join("fuzz-out");
    let mut targets = 0;
    for fd in fuzz_dirs() {
        for t in &fd.targets {
            targets += 1;
            let out_corpus = empty.join(t);
            let _ = std::fs::remove_dir_all(&out_corpus);
            std::fs::create_dir_all(&out_corpus)?;
            let corpora = corpus_dirs(&fd, t);
            let mut c = nightly_cargo(&tc);
            c.current_dir(&fd.dir)
                .args(["fuzz", "run", "--fuzz-dir", ".", "--target", HOST, "--target-dir"])
                .arg(target_dir.join("fuzz"))
                .arg(t)
                .arg(&out_corpus)
                .args(&corpora)
                .args(["--", "-runs=0", "-rss_limit_mb=4096", "-timeout=120"])
                .env("ASAN_OPTIONS", asan_options)
                .env_remove("RUSTFLAGS")
                .env_remove("RUSTC_WRAPPER");
            if let Some(s) = fs_seeds(&target_dir) {
                c.env("ORPHEUS_FS_SEEDS", s);
            }
            let (ok, lines) = run_logged(&mut c, &dir.join(format!("fuzz-{t}.log")))?;
            let mut f = findings(&lines, &format!("fuzz target {t}"));
            // The input that crashed: libFuzzer names the artifact it saved.
            if let Some(a) = lines.iter().find(|l| l.contains("Test unit written to")) {
                for x in &mut f {
                    x.0 = format!("{} [{}]", x.0, a.trim());
                }
            }
            if !ok && f.is_empty() {
                let tail: Vec<&str> = lines.iter().rev().take(4).map(String::as_str).collect();
                problems.push(format!(
                    "fuzz target {t} failed: {}",
                    tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
                ));
            }
            found.extend(f);
            let n: usize = corpora.iter().map(|d| std::fs::read_dir(d).map_or(0, Iterator::count)).sum();
            log(&format!("asan: fuzz target {t}: {n} corpus inputs{}", if ok { ", clean" } else { "" }));
        }
    }
    let _ = std::fs::remove_dir_all(&empty);

    let mut report = String::new();
    for (w, l) in &found {
        report.push_str(&format!("{w}: {l}\n"));
    }
    std::fs::write(dir.join("findings.txt"), &report)?;
    log(&format!("asan: {tests} host tests, {targets} fuzz targets run"));
    if !found.is_empty() || !problems.is_empty() {
        for (w, l) in &found {
            log(&format!("  FINDING {w}: {l}"));
        }
        for p in &problems {
            log(&format!("  PROBLEM {p}"));
        }
        bail!(
            "{} sanitizer finding(s), {} other failure(s) (logs in {})",
            found.len(),
            problems.len(),
            dir.display()
        );
    }
    Ok(format!(
        "ASan+LSan clean: {}{targets} fuzz targets over their corpora (logs in {})",
        if fuzz_only { String::new() } else { format!("{tests} host workspace tests, ") },
        dir.display()
    ))
}

/// Workspace packages Miri does not run: they have no unit tests of code
/// that is on the player, or need the computer around them.
const NOT_MIRI: &[(&str, &str)] = &[
    ("orpheus-sim", "whole journeys and pictures: ASan runs them"),
    ("orpheus-web", "the browser's audio: ASan runs it"),
    ("orpheus-codec-conformance", "reads the corpus from the disk: ASan runs it"),
    ("xtask", "a program of the workstation"),
];

/// What became of one test under Miri.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Ran {
    Ok,
    /// Needs a file or a program, which Miri's isolation refuses.
    Isolated,
    /// Not done within the time limit.
    Limit,
    Failed,
}

/// The verdict on a test's output (`success`: `None` if it was stopped).
fn miri_verdict(success: Option<bool>, text: &str) -> (Ran, String) {
    let line = |what: &[&str]| {
        text.lines().find(|l| what.iter().any(|w| l.contains(w))).unwrap_or_default().trim().to_string()
    };
    if text.contains("Undefined Behavior") {
        return (Ran::Failed, line(&["Undefined Behavior"]));
    }
    match success {
        None => (Ran::Limit, String::new()),
        Some(true) if text.contains("test result: ok. 1 passed") => (Ran::Ok, String::new()),
        Some(true) => (Ran::Failed, "the test did not run".into()),
        Some(false) if text.contains("not available when isolation is enabled") => {
            (Ran::Isolated, String::new())
        }
        Some(false) => (Ran::Failed, line(&["panicked at", "error:"])),
    }
}

fn wait_timeout(child: &mut Child, limit: Duration) -> Result<Option<bool>> {
    let start = Instant::now();
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(Some(st.success()));
        }
        if start.elapsed() > limit {
            // The child leads its own process group (cargo, cargo-miri and
            // the interpreter): end all of them.
            let _ = Command::new("kill").arg("-KILL").arg(format!("-{}", child.id())).status();
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Every unit test of the workspace's libraries under Miri, each in its own
/// interpreter with a time limit, so that a slow one hides no other. What
/// did not run to its end is printed by name and is in `summary.txt`.
/// `target`: another one for the tests, e.g. `i686-unknown-linux-gnu`
/// (`usize` of 32 bits as on the player; overflow checks are on).
pub fn miri(only: Option<&str>, target: Option<&str>, limit: u64) -> Result<String> {
    let tc = nightly()?;
    let ok = nightly_cargo(&tc).args(["miri", "--version"]).output().is_ok_and(|o| o.status.success());
    if !ok {
        bail!("Miri is not installed: `rustup component add miri rust-src --toolchain {tc}`");
    }
    let jobs = std::env::var("CARGO_BUILD_JOBS").ok().and_then(|n| n.parse().ok()).unwrap_or(6usize).max(1);
    let dir = out_dir().join(target.map_or_else(|| "miri".into(), |t| format!("miri-{t}")));
    std::fs::create_dir_all(&dir)?;
    let whole: Vec<String> = ["--workspace", "--lib"].iter().map(|s| (*s).to_string()).collect();
    let crates: Vec<String> = test_targets(&tc, &whole, false)?
        .into_keys()
        .map(|(p, _)| p)
        .filter(|p| only.map_or_else(|| NOT_MIRI.iter().all(|(n, _)| n != p), |o| o == p))
        .collect();
    if crates.is_empty() {
        bail!("no library package {}", only.unwrap_or_default());
    }
    let command = |krate: &str, args: &[&str]| {
        let mut c = nightly_cargo(&tc);
        c.current_dir(root()).args(["miri", "test", "-p", krate, "--lib", "--target-dir"]);
        c.arg(root().join("target").join("miri"));
        if let Some(t) = target {
            c.args(["--target", t]);
        }
        workspace_features(&mut c).arg("--").args(args);
        c.env_remove("RUSTFLAGS").env_remove("RUSTC_WRAPPER");
        c
    };
    let mut summary = String::new();
    let mut failed = Vec::new();
    let mut total = [0usize; 4];
    for krate in &crates {
        let start = Instant::now();
        let list = command(krate, &["--list"]).output()?;
        if !list.status.success() {
            let text = String::from_utf8_lossy(&list.stderr).into_owned();
            let e = text.lines().find(|l| l.starts_with("error")).unwrap_or("does not build").to_string();
            log(&format!("miri: {krate:<24} {e}"));
            failed.push(format!("{krate}: {e}"));
            continue;
        }
        let names: Vec<String> = String::from_utf8_lossy(&list.stdout)
            .lines()
            .filter_map(|l| l.strip_suffix(": test").map(str::to_string))
            .collect();
        let next = AtomicUsize::new(0);
        let results: Mutex<Vec<(String, Ran, String)>> = Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for w in 0..jobs.min(names.len()) {
                let (next, results, names, command, dir) = (&next, &results, &names, &command, &dir);
                sc.spawn(move || {
                    let out = dir.join(format!(".test-{w}"));
                    while let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let run = || -> Result<(Ran, String)> {
                            let mut c = command(krate, &["--exact", name]);
                            let f = std::fs::File::create(&out)?;
                            c.stdout(f.try_clone()?).stderr(f);
                            std::os::unix::process::CommandExt::process_group(&mut c, 0);
                            let r = wait_timeout(&mut c.spawn()?, Duration::from_secs(limit))?;
                            Ok(miri_verdict(r, &String::from_utf8_lossy(&std::fs::read(&out)?)))
                        };
                        let (v, why) = run().unwrap_or_else(|e| (Ran::Failed, e.to_string()));
                        if v == Ran::Failed {
                            let _ = std::fs::copy(
                                &out,
                                dir.join(format!("{krate}-{}.log", name.replace("::", "-"))),
                            );
                        }
                        if let Ok(mut r) = results.lock() {
                            r.push((name.clone(), v, why));
                        }
                    }
                    let _ = std::fs::remove_file(&out);
                });
            }
        });
        let mut results = results.into_inner().unwrap_or_default();
        results.sort();
        let count = |v: Ran| results.iter().filter(|r| r.1 == v).count();
        let n = [count(Ran::Ok), count(Ran::Limit), count(Ran::Isolated), count(Ran::Failed)];
        for (t, n) in total.iter_mut().zip(n) {
            *t += n;
        }
        if results.len() != names.len() {
            failed.push(format!("{krate}: {} tests, {} with a result", names.len(), results.len()));
        }
        let head = format!(
            "{krate:<24} {:>4} s  {} of {} tests ran clean, {} over {limit} s, {} need files, {} failed",
            start.elapsed().as_secs(),
            n[0],
            names.len(),
            n[1],
            n[2],
            n[3]
        );
        log(&format!("miri: {head}"));
        summary.push_str(&format!("{head}\n"));
        for (name, v, why) in results.iter().filter(|r| r.1 != Ran::Ok) {
            let l = format!(
                "  {} {name} {why}",
                match v {
                    Ran::Limit => "over the limit:",
                    Ran::Isolated => "needs files:",
                    _ => "FAILED:",
                }
            );
            eprintln!("{}", l.trim_end());
            summary.push_str(&format!("{}\n", l.trim_end()));
            if *v == Ran::Failed {
                failed.push(format!("{krate} {name}: {why}"));
            }
        }
    }
    for (p, why) in NOT_MIRI.iter().filter(|_| only.is_none()) {
        log(&format!("miri: not run: {p} ({why})"));
        summary.push_str(&format!("not run: {p} ({why})\n"));
    }
    std::fs::write(dir.join("summary.txt"), &summary)?;
    let head = format!(
        "{} crates, {} tests ran clean, {} over {limit} s, {} need files (names in {})",
        crates.len(),
        total[0],
        total[1],
        total[2],
        dir.join("summary.txt").display()
    );
    if !failed.is_empty() {
        bail!("Miri: {} finding(s): {}; {head}", failed.len(), failed.join("; "));
    }
    if total[0] == 0 {
        bail!("Miri: 0 tests ran; {head}");
    }
    Ok(format!("Miri: {head}"))
}

/// The target of [`host32`]: `usize` has 32 bits as on the player, Rust
/// brings all it links with (no system package), and it runs on this machine.
const HOST32: &str = "i686-unknown-linux-musl";

/// The toolchain `rust-toolchain.toml` pins.
fn pinned_channel(toml: &str) -> Result<String> {
    let t: toml::Table = toml::from_str(toml)?;
    match t.get("toolchain").and_then(|t| t.get("channel")).and_then(|c| c.as_str()) {
        Some(c) => Ok(c.to_string()),
        None => bail!("rust-toolchain.toml names no channel"),
    }
}

/// `xtask test host32 [--crate NAME]`: the host tests (with them the fuzz
/// corpora and the damaged files) for a `usize` of 32 bits, overflow checks
/// on. A length from a file that wraps there and nowhere else panics, or
/// spins into the time limit. The toolchain is one of its own in
/// `target/rustup32`: the shared one and `rust-toolchain.toml` stay as they
/// are. With `--crate` the package has its default features only (the stable
/// cargo cannot give it the workspace's).
pub fn host32(only: Option<&str>) -> Result<String> {
    /// Seconds a test binary may take (the longest took 837, 2026-12-26).
    const LIMIT: &str = "1800";
    let home = root().join("target").join("rustup32");
    let tc = pinned_channel(&std::fs::read_to_string(root().join("rust-toolchain.toml"))?)?;
    let std32 = home.join("toolchains").join(format!("{tc}-{HOST}")).join("lib/rustlib").join(HOST32);
    if !std32.exists() {
        bail!(
            "no toolchain for {HOST32} in {0}. Fetch it (about 700 MB, for this command only):\n  \
             RUSTUP_HOME={0} rustup toolchain install {tc} --profile minimal --no-self-update -t {HOST32}",
            home.display()
        );
    }
    let dir = out_dir().join("host32");
    std::fs::create_dir_all(&dir)?;
    let mut c = Command::new("cargo");
    c.current_dir(root()).arg(format!("+{tc}")).arg("test");
    match only {
        Some(p) => c.args(["-p", p, "--tests"]),
        // `xtask` is a program of the workstation.
        None => c.args(["--workspace", "--exclude", "xtask", "--lib", "--bins", "--tests"]),
    };
    c.args(["--no-fail-fast", "--target", HOST32, "--target-dir"])
        .arg(root().join("target").join("host32"))
        .env("RUSTUP_HOME", &home)
        .env("CARGO_TARGET_I686_UNKNOWN_LINUX_MUSL_RUNNER", format!("timeout -k 10 {LIMIT}"))
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_PROFILE_TEST_DEBUG", "0");
    for v in ["RUSTC", "RUSTDOC", "RUSTC_WRAPPER", "RUSTFLAGS"] {
        c.env_remove(v);
    }
    if let Some(p) = only {
        log(&format!("host32: {p} alone: tests behind features that are not its default are left out"));
    }
    let (ok, lines) = run_logged(&mut c, &dir.join("host32.log"))?;
    let (announced, done) = test_counts(&lines);
    let failed: Vec<&str> = lines
        .iter()
        .filter(|l| {
            l.starts_with("test ") && l.ends_with("FAILED") || l.starts_with("error: could not compile")
        })
        .map(String::as_str)
        .collect();
    if done == 0 {
        bail!(
            "host tests with 32-bit usize: 0 tests ran: {}; log in {}",
            if failed.is_empty() { "nothing was built to run".into() } else { failed.join("; ") },
            dir.display()
        );
    }
    if !ok || done < announced {
        bail!(
            "host tests with 32-bit usize: {}; {done} of {announced} started tests have a result (a test \
             binary is stopped after {LIMIT} s); log in {}",
            if failed.is_empty() { "no single test failed".into() } else { failed.join("; ") },
            dir.display()
        );
    }
    Ok(format!("{done} host tests passed or ignored with 32-bit usize"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(features: &str) -> String {
        format!(
            r#"{{"version":1,"units":[
            {{"pkg_id":"path+file:///w/crates/orpheus-rec#0.1.0","target":{{"kind":["lib"],"name":"orpheus_rec"}},"features":[{features}],"mode":"test"}},
            {{"pkg_id":"path+file:///w/crates/codecs/speex#orpheus-codec-speex@0.1.0","target":{{"kind":["test"],"name":"made"}},"features":[],"mode":"test"}},
            {{"pkg_id":"path+file:///w/crates/orpheus-rec#0.1.0","target":{{"kind":["lib"],"name":"orpheus_rec"}},"features":[],"mode":"build"}}],
            "roots":[0,1,2]}}"#
        )
    }

    #[test]
    fn the_pinned_toolchain_is_found() {
        let t = std::fs::read_to_string(root().join("rust-toolchain.toml")).unwrap();
        assert!(pinned_channel(&t).unwrap().starts_with("1."));
        assert!(pinned_channel("[toolchain]").is_err());
    }

    #[test]
    fn miri_verdicts() {
        let v = |ok, t| miri_verdict(ok, t).0;
        assert_eq!(v(Some(true), "test result: ok. 1 passed; 0 failed"), Ran::Ok);
        assert_eq!(
            v(Some(true), "test result: ok. 0 passed; 0 failed"),
            Ran::Failed,
            "a name that matched nothing"
        );
        assert_eq!(v(None, "running 1 test"), Ran::Limit);
        assert_eq!(v(Some(false), "`open` not available when isolation is enabled"), Ran::Isolated);
        assert_eq!(v(Some(false), "panicked at src/a.rs"), Ran::Failed);
        assert_eq!(v(None, "error: Undefined Behavior: x"), Ran::Failed);
    }

    /// 2026-12-26: `xtask test asan --lean` tested each package with its
    /// default features and reported a clean run without the tests behind
    /// the others (35 test targets with fewer features, two not built).
    #[test]
    fn regress_asan_lean_left_out_tests_behind_features() {
        let all = unit_graph_tests(&graph(r#""voice","preroll""#)).unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(left_out(&all, &all).is_empty());
        let mut alone = unit_graph_tests(&graph("")).unwrap();
        assert_eq!(left_out(&all, &alone), ["orpheus-rec lib orpheus_rec: without preroll, voice"]);
        alone.remove(&("orpheus-codec-speex".into(), "test made".into()));
        assert_eq!(left_out(&all, &alone)[0], "orpheus-codec-speex test made: not built");
    }

    #[test]
    fn a_test_binary_that_ends_early_is_counted() {
        let l = |t: &[&str]| t.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let ok = l(&[
            "running 3 tests",
            "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 4 filtered out; finished in 0.00s",
            "running 1 test",
        ]);
        assert_eq!(test_counts(&ok), (4, 3));
    }
}
