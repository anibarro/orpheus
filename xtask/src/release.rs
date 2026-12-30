//! `cargo xtask install-release`: what the Install page needs beside the
//! site, in `target/orpheus/site/release/`: the firmware's update file, the
//! files of `install-files`, and `manifest.json` with the size and SHA-256
//! of each, which the page checks before it uses one. Run `xtask site`,
//! `xtask wasm` and `xtask build` first. Publishing it is another step, and
//! the owner's decision.

use std::path::Path;

use anyhow::{Context, Result, bail};
use orpheus_update::ofw;
use sha2::{Digest, Sha256};

use crate::args::Args;
use crate::util::out_dir;

/// The files of `target/orpheus/install/` that the page asks for
/// (`site/install/app.js`).
const FILES: [&str; 6] =
    ["monitor.bin", "norread.bin", "norwrite.bin", "norwrite0.bin", "stage1.bin", "stage2.bin"];

fn manifest(version: &str, files: &[(&str, Vec<u8>)]) -> String {
    let rows: Vec<String> = files
        .iter()
        .map(|(name, data)| {
            let sum: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
            format!("    \"{name}\": {{ \"size\": {}, \"sha256\": \"{sum}\" }}", data.len())
        })
        .collect();
    format!("{{\n  \"version\": \"{version}\",\n  \"files\": {{\n{}\n  }}\n}}\n", rows.join(",\n"))
}

fn collect(update: &Path) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let read = |p: &Path| std::fs::read(p).with_context(|| format!("read {}", p.display()));
    let file = read(update).context("run `cargo xtask build` first, on this very commit")?;
    if file.len() <= ofw::HEADER_SIZE {
        bail!("{}: too short", update.display());
    }
    if let Err(e) = ofw::check(&file[..ofw::HEADER_SIZE], &file[ofw::HEADER_SIZE..]) {
        bail!("{}: {}", update.display(), e.text());
    }
    let mut files = vec![("firmware.ofw", file)];
    for name in FILES {
        files.push((name, read(&out_dir().join("install").join(name))?));
    }
    Ok(files)
}

pub fn cmd(args: &mut Args) -> Result<String> {
    crate::build::cmd_install_files(args)?;
    let version = crate::ofw::version();
    let files = collect(&out_dir().join(format!("orpheus-{version}.ofw")))?;
    let dir = out_dir().join("site/release");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    for (name, data) in &files {
        std::fs::write(dir.join(name), data)?;
    }
    std::fs::write(dir.join("manifest.json"), manifest(&version, &files))?;
    Ok(format!("ok, {version}, {} files in {}", files.len(), dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_names_every_file_the_page_asks_for() {
        let app = std::fs::read_to_string(crate::util::root().join("site/install/app.js")).unwrap();
        for name in FILES.iter().chain(&["firmware.ofw"]) {
            assert!(app.contains(&format!("releaseFile('{name}')")), "{name}");
        }
        let asked = app.matches("releaseFile('").count();
        assert!(asked > FILES.len());
        let m = manifest("0.1", &[("a.bin", b"abc".to_vec())]);
        assert!(m.contains(
            "\"a.bin\": { \"size\": 3, \"sha256\": \"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\" }"
        ));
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
