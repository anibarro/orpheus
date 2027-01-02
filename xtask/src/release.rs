//! The files of a release.
//!
//! `cargo xtask release` collects them on a clean commit, with checksums,
//! notes and the `release.toml` that names them, in
//! `target/orpheus/release/v<version>/`; it publishes nothing
//! (docs/dev/how-to/release.md).
//!
//! `cargo xtask install-release` puts what the Install page loads into
//! `target/orpheus/site/release/`: the update file, the files of
//! `install-files`, and `manifest.json` with the size and SHA-256 of each,
//! which the page checks before it uses one. Without an option: from this
//! very build, to try the page. `--from DIR`: the published files, each of
//! which must be the one `site/release.toml` names; the website serves only
//! those, never what a push happens to build.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use orpheus_proto::bootrec;
use orpheus_update::ofw;
use sha2::{Digest, Sha256};

use crate::args::Args;
use crate::util::{git_commit, git_date, out_dir, root};

/// The files of `target/orpheus/install/` that the page asks for
/// (`site/install/app.js`).
const FILES: [&str; 6] =
    ["monitor.bin", "norread.bin", "norwrite.bin", "norwrite0.bin", "stage1.bin", "stage2.bin"];
/// The update file's name in a release, `orpheus-0.1.0.ofw` (without the
/// commit: a `+` changes in some downloads). Copied to the card under this
/// name the player's Update screen lists it ([`listed`]).
fn firmware(version: &str) -> String {
    format!("orpheus-{}.ofw", version.split('+').next().unwrap_or(version))
}

/// The rule of the Update screen for files in the card's top folder
/// (`is_update_name`, `fw/firmware/src/update.rs`).
fn listed(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.len() > "orpheus-.ofw".len() && n.starts_with("orpheus-") && n.ends_with(".ofw")
}

/// `orpheus-recovery` (from the original firmware into recovery mode), and
/// the targets it is built for. The page links to those a release has.
const TOOLS: [(&str, &str); 2] = [
    ("orpheus-recovery-linux-x86_64", "x86_64-unknown-linux-musl"),
    ("orpheus-recovery-linux-aarch64", "aarch64-unknown-linux-musl"),
];

/// Also in a release, but not on the page: the memory test for volunteers
/// (docs/dev/test-install.md).
const RAMTEST: &str = "orpheus-ramtest-linux";

type Files = Vec<(String, Vec<u8>)>;

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn manifest(version: &str, files: &[(String, Vec<u8>)]) -> String {
    let rows: Vec<String> = files
        .iter()
        .map(|(name, data)| {
            format!("    \"{name}\": {{ \"size\": {}, \"sha256\": \"{}\" }}", data.len(), sha(data))
        })
        .collect();
    format!("{{\n  \"version\": \"{version}\",\n  \"files\": {{\n{}\n  }}\n}}\n", rows.join(",\n"))
}

fn read(p: &Path) -> Result<Vec<u8>> {
    std::fs::read(p).with_context(|| format!("read {}", p.display()))
}

/// The files belong together and the player could start them: the update
/// file is whole and of this version, the boot stages pass the checks of
/// the ROM and of stage 1.
fn check(version: &str, files: &[(String, Vec<u8>)]) -> Result<()> {
    let get = |name: &str| {
        files
            .iter()
            .find(|f| f.0 == name)
            .map(|f| f.1.as_slice())
            .with_context(|| format!("{name} is missing"))
    };
    for name in FILES {
        get(name)?;
    }
    let name = firmware(version);
    if !listed(&name) {
        bail!("{name}: the player's Update screen does not list a file of this name");
    }
    let file = get(&name)?;
    let (h, _) = orpheus_host::devchan::check_file(file).map_err(|e| anyhow!("{name}: {e}"))?;
    if h.version_str() != Some(version) {
        bail!("{name} is version {:?}, not {version}", h.version_str());
    }
    if !bootrec::valid(get("stage1.bin")?) {
        bail!("stage1.bin: not a boot record");
    }
    if !bootrec::stage2_ok(get("stage2.bin")?) {
        bail!("stage2.bin: not a stage 2");
    }
    Ok(())
}

/// The files of this build.
fn collect(version: &str) -> Result<Files> {
    let update = out_dir().join(format!("orpheus-{version}.ofw"));
    let mut files = vec![(
        firmware(version),
        read(&update).context("run `cargo xtask build` first, on this very commit")?,
    )];
    for name in FILES {
        files.push((name.into(), read(&out_dir().join("install").join(name))?));
    }
    check(version, &files)?;
    Ok(files)
}

