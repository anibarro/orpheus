//! What the last build made, so that nothing hands out or judges another
//! image (2026-12-25; found by AU-14b, AU-6 and two more).
//!
//! **The saved link is the one asked for.** `tools/orpheus-ld` keeps one
//! link per binary: the last one rustc ran. Cargo keeps an output per set of
//! features and flags, so a build that finds its output ready runs no link,
//! and `pagelink` linked the *previous* build's objects: `xtask build` after
//! `xtask build --features x` gave an image with `x`. [`build`] compares the
//! file the saved link wrote with the one cargo hands out. Another one: the
//! output goes, and cargo makes and links it again. The comparison covers
//! whatever makes cargo keep two outputs (features, flags, profile
//! settings); `resident.toml`, `hot.toml` and the banks are read anew by
//! every pagelink. The features, as cargo reports them, are kept beside the
//! saved link ([`Asked`]) and go into `layout.json`.
//!
//! **Checks judge the last build.** `size`, `stack`, `check-resident`,
//! `hot` and `metrics` read `target/orpheus/`, where a failed build left the
//! image before it. [`begin`] and [`Running::done`] keep a record, and
//! [`require`] refuses when the last build did not end well or a file it
//! was made from is newer.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::savedlink::{link_dir, profile_dir};
use crate::util::{log, out_dir, root};

/// The features of a saved link (`asked.json` in its directory; the linker
/// wrapper empties the directory before each link).
#[derive(Debug, Serialize, Deserialize)]
pub struct Asked {
    /// All that are on, the defaults included.
    pub features: Vec<String>,
}

impl Asked {
    pub fn load(dir: &Path) -> Result<Self> {
        let p = dir.join("asked.json");
        let t = std::fs::read_to_string(&p).with_context(|| {
            format!(
                "{}: which features this link has is not known; build it with `cargo xtask build`",
                p.display()
            )
        })?;
        Ok(serde_json::from_str(&t)?)
    }
}

/// One file under two names (cargo hard-links its output), or two files
/// with the same bytes.
fn same(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(x), Ok(y)) = (a.metadata(), b.metadata()) else { return false };
    (x.dev(), x.ino()) == (y.dev(), y.ino())
        || x.len() == y.len() && matches!((std::fs::read(a), std::fs::read(b)), (Ok(p), Ok(q)) if p == q)
}

/// Whether the link saved in `dir` is the one that made `elf`.
fn made(dir: &Path, elf: &Path) -> bool {
    dir.join("args").exists()
        && std::fs::read_to_string(dir.join("output")).is_ok_and(|o| same(Path::new(o.trim()), elf))
}

/// Remove cargo's own copies of `elf` (`deps/NAME-HASH`): it then links
/// that build again.
fn forget(elf: &Path) -> Result<()> {
    let deps = elf.with_file_name("deps");
    let name = elf.file_name().and_then(|n| n.to_str()).unwrap_or_default().replace('-', "_") + "_";
    for f in std::fs::read_dir(&deps).with_context(|| format!("read {}", deps.display()))? {
        let p = f?.path();
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().replace('-', "_");
        if n.starts_with(&name) && p.extension().is_none() && same(&p, elf) {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

/// The features of binary `bin` in cargo's JSON messages.
fn features_of(messages: &str, bin: &str) -> Option<Vec<String>> {
    let v =
        messages.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).rfind(|v| {
            v["reason"] == "compiler-artifact" && v["target"]["name"] == bin && v["executable"].is_string()
        })?;
    v["features"].as_array()?.iter().map(|f| f.as_str().map(str::to_string)).collect()
}

/// `cargo build` of a paged binary; afterwards the saved link is its link,
/// with its features recorded.
pub fn build(pkg: &str, bin: &str, release: bool, features: Option<&str>) -> Result<()> {
    let elf = profile_dir(release).join(bin);
    let dir = link_dir(release, bin);
    let cargo = || -> Result<Vec<String>> {
        let mut c = crate::build::cargo_command(pkg, bin, release, features)?;
        c.arg("--message-format=json-render-diagnostics").stderr(Stdio::inherit());
        let out = c.output().with_context(|| format!("spawn {c:?}"))?;
        if !out.status.success() {
            bail!("{c:?} exited with {}", out.status);
        }
        features_of(&String::from_utf8_lossy(&out.stdout), bin)
            .with_context(|| format!("cargo reported no binary {bin}"))
    };
    let mut on = cargo()?;
    if !made(&dir, &elf) {
        log(&format!("  the saved link of {bin} is another build's (features or flags): linking again"));
        forget(&elf)?;
        on = cargo()?;
        if !made(&dir, &elf) {
            bail!("{}: still not the link of {}", dir.display(), elf.display());
        }
    }
    std::fs::write(dir.join("asked.json"), serde_json::to_string(&Asked { features: on })?)?;
    Ok(())
}

// ------------------------------------------------------ the last build

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    /// The last build of this binary ended well.
    ok: bool,
    /// Nanoseconds since 1970 of its start (`--no-build`: of the compile).
    started: u64,
    /// Files it was made from.
    inputs: Vec<PathBuf>,
}

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn record_path(bin: &str) -> PathBuf {
    out_dir().join(format!("{bin}.build.json"))
}

fn write(path: &Path, r: &Record) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(r)? + "\n")
        .with_context(|| format!("write {}", path.display()))
}

