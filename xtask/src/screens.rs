//! `cargo xtask screens [--check]`: docs/screens/, the archive of the
//! firmware's screens by app (UI-7). The pictures are the golden images of
//! `sim/golden` (every one drawn by the simulator and compared on each test
//! run); the pages point to them, so no picture is stored twice.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Result, bail};

use crate::args::Args;
use crate::util::root;

/// Start of a golden image's name (the longest that matches counts), page.
const PAGES: &[(&str, &str)] = &[
    ("a11y", "accessibility"),
    ("accent", "home-and-system"),
    ("amber", "home-and-system"),
    ("app", "home-and-system"),
    ("app_about", "settings"),
    ("app_battery", "settings"),
    ("app_card_info", "settings"),
    ("app_check_card", "settings"),
    ("app_choice", "settings"),
    ("app_date", "settings"),
    ("app_developer", "settings"),
    ("app_diagnostics", "settings"),
    ("app_display", "settings"),
    ("app_format", "settings"),
    ("app_group", "settings"),
    ("app_home_apps", "settings"),
    ("app_list_roll", "settings"),
    ("app_reset", "settings"),
    ("app_settings", "settings"),
    ("app_slider", "settings"),
    ("app_sound", "settings"),
    ("app_time", "settings"),
    ("app_value", "settings"),
    ("auth", "authenticator"),
    ("books", "books"),
    ("bt", "bluetooth"),
    ("drive", "usb-drive"),
    ("games", "games"),
    ("ir", "jack-tools"),
    ("jack", "jack-tools"),
    ("library", "music"),
    ("media", "music"),
    ("media_files", "files"),
    ("media_np", "now-playing"),
    ("media_text", "files"),
    ("names", "files"),
    ("photos", "pictures"),
    ("pictures", "pictures"),
    ("playlist", "music"),
    ("radio", "radio"),
    ("recorder", "recorder"),
    ("remote", "remote"),
    ("seq", "sequencer"),
    ("soundcard", "usb-sound-card"),
    ("steps", "steps"),
    ("tape", "radio"),
    ("tools", "stopwatch-timer-alarm"),
    ("update", "update"),
    // The toolkit's own pictures: lists, menus, dialogs, bars.
    ("checks", "toolkit"),
    ("dialog", "toolkit"),
    ("home", "toolkit"),
    ("letter", "toolkit"),
    ("list", "toolkit"),
    ("marquee", "toolkit"),
    ("menu", "toolkit"),
    ("mini", "toolkit"),
    ("names", "files"),
    ("pending", "toolkit"),
    ("player", "toolkit"),
    ("settings", "toolkit"),
    ("status", "toolkit"),
    ("submenu", "toolkit"),
    ("text", "toolkit"),
    ("toast", "toolkit"),
    ("volume", "toolkit"),
    ("widgets", "toolkit"),
];

const HEAD: &str = "<!-- Made by `cargo xtask screens`; do not edit. -->\n\n";

fn page_of(name: &str) -> Option<&'static str> {
    let fits = |p: &str| name.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with(['_', '0', '1']));
    PAGES.iter().filter(|(p, _)| fits(p)).max_by_key(|(p, _)| p.len()).map(|(_, page)| *page)
}

/// A picture's name without its look, and the look.
fn split(name: &str) -> (&str, &str) {
    for theme in ["_dark", "_light"] {
        for script in ["_latin", "_cyrillic", "_cjk", ""] {
            let look = format!("{theme}{script}");
            if let Some(base) = name.strip_suffix(look.as_str()) {
                return (base, name.get(base.len() + 1..).unwrap_or(""));
            }
        }
    }
    name.strip_suffix("_amber").map_or((name, ""), |b| (b, "amber"))
}