/// `site/release.toml`: the release the website serves.
#[derive(Debug, PartialEq, Eq)]
struct Pinned {
    tag: String,
    version: String,
    /// Name, size, SHA-256.
    files: BTreeMap<String, (usize, String)>,
}

impl Pinned {
    /// `None`: no release yet (no `tag`).
    fn parse(text: &str) -> Result<Option<Self>> {
        let v: toml::Table = toml::from_str(text)?;
        if v.is_empty() {
            return Ok(None);
        }
        let word = |key: &str| -> Result<String> {
            let s =
                v.get(key).and_then(toml::Value::as_str).with_context(|| format!("`{key}` is missing"))?;
            // Goes into a command line of the workflow, and into the page.
            if s.is_empty()
                || s.starts_with('-')
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
            {
                bail!("`{key}`: unexpected characters in {s:?}");
            }
            Ok(s.into())
        };
        let (tag, version) = (word("tag")?, word("version")?);
        if tag.strip_prefix('v') != version.split('+').next() {
            bail!("tag {tag} and version {version} do not belong together");
        }
        let update = firmware(&version);
        let mut files = BTreeMap::new();
        for (name, e) in v.get("files").and_then(toml::Value::as_table).context("`files` is missing")? {
            if *name != update && !FILES.contains(&name.as_str()) && !TOOLS.iter().any(|t| t.0 == name) {
                bail!("{name}: not a file the page uses");
            }
            let size = e.get("size").and_then(toml::Value::as_integer).and_then(|n| usize::try_from(n).ok());
            let sum = e.get("sha256").and_then(toml::Value::as_str);
            let (Some(size), Some(sum)) = (size, sum) else { bail!("{name}: needs `size` and `sha256`") };
            files.insert(name.clone(), (size, sum.to_string()));
        }
        Ok(Some(Self { tag, version, files }))
    }

    fn load() -> Result<Option<Self>> {
        let p = root().join("site/release.toml");
        Self::parse(&std::fs::read_to_string(&p)?).with_context(|| p.display().to_string())
    }

    fn text(tag: &str, version: &str, files: &[(String, Vec<u8>)]) -> String {
        let mut s = format!("tag = \"{tag}\"\nversion = \"{version}\"\n\n[files]\n");
        for (name, data) in files {
            let _ = writeln!(s, "\"{name}\" = {{ size = {}, sha256 = \"{}\" }}", data.len(), sha(data));
        }
        s
    }

    /// The files in `dir`, each the very one that is named here.
    fn verify(&self, dir: &Path) -> Result<Files> {
        let mut out = Vec::new();
        let update = firmware(&self.version);
        for name in [update.as_str()].into_iter().chain(FILES).chain(TOOLS.map(|t| t.0)) {
            let Some((size, sum)) = self.files.get(name) else { continue };
            let data = read(&dir.join(name))?;
            if data.len() != *size || sha(&data) != *sum {
                bail!("{name} of {} is not the file site/release.toml names", self.tag);
            }
            out.push((name.to_string(), data));
        }
        check(&self.version, &out)?;
        Ok(out)
    }
}

fn write_all(dir: &Path, version: &str, files: &Files) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    for (name, data) in files {
        std::fs::write(dir.join(name), data)?;
    }
    std::fs::write(dir.join("manifest.json"), manifest(version, files))?;
    Ok(())
}

pub fn cmd_install(args: &mut Args) -> Result<String> {
    if args.flag("tag") {
        // For the workflow: `tag=` stays empty without a release.
        println!("tag={}", Pinned::load()?.map(|p| p.tag).unwrap_or_default());
        return Ok("ok".into());
    }
    let dir = out_dir().join("site/release");
    let (version, files) = if let Some(from) = args.value("from") {
        let p = Pinned::load()?.context("site/release.toml names no release")?;
        let files = p.verify(Path::new(&from))?;
        (p.version, files)
    } else {
        crate::build::cmd_install_files(args)?;
        let version = crate::ofw::version();
        let files = collect(&version)?;
        (version, files)
    };
    write_all(&dir, &version, &files)?;
    Ok(format!("ok, {version}, {} files in {}", files.len(), dir.display()))
}

/// The section of `CHANGELOG.md` for `version` ("Unreleased" for a draft),
/// without its heading.
fn section<'a>(changelog: &'a str, version: &str) -> Option<&'a str> {
    let head = format!("## [{version}]");
    let at = changelog.find(&format!("\n{head}"))? + 1;
    let body = &changelog[at..];
    let body = &body[body.find('\n')? + 1..];
    Some(body[..body.find("\n## ").unwrap_or(body.len())].trim())
}

