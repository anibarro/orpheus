//! The same image from every checkout (docs/plan/07-tooling-testing.md
//! §2.1): cargo mixes the absolute path of a crate outside its workspace
//! (`crates/*` seen from `fw/`) into the crate's `-C metadata`; that hash is
//! part of every symbol name and of rustc's order of functions. So the
//! firmware build runs rustc through `xtask` itself, which gives the
//! repository's own crates a hash of what they are, not of where they lie.
//! `--remap-path-prefix` (`crate::build`) does the same for the texts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::args::Args;

/// Set for the wrapper: the repository's root.
const ROOT_VAR: &str = "ORPHEUS_RUSTC_ROOT";
/// In the rustflags: it makes cargo compile anew what was built without the
/// wrapper, and with an older rule of it (count up on a change).
pub const MARK: &str = "orpheus_same_bytes=\\\"1\\\"";

/// Has `cargo` run rustc through this program.
pub fn wrap(c: &mut Command) -> Result<()> {
    c.env("RUSTC_WRAPPER", std::env::current_exe().context("own path")?);
    c.env(ROOT_VAR, crate::util::root());
    Ok(())
}

/// Called as rustc's wrapper: `Some` exit code of rustc. The first
/// argument is then the compiler.
pub fn wrapper() -> Option<Result<i32>> {
    let root = PathBuf::from(std::env::var_os(ROOT_VAR)?);
    let mut a = std::env::args_os().skip(1);
    let rustc = a.next()?;
    let args: Vec<OsString> = a.collect();
    let own = std::env::var_os("CARGO_MANIFEST_DIR").is_some_and(|d| Path::new(&d).starts_with(&root));
    let args = if own { stable(args, &std::env::var("CARGO_PKG_VERSION").unwrap_or_default()) } else { args };
    let run = || Ok(Command::new(&rustc).args(&args).status().context("rustc")?.code().unwrap_or(1));
    Some(run())
}

/// `xtask same-bytes [--features F]`: HEAD in a directory of its own, built
/// there by its own `xtask`, gives the slot image that lies in
/// `target/orpheus` (build that first, from a clean checkout).
pub fn cmd(args: &mut Args) -> Result<String> {
    let features = args.value("features");
    let root = crate::util::root();
    let out = |c: &mut Command| -> Result<Vec<u8>> {
        let o = c.current_dir(&root).output().with_context(|| format!("spawn {c:?}"))?;
        if !o.status.success() {
            bail!("{c:?}: {}", String::from_utf8_lossy(&o.stderr));
        }
        Ok(o.stdout)
    };
    let changed = out(Command::new("git").args(["status", "--porcelain", "--untracked-files=no"]))?;
    if !changed.is_empty() {
        bail!("the checkout has changes; HEAD is what is compared:\n{}", String::from_utf8_lossy(&changed));
    }
    let here = std::fs::read(root.join("target/orpheus/firmware.yfw")).context("build the firmware first")?;
    // Longer than the checkout's own path, and at another depth.
    let dir = root.join("target/same-bytes/another/checkout");
    let _ = std::fs::remove_dir_all(root.join("target/same-bytes"));
    std::fs::create_dir_all(&dir)?;
    let tar = root.join("target/same-bytes/head.tar");
    out(Command::new("git").args(["archive", "-o"]).arg(&tar).arg("HEAD"))?;
    out(Command::new("tar").arg("-xf").arg(&tar).arg("-C").arg(&dir))?;
    let mut c = crate::util::cargo();
    c.current_dir(&dir).args(["run", "--quiet", "--package", "xtask", "--", "build", "--release"]);
    if let Some(f) = &features {
        c.args(["--features", f]);
    }
    for (k, _) in std::env::vars() {
        if k.starts_with("CARGO_MANIFEST") || k.starts_with("CARGO_PKG") || k == ROOT_VAR {
            c.env_remove(k);
        }
    }
    crate::util::run(c.env_remove("RUSTC_WRAPPER"))?;
    let there = std::fs::read(dir.join("target/orpheus/firmware.yfw"))?;
    let sha = |b: &[u8]| Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect::<String>();
    if here != there {
        let at = here.iter().zip(&there).position(|(a, b)| a != b);
        bail!(
            "another image from another path: {} here, {} there, first difference at {at:x?}",
            sha(&here),
            sha(&there)
        );
    }
    std::fs::remove_dir_all(root.join("target/same-bytes"))?;
    Ok(format!("ok, {} B, sha256 {} from two paths", here.len(), sha(&here)))
}

/// `args` with cargo's `-C metadata=` replaced by a hash of the crate's
/// name, version, kind, target and `--cfg`s.
fn stable(mut args: Vec<OsString>, version: &str) -> Vec<OsString> {
    let text: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let mut what: Vec<String> = vec![version.into()];
    for (i, a) in text.iter().enumerate() {
        if ["--crate-name", "--crate-type", "--target", "--cfg"].contains(&a.as_str()) {
            what.push(format!("{a} {}", text.get(i + 1).map_or("", |v| v)));
        }
    }
    what.sort_unstable();
    let hash = Sha256::digest(what.join("\n"));
    let hash: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    for (i, a) in text.iter().enumerate() {
        if a.starts_with("metadata=") && i > 0 && text[i - 1] == "-C" {
            args[i] = format!("metadata={hash}").into();
        }
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(metadata: &str, feature: &str) -> Vec<OsString> {
        [
            "--crate-name",
            "orpheus_fs",
            "/a/b.rs",
            "--cfg",
            feature,
            "-C",
            metadata,
            "-C",
            "extra-filename=-12",
        ]
        .map(OsString::from)
        .to_vec()
    }

    /// 2026-12-28: the lead's build of a commit differed from the author's:
    /// cargo's hash of a path crate holds the checkout's path.
    #[test]
    fn regress_an_image_depended_on_the_checkouts_path() {
        let a = stable(args("metadata=1111", "feature=\"x\""), "0.1.0");
        assert_eq!(a, stable(args("metadata=2222", "feature=\"x\""), "0.1.0"));
        // Only the hash is another; features and versions keep crates apart.
        assert_eq!((a.len(), &a[..6], &a[7..]), (9, &args("", "feature=\"x\"")[..6], &args("", "")[7..]));
        assert_ne!(a[6], stable(args("metadata=1111", "feature=\"y\""), "0.1.0")[6]);
        assert_ne!(a[6], stable(args("metadata=1111", "feature=\"x\""), "0.2.0")[6]);
    }
}