fn title(page: &str) -> String {
    let t = page.replace('-', " ").replace("usb", "USB");
    let mut c = t.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Every file of docs/screens (name, contents) for the golden images `names`.
fn pages(names: &[String]) -> Result<BTreeMap<String, String>> {
    let mut by: BTreeMap<&str, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    for n in names {
        let Some(p) = page_of(n) else {
            bail!("golden image {n}.png belongs to no page: add its start to PAGES in xtask/src/screens.rs")
        };
        let (base, look) = split(n);
        by.entry(p).or_default().entry(base).or_default().push(look);
    }
    let mut out = BTreeMap::new();
    let mut index = format!(
        "{HEAD}# Screens\n\nEvery screen of the firmware by app, as the simulator draws it. The\npictures are the golden images in [`sim/golden`](../../sim/golden), which\nthe tests compare with what the code draws. Made again with\n`cargo xtask screens` (after `ORPHEUS_BLESS=1 cargo test -p orpheus-sim\n--test golden golden_images` when a screen changed).\n\n| App | Screens | Pictures |\n|---|---|---|\n"
    );
    for (page, screens) in &by {
        let t = title(page);
        let n: usize = screens.values().map(Vec::len).sum();
        writeln!(index, "| [{t}]({page}.md) | {} | {n} |", screens.len())?;
        let mut s = format!(
            "{HEAD}# {t}\n\n[All apps](README.md). Under each picture its other themes and languages.\n\n"
        );
        s.push_str("| | | | |\n|---|---|---|---|\n");
        for row in screens.iter().collect::<Vec<_>>().chunks(4) {
            for (base, looks) in row {
                let file = |l: &str| {
                    let sep = if l.is_empty() { "" } else { "_" };
                    format!("../../sim/golden/{base}{sep}{l}.png")
                };
                let first =
                    ["dark_latin", "dark", ""].into_iter().find(|l| looks.contains(l)).unwrap_or(looks[0]);
                write!(s, "| ![{base}]({})<br>`{base}`", file(first))?;
                for l in looks.iter().filter(|l| **l != first) {
                    let l = if l.is_empty() { "plain" } else { l };
                    write!(s, " [{}]({})", l.replace('_', " "), file(if l == "plain" { "" } else { l }))?;
                }
                s.push(' ');
            }
            s.push_str("|\n");
        }
        out.insert(format!("{page}.md"), s);
    }
    out.insert("README.md".into(), index);
    Ok(out)
}

fn golden_names() -> Result<Vec<String>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(root().join("sim/golden"))? {
        let p = e?.path();
        if p.extension().is_some_and(|x| x == "png") {
            v.extend(p.file_stem().and_then(|s| s.to_str()).map(String::from));
        }
    }
    v.sort();
    Ok(v)
}

/// The files that differ from what the golden images say.
fn stale(want: &BTreeMap<String, String>) -> Result<Vec<String>> {
    let dir = root().join("docs/screens");
    let mut bad: Vec<String> = want
        .iter()
        .filter(|(f, s)| std::fs::read_to_string(dir.join(f)).ok().as_ref() != Some(*s))
        .map(|(f, _)| f.clone())
        .collect();
    if dir.is_dir() {
        for e in std::fs::read_dir(&dir)? {
            let f = e?.file_name().to_string_lossy().to_string();
            if !want.contains_key(&f) {
                bad.push(f);
            }
        }
    }
    Ok(bad)
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let want = pages(&golden_names()?)?;
    let bad = stale(&want)?;
    if args.flag("check") {
        if !bad.is_empty() {
            bail!("docs/screens is not current ({}): run `cargo xtask screens`", bad.join(", "));
        }
        return Ok(format!("{} pages current", want.len()));
    }
    let dir = root().join("docs/screens");
    std::fs::create_dir_all(&dir)?;
    for f in &bad {
        match want.get(f) {
            Some(s) => std::fs::write(dir.join(f), s)?,
            None => std::fs::remove_file(dir.join(f))?,
        }
    }
    Ok(format!("{} pages, {} written or removed", want.len(), bad.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_split_and_placed() {
        assert_eq!(split("media_np_dark_cjk"), ("media_np", "dark_cjk"));
        assert_eq!(split("jack_gen_dark"), ("jack_gen", "dark"));
        assert_eq!(split("app_home_amber"), ("app_home", "amber"));
        assert_eq!(split("remote_idle_text2"), ("remote_idle_text2", ""));
        assert_eq!(page_of("media_np_menu_dark_latin"), Some("now-playing"));
        assert_eq!(page_of("media_music_dark_latin"), Some("music"));
        assert_eq!(page_of("app_group04_dark_latin"), Some("settings"));
        assert_eq!(page_of("nothing_dark"), None);
    }

    /// A golden image added, renamed or removed changes the pages.
    #[test]
    fn docs_screens_is_current() {
        let bad = stale(&pages(&golden_names().unwrap()).unwrap()).unwrap();
        assert!(bad.is_empty(), "run `cargo xtask screens`: {bad:?}");
    }
}