/// A section's first paragraph on one line: what the player shows before it
/// installs the file.
fn summary(section: &str) -> String {
    let first = section.split("\n\n").next().unwrap_or("");
    if first.starts_with(['#', '-']) {
        return String::new();
    }
    first.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn notes(tag: &str, commit: &str, section: &str) -> String {
    // A release's page on GitHub has no folder that a relative link could mean.
    let section =
        section.replace("](docs/", &format!("](https://github.com/timschmidt/orpheus/blob/{tag}/docs/"));
    format!(
        "{section}

## Install

From the browser: <https://timschmidt.github.io/orpheus/install.html>. Read the page before a first
install: Orpheus is experimental, and a first install that goes wrong can need the case opened. A backup
file holds your player's own data: never post it.

## Check or rebuild these files

`sha256sum -c SHA256SUMS` checks a download. The website serves only the files whose checksums stand in
`site/release.toml`.

They were built from commit `{commit}`. To rebuild and compare:

```sh
git checkout {tag}
cargo xtask release          # builds the files again and publishes nothing
(cd target/orpheus/release/{tag} && sha256sum -c /path/to/the/downloaded/SHA256SUMS)
```

`rust-toolchain.toml` pins the compiler. `cargo xtask same-bytes` shows on your computer that the firmware
image does not depend on the folder it is built in.
"
    )
}

/// `cargo xtask release [--draft]`.
pub fn cmd_release(args: &mut Args) -> Result<String> {
    let draft = args.flag("draft");
    let number = env!("CARGO_PKG_VERSION");
    let tag = format!("v{number}");
    let commit = git_commit();
    if !draft {
        if commit.contains("dirty") || commit == "unknown" {
            bail!("commit everything first: a release is built from a commit ({commit})");
        }
        let at = crate::util::git(&["rev-parse", "--short=12", &format!("{tag}^{{commit}}")]);
        if !at.is_empty() && at != commit {
            bail!("{tag} exists already ({at}): count the version up in xtask and fw");
        }
    }
    let changelog = std::fs::read_to_string(root().join("CHANGELOG.md"))?;
    let section = match section(&changelog, number) {
        Some(s) => s,
        None if draft => section(&changelog, "Unreleased").context("CHANGELOG.md has no [Unreleased]")?,
        None => bail!("CHANGELOG.md has no section [{number}]"),
    };
    let mut changes = summary(section);
    if draft {
        changes = format!("Draft of {number} ({})", git_date());
    } else if changes.is_empty() || changes.len() > ofw::CHANGES_MAX {
        bail!(
            "the section [{number}] of CHANGELOG.md must start with a paragraph of at most {} bytes: the player shows it before an update ({} bytes now)",
            ofw::CHANGES_MAX,
            changes.len()
        );
    }

    // Only this build carries the text.
    let text = out_dir().join("changes.txt");
    std::fs::create_dir_all(out_dir())?;
    std::fs::write(&text, &changes)?;
    let built = crate::build::cmd_build(&mut Args::from_vec(Vec::new()));
    std::fs::remove_file(&text)?;
    built?;
    crate::build::cmd_install_files(args)?;
    let version = crate::ofw::version();
    let mut files = collect(&version)?;

    let mut without = Vec::new();
    let mut extra = Vec::new();
    for (name, target) in TOOLS {
        let r = crate::build::cmd_backup_tool(&mut Args::from_vec(vec!["--target".into(), target.into()]));
        match r {
            Ok(_) => {
                files.push((name.into(), read(&out_dir().join(format!("orpheus-recovery-{target}")))?));
                let arch = target.split('-').next().unwrap_or(target);
                extra.push((
                    format!("{RAMTEST}-{arch}"),
                    read(&out_dir().join(format!("orpheus-ramtest-{target}")))?,
                ));
            }
            Err(_) if draft => without.push(name),
            Err(e) => return Err(e.context(format!("{name}: `rustup target add {target}`?"))),
        }
    }

    let dir = out_dir().join("release").join(&tag);
    write_all(&dir, &version, &files)?;
    for (name, data) in &extra {
        std::fs::write(dir.join(name), data)?;
    }
    let mut sums: Vec<String> = files.iter().map(|(n, d)| format!("{}  {n}\n", sha(d))).collect();
    sums.extend(extra.iter().map(|(n, d)| format!("{}  {n}\n", sha(d))));
    sums.push(format!("{}  manifest.json\n", sha(manifest(&version, &files).as_bytes())));
    std::fs::write(dir.join("SHA256SUMS"), sums.concat())?;
    std::fs::write(dir.join("NOTES.md"), notes(&tag, &commit, section))?;
    let pinned = Pinned::text(&tag, &version, &files);
    std::fs::write(dir.join("release.toml"), &pinned)?;
    // What the website will do with them.
    Pinned::parse(&pinned)?.context("release.toml")?.verify(&dir)?;
    let missing =
        if without.is_empty() { String::new() } else { format!("; WITHOUT {}", without.join(", ")) };
    Ok(format!(
        "ok, {}{version} in {}{missing}. Nothing is published: docs/dev/how-to/release.md has the next steps",
        if draft { "DRAFT " } else { "" },
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_names_every_file_the_page_asks_for() {
        let app = std::fs::read_to_string(crate::util::root().join("site/install/app.js")).unwrap();
        for name in FILES {
            assert!(app.contains(&format!("releaseFile('{name}')")), "{name}");
        }
        // The update file by its ending: its name has the version.
        assert!(app.contains("releaseFile(updateName())") && app.contains(".endsWith('.ofw')"));
        for (name, _) in TOOLS {
            assert!(app.contains(name), "{name}");
        }
        let asked = app.matches("releaseFile('").count();
        assert!(asked >= FILES.len());
        let m = manifest("0.1", &[("a.bin".into(), b"abc".to_vec())]);
        assert!(m.contains(
            "\"a.bin\": { \"size\": 3, \"sha256\": \"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\" }"
        ));
    }

    fn files() -> Files {
        let version = "0.1.0+abcdef12";
        let img = orpheus_update::sim::image(3, 0x2000, 1);
        let mut s2 = vec![0u8; 0x400];
        s2[..4].copy_from_slice(&orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes());
        let mut f = vec![(firmware(version), crate::ofw::build(&img, version, "x").unwrap())];
        for name in FILES {
            f.push((
                name.to_string(),
                match name {
                    "stage1.bin" => bootrec::pack(&[1; 0x100]).unwrap().to_vec(),
                    "stage2.bin" => s2.clone(),
                    _ => name.as_bytes().to_vec(),
                },
            ));
        }
        f
    }

    #[test]
    fn the_website_takes_only_the_named_files() {
        let dir = std::env::temp_dir().join(format!("orpheus-release-{}", std::process::id()));
        let good = files();
        write_all(&dir, "0.1.0+abcdef12", &good).unwrap();
        let text = Pinned::text("v0.1.0", "0.1.0+abcdef12", &good);
        let p = Pinned::parse(&text).unwrap().unwrap();
        assert_eq!(p.verify(&dir).unwrap(), good);
        // Every single file counts.
        for (name, data) in &good {
            let mut bad = data.clone();
            bad[7] ^= 1;
            std::fs::write(dir.join(name), &bad).unwrap();
            let e = p.verify(&dir).unwrap_err().to_string();
            assert!(e.contains(name), "{e}");
            std::fs::remove_file(dir.join(name)).unwrap();
            assert!(p.verify(&dir).is_err());
            std::fs::write(dir.join(name), data).unwrap();
        }
        // Named rightly and still wrong: another version, no boot record.
        let other = Pinned::parse(&text.replace("abcdef12", "abcdef13")).unwrap().unwrap();
        assert!(other.verify(&dir).unwrap_err().to_string().contains("version"));
        let mut f = files();
        f.iter_mut().find(|f| f.0 == "stage1.bin").unwrap().1[9] ^= 1;
        assert!(check("0.1.0+abcdef12", &f).unwrap_err().to_string().contains("boot record"));
        f.retain(|f| f.0 != "stage1.bin");
        assert!(check("0.1.0+abcdef12", &f).unwrap_err().to_string().contains("missing"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 2026-12-31: the release called its update file `firmware.ofw`, and the
    /// player's Update screen lists only `orpheus-….ofw` in the card's top
    /// folder: who copied the file there saw nothing.
    #[test]
    fn regress_the_update_screen_did_not_list_the_releases_file() {
        assert_eq!(firmware("0.1.0+abcdef12"), "orpheus-0.1.0.ofw");
        assert!(listed(&firmware(env!("CARGO_PKG_VERSION"))));
        assert!(!listed("firmware.ofw") && !listed("orpheus-.ofw") && !listed("orpheus-0.1.0.zip"));
        // The manifest, which the page reads, and release.toml have it, and
        // no other file of the release looks like one.
        let f = files();
        let m = manifest("0.1.0+abcdef12", &f);
        assert!(m.contains("\"orpheus-0.1.0.ofw\"") && m.matches(".ofw").count() == 1, "{m}");
        assert!(Pinned::text("v0.1.0", "0.1.0+abcdef12", &f).contains("\"orpheus-0.1.0.ofw\""));
        // `listed` is the screen's rule as the firmware has it.
        let fw = std::fs::read_to_string(root().join("fw/firmware/src/update.rs")).unwrap();
        let rule = fw.split("fn is_update_name(").nth(1).unwrap().split("\n}").next().unwrap();
        for part in [
            "b.len() > 4 && b[b.len() - 4..].eq_ignore_ascii_case(b\".ofw\")",
            "b.len() > 8 && b[..8].eq_ignore_ascii_case(b\"orpheus-\")",
        ] {
            assert!(rule.contains(part), "the Update screen's rule has changed: {rule}");
        }
    }

    #[test]
    fn release_toml_is_read_strictly() {
        // The one in the repository, whatever it says today.
        Pinned::load().unwrap();
        assert_eq!(Pinned::parse("# none yet\n").unwrap(), None);
        let good = "tag = \"v0.1.0\"\nversion = \"0.1.0+abcdef12\"\n[files]\n";
        assert!(Pinned::parse(good).unwrap().is_some());
        for bad in [
            "version = \"0.1.0\"\n[files]\n".to_string(),
            good.replace("v0.1.0", "v0.1.0; id"),
            good.replace("v0.1.0", "--repo"),
            good.replace("v0.1.0", "v0.2.0"),
            format!("{good}\"../x\" = {{ size = 1, sha256 = \"00\" }}\n"),
            format!("{good}\"stage1.bin\" = {{ size = 1 }}\n"),
            format!("{good}\"firmware.ofw\" = {{ size = 1, sha256 = \"00\" }}\n"),
        ] {
            assert!(Pinned::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_notes_come_from_the_changelog() {
        let log = "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- b\n\n## [0.1.0] - 2027-01-02\n\nFirst\nrelease.\n\n### Added\n\n- a\n\n## [0.0.1]\n\nold\n";
        let s = section(log, "0.1.0").unwrap();
        assert_eq!(summary(s), "First release.");
        assert!(s.ends_with("- a"));
        assert_eq!(summary(section(log, "Unreleased").unwrap()), "");
        assert_eq!(section(log, "0.2.0"), None);
        let n = notes("v0.1.0", "abc", "[log](docs/STATUS.md)");
        assert!(n.contains("git checkout v0.1.0") && n.contains("orpheus/blob/v0.1.0/docs/STATUS.md)"));
    }

    /// The website's workflow: only the step that downloads a release has a
    /// token, never for a pull request, and every action is pinned.
    #[test]
    fn the_pages_workflow_stays_closed() {
        let y = std::fs::read_to_string(root().join(".github/workflows/pages.yml")).unwrap();
        assert_eq!(y.matches("github.token").count(), 1);
        assert!(!y.contains("secrets.") && !y.contains("pull_request_target"));
        let step = y.split("      - ").find(|s| s.contains("github.token")).unwrap();
        assert!(step.contains("github.event_name != 'pull_request'"), "{step}");
        for l in y.lines().filter(|l| l.trim_start().trim_start_matches("- ").starts_with("uses:")) {
            let pin = l.split('@').nth(1).unwrap().split(' ').next().unwrap();
            assert!(pin.len() == 40 && pin.bytes().all(|b| b.is_ascii_hexdigit()), "{l}");
        }
    }

    /// 2026-12-30: a rebuild of the site kept `install/release`, but the page
    /// loads `release/`, so a prepared release was lost.
    #[test]
    fn regress_a_site_rebuild_keeps_the_release_the_page_loads() {
        let app = std::fs::read_to_string(crate::util::root().join("site/install/app.js")).unwrap();
        assert!(app.contains("fetch('release/manifest.json'"));
        assert!(crate::site::KEEP.contains(&"release"));
    }

    /// CLAUDE.md rule 1: one program can write NOR sector 0, and the HAL's
    /// feature for it is named in no other manifest.
    #[test]
    fn only_norwrite0_can_write_sector_0() {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() && e.file_name() != "target" {
                    walk(&p, out);
                } else if e.file_name() == "Cargo.toml"
                    && std::fs::read_to_string(&p).unwrap().contains("sector0")
                {
                    out.push(p.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut found = Vec::new();
        walk(&crate::util::root().join("fw"), &mut found);
        found.sort();
        assert_eq!(found, ["atj2157-hal", "norwrite0"]);
    }
}