/// A build that runs: until [`Running::done`] the record says "failed".
pub struct Running {
    path: PathBuf,
    started: u64,
}

/// A build of `bin` starts; `compiled`: only its link, the compile was then.
pub fn begin(bin: &str, compiled: Option<SystemTime>) -> Result<Running> {
    begin_at(record_path(bin), compiled.unwrap_or_else(SystemTime::now))
}

fn begin_at(path: PathBuf, started: SystemTime) -> Result<Running> {
    let started = nanos(started);
    write(&path, &Record { ok: false, started, inputs: Vec::new() })?;
    Ok(Running { path, started })
}

impl Running {
    pub fn done(self, inputs: Vec<PathBuf>) -> Result<()> {
        write(&self.path, &Record { ok: true, started: self.started, inputs })
    }
}

/// The files of cargo's dep-info for `elf` (`OUTPUT: FILE FILE…`, blanks in
/// a name escaped), without what builds make themselves.
fn dep_info(text: &str) -> Vec<PathBuf> {
    let files = text.lines().next().and_then(|l| l.split_once(": ")).map_or("", |x| x.1);
    files
        .replace("\\ ", "\0")
        .split_whitespace()
        .map(|f| PathBuf::from(f.replace('\0', " ")))
        .filter(|p| !p.components().any(|c| c.as_os_str() == "target" || c.as_os_str() == ".git"))
        .collect()
}

/// What the image of `bin` is made from: its sources, the manifests, and
/// what pagelink reads.
pub fn inputs(bin: &str, release: bool) -> Result<Vec<PathBuf>> {
    let d = profile_dir(release).join(format!("{bin}.d"));
    let text = std::fs::read_to_string(&d).with_context(|| format!("read {}", d.display()))?;
    let mut v = dep_info(&text);
    let r = root();
    let fixed =
        ["Cargo.toml", "fw/Cargo.toml", "fw/Cargo.lock", "fw/.cargo/config.toml", "rust-toolchain.toml"];
    v.extend(fixed.iter().chain(&["resident.toml", "hot.toml", "tools/orpheus-ld"]).map(|f| r.join(f)));
    // The manifest above each source.
    let manifests: std::collections::BTreeSet<PathBuf> = v
        .iter()
        .flat_map(|f| f.ancestors().skip(1).map(|a| a.join("Cargo.toml")))
        .filter(|m| m.starts_with(&r) && m.exists())
        .collect();
    v.extend(manifests);
    v.retain(|p| p.exists());
    v.sort();
    v.dedup();
    Ok(v)
}

/// The image of `bin` in `target/orpheus/` is the last build's, and nothing
/// it was made from has changed since.
pub fn require(bin: &str) -> Result<()> {
    require_at(&record_path(bin), bin)
}

fn require_at(path: &Path, bin: &str) -> Result<()> {
    let again = "run `cargo xtask build` first (with the same --features)";
    let Ok(text) = std::fs::read_to_string(path) else {
        bail!("no record of a build of {bin}: {again}");
    };
    let r: Record = serde_json::from_str(&text).with_context(|| format!("{}: {again}", path.display()))?;
    if !r.ok {
        bail!("the last build of {bin} failed or did not end; what is there is an older image: {again}");
    }
    for f in &r.inputs {
        let newer = f.metadata().and_then(|m| m.modified()).map_or(true, |t| nanos(t) > r.started);
        if newer {
            bail!("{} changed after the build of {bin}: {again}", f.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orpheus-buildstate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("deps")).unwrap();
        std::fs::create_dir_all(d.join("link")).unwrap();
        d
    }

    /// Bug (2026-12-25, met by three workers): `xtask build` after `xtask
    /// build --features x` found cargo's output ready, so no link ran, and
    /// pagelink linked the saved link again: that of the image with `x`.
    #[test]
    fn regress_the_saved_link_is_of_the_build_asked_for() {
        let d = dir("link");
        let (plain, with_x) = (d.join("deps/firmware-aaaa"), d.join("deps/firmware-bbbb"));
        let (elf, link) = (d.join("firmware"), d.join("link"));
        // Cargo's part: the output of one feature set under the plain name.
        let hand_out = |from: &Path| {
            let _ = std::fs::remove_file(&elf);
            std::fs::hard_link(from, &elf).unwrap();
        };
        // The linker wrapper's part.
        let linked = |out: &Path, bytes: &str| {
            std::fs::write(out, bytes).unwrap();
            std::fs::write(link.join("args"), "-o").unwrap();
            std::fs::write(link.join("output"), format!("{}\n", out.display())).unwrap();
        };
        assert!(!made(&link, &elf), "nothing linked yet");
        linked(&plain, "plain");
        hand_out(&plain);
        assert!(made(&link, &elf));
        linked(&with_x, "with x");
        hand_out(&with_x);
        assert!(made(&link, &elf));
        // The first again, ready: no link.
        hand_out(&plain);
        assert!(!made(&link, &elf), "the saved link is the other build's");
        // Then cargo has to make this one again, and only this one.
        forget(&elf).unwrap();
        assert!(!plain.exists() && with_x.exists());
        linked(&plain, "plain");
        hand_out(&plain);
        assert!(made(&link, &elf));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Bug (AU-6, 2026-12-25): after a failed build `size`, `stack` and
    /// `check-resident` passed: they judged the image before it.
    #[test]
    fn regress_checks_refuse_an_older_image() {
        let d = dir("record");
        let (rec, src) = (d.join("firmware.build.json"), d.join("main.rs"));
        let at = |t: SystemTime| {
            std::fs::write(&src, "x").unwrap();
            std::fs::File::options().write(true).open(&src).unwrap().set_modified(t).unwrap();
        };
        let now = SystemTime::now();
        let says = |what: &str| {
            let e = require_at(&rec, "firmware").unwrap_err().to_string();
            assert!(e.contains(what), "{e}");
        };
        says("no record");
        at(now - Duration::from_secs(9));
        begin_at(rec.clone(), now).unwrap().done(vec![src.clone()]).unwrap();
        require_at(&rec, "firmware").unwrap();
        // The next one fails (or is stopped): the old image is still there.
        drop(begin_at(rec.clone(), now).unwrap());
        says("failed");
        begin_at(rec.clone(), now).unwrap().done(vec![src.clone()]).unwrap();
        at(now + Duration::from_millis(5));
        says("changed after");
        std::fs::remove_file(&src).unwrap();
        says("changed after");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn cargo_messages_and_dep_info() {
        let m = concat!(
            r#"{"reason":"compiler-artifact","target":{"name":"firmware"},"features":["no"],"executable":null}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"name":"firmware"},"features":["books","default"],"executable":"/f"}"#,
            "\nnot json\n",
            r#"{"reason":"build-finished","success":true}"#
        );
        assert_eq!(features_of(m, "firmware").unwrap(), ["books", "default"]);
        assert!(features_of(m, "other").is_none());
        let d = dep_info("/r/fw/target/firmware: /r/a.rs /r/b\\ c.rs /r/fw/target/gen.rs /r/.git/HEAD\n");
        assert_eq!(d, [PathBuf::from("/r/a.rs"), PathBuf::from("/r/b c.rs")]);
    }
}
