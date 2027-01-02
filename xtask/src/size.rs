//! `xtask size [--check] [--per-app] [--json] [--bin NAME] [--elf PATH]` (07 §4.2):
//! sizes of the ELF by region and, for a paged image, per crate/app and placement
//! from its `layout.json`; `--check` enforces `budgets.toml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use object::{Object, ObjectSection, ObjectSymbol, SectionKind};
use orpheus_pager::PAGE_SIZE;
use serde::{Deserialize, Serialize};

use crate::args::Args;
use crate::pagelink::{Layout, SectionInfo, artefacts};
use crate::util::{log, root};

#[derive(Default, Debug)]
pub struct Sizes {
    /// Loaded bytes in SRAM0 (text, rodata, data).
    pub resident: u64,
    /// Zero-initialised / uninitialised bytes in SRAM0.
    pub bss: u64,
    /// Bytes per region name (SRAM1/2/3, paged).
    pub other: BTreeMap<&'static str, u64>,
    pub uses_core_fmt: bool,
    pub panic_callers: usize,
    pub largest: Vec<(String, u64)>,
}

fn region(addr: u64) -> &'static str {
    match addr {
        0x0010_0000..0x0013_8000 => "sram0",
        0x0015_8000..0x0016_0000 => "sram1",
        0x0020_0000..0x0030_0000 => "sram2/paged-code",
        0x0030_0000..0x0040_0000 => "sram3/paged-rodata",
        _ => "other",
    }
}

pub fn measure(elf: &PathBuf) -> Result<Sizes> {
    let data = std::fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    let f = object::File::parse(&*data)?;
    let mut s = Sizes::default();
    for sec in f.sections() {
        let size = sec.size();
        if size == 0 || sec.address() == 0 {
            continue;
        }
        let r = region(sec.address());
        let nobits = matches!(sec.kind(), SectionKind::UninitializedData | SectionKind::UninitializedTls);
        if sec.name() == Ok(".ovl_uac") {
            // In memory the pool has anyway (02 §3.8).
            *s.other.entry("overlay").or_default() += size;
        } else if r == "sram0" {
            if nobits {
                // The stack has its own budget (and fills the rest of SRAM0).
                if sec.name() != Ok(".stack") {
                    s.bss += size;
                }
            } else {
                s.resident += size;
            }
        } else {
            *s.other.entry(r).or_default() += size;
        }
    }
    let mut syms: Vec<(String, u64)> = Vec::new();
    for sym in f.symbols() {
        let Ok(name) = sym.name() else { continue };
        if name.contains("core3fmt5write") || name.contains("core::fmt::write") {
            s.uses_core_fmt = true;
        }
        if name.contains("core9panicking") {
            s.panic_callers += 1;
        }
        if sym.size() > 0 {
            syms.push((name.to_string(), sym.size()));
        }
    }
    syms.sort_by_key(|s| std::cmp::Reverse(s.1));
    syms.truncate(10);
    s.largest = syms;
    Ok(s)
}

fn budgets() -> Result<toml::Table> {
    let p = root().join("budgets.toml");
    let t = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
    Ok(toml::from_str(&t)?)
}

fn budget(t: &toml::Table, section: &str, key: &str) -> Option<u64> {
    t.get(section)?.get(key)?.as_integer().and_then(|v| u64::try_from(v).ok())
}

/// Bytes per crate and placement, from `layout.json`.
#[derive(Default)]
struct CrateSizes {
    resident_code: u64,
    resident_rodata: u64,
    paged_code: u64,
    paged_rodata: u64,
    ram: u64,
}

impl CrateSizes {
    fn total(&self) -> u64 {
        self.resident_code + self.resident_rodata + self.paged_code + self.paged_rodata + self.ram
    }
}

/// Whole pages of the code window beside the banks that new common code can
/// take: those free, and those with `[cold]` code that pagelink brought back.
pub fn common_pages_free(l: &crate::pagelink::Layout) -> u32 {
    l.pages.code_room / orpheus_pager::PAGE_SIZE
}

/// The common code pages: in use, in the window beside the banks, free.
pub fn common_line(l: &crate::pagelink::Layout) -> String {
    let (max, free) = (l.pages.code_max, common_pages_free(l));
    format!("  common code pages: {} of {max} needed, {free} free", max.saturating_sub(free))
}

/// The slot's use and the room left in it (the image is header, resident
/// part and page store; `budgets.toml` `slot_bytes_*`).
pub fn slot_line(l: &crate::pagelink::Layout) -> String {
    let key = if l.slot.layout == "full" { "slot_bytes_full" } else { "slot_bytes_dual" };
    match budgets().ok().and_then(|b| budget(&b, "firmware", key)) {
        Some(max) => format!(
            "  slot: {} of {max} B, room {} B",
            l.slot.bytes,
            i64::try_from(max).unwrap_or(i64::MAX) - i64::from(l.slot.bytes)
        ),
        None => format!("  slot: {} B", l.slot.bytes),
    }
}

fn paged_report(l: &Layout) -> Vec<String> {
    let mut by_crate: BTreeMap<&str, CrateSizes> = BTreeMap::new();
    for s in &l.sections {
        let c = by_crate.entry(s.krate.as_str()).or_default();
        let n = u64::from(s.size);
        match (s.placement.as_str(), s.kind.as_str()) {
            ("paged", "code") => c.paged_code += n,
            ("paged", _) => c.paged_rodata += n,
            ("ram", _) => c.ram += n,
            (_, "code") => c.resident_code += n,
            _ => c.resident_rodata += n,
        }
    }
    let mut rows: Vec<(&str, CrateSizes)> = by_crate.into_iter().collect();
    rows.sort_by_key(|(name, c)| (std::cmp::Reverse(c.total()), *name));
    let mut out = vec![
        format!(
            "  pages: code {}/{} ({} B in sections), rodata {}/{} ({} B); slot {} B ({} layout)",
            l.pages.code,
            l.pages.code_max,
            l.pages.code_bytes,
            l.pages.rodata,
            l.pages.rodata_max,
            l.pages.rodata_bytes,
            l.slot.bytes,
            l.slot.layout
        ),
        format!(
            "  {:<28}{:>9}{:>9}{:>9}{:>9}{:>9}",
            "crate", "res.code", "res.ro", "pg.code", "pg.ro", "ram"
        ),
    ];
    for (name, c) in rows.iter().take(25) {
        out.push(format!(
            "  {name:<28}{:>9}{:>9}{:>9}{:>9}{:>9}",
            c.resident_code, c.resident_rodata, c.paged_code, c.paged_rodata, c.ram
        ));
    }
    if rows.len() > 25 {
        out.push(format!("  ({} more crates)", rows.len() - 25));
    }
    out
}

/// Paged bytes per logical app/subsystem, from `layout.json`.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
struct AppSizes {
    paged_code: u64,
    cold_code: u64,
    paged_rodata: u64,
}

impl AppSizes {
    fn total(&self) -> u64 {
        self.paged_code + self.cold_code + self.paged_rodata
    }

    fn pages_8k(&self) -> f64 {
        ((self.total() as f64 / f64::from(PAGE_SIZE)) * 100.0).round() / 100.0
    }
}

/// Machine-readable output for `cargo xtask size --json`.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct SizeJson {
    pub elf: String,
    pub resident: u64,
    pub bss: u64,
    pub uses_core_fmt: bool,
    pub panic_callers: usize,
    pub pages: Option<PagesJson>,
    pub per_app: Vec<AppJson>,
    pub budget_ok: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub budget_failures: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PagesJson {
    pub code_used: u32,
    pub code_max: u32,
    pub rodata_used: u32,
    pub rodata_max: u32,
    pub code_bytes: u32,
    pub rodata_bytes: u32,
    pub cold_pages: u32,
    pub cold_bytes: u32,
    pub code_room: u32,
    pub code_free: u32,
    pub cold_back: u32,
    pub rodata_free: u32,
    pub slot_bytes: u32,
    pub slot_layout: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct AppJson {
    pub app: String,
    pub paged_code: u64,
    pub cold_code: u64,
    pub paged_rodata: u64,
    pub total_paged: u64,
    pub pages_8k: f64,
}

fn has_mod(symbol: &str, module: &str) -> bool {
    let mut rest = symbol;
    while let Some(pos) = rest.find(module) {
        let after = &rest[pos + module.len()..];
        if after.is_empty() || after.starts_with("::") || after.starts_with('>') {
            return true;
        }
        rest = after;
    }
    false
}

/// Classify a `layout.json` section `(crate, demangled symbol)` into a logical
/// app or subsystem bucket.
pub(crate) fn classify_app(krate: &str, symbol: &str) -> &'static str {
    match krate {
        "orpheus_books" => return "books",
        "orpheus_games" => return "games",
        "orpheus_tts" => return "speech",
        "orpheus_bt" => return "bluetooth",
        "orpheus_fm" => return "radio",
        "orpheus_rec" | "orpheus_tape" => return "recorder",
        "orpheus_img" => return "pictures",
        "orpheus_steps" => return "steps",
        "orpheus_ir" => return "infrared",
        "orpheus_jack" | "orpheus_meas" => return "jack",
        "orpheus_playlist" => return "music",
        "orpheus_otp" | "orpheus_fido" => return "authenticator",
        "orpheus_usb" | "orpheus_hid" | "embassy_usb" | "embassy_usb_driver" => return "usb_drive",
        "orpheus_player" | "orpheus_audio" | "orpheus_dsp" | "orpheus_codecs" | "orpheus_ogg"
        | "orpheus_meta" | "orpheus_library" | "orpheus_index" | "orpheus_midi" | "orpheus_synth"
        | "orpheus_seq" => return "music",
        c if c.starts_with("orpheus_codec_") => return "music",
        _ => {}
    }

    if krate == "orpheus_apps" {
        if has_mod(symbol, "orpheus_apps::books") || has_mod(symbol, "orpheus_apps::screens::books") {
            return "books";
        }
        if has_mod(symbol, "orpheus_apps::games")
            || has_mod(symbol, "orpheus_apps::screens::games")
            || has_mod(symbol, "orpheus_apps::screens::game")
            || has_mod(symbol, "orpheus_apps::screens::salvo")
            || has_mod(symbol, "orpheus_apps::screens::bricks")
            || has_mod(symbol, "orpheus_apps::screens::solitaire")
        {
            return "games";
        }
        if has_mod(symbol, "orpheus_apps::screens::bluetooth") {
            return "bluetooth";
        }
        if has_mod(symbol, "orpheus_apps::screens::radio") {
            return "radio";
        }
        if has_mod(symbol, "orpheus_apps::screens::recorder") {
            return "recorder";
        }
        if has_mod(symbol, "orpheus_apps::ir") || has_mod(symbol, "orpheus_apps::screens::ir") {
            return "infrared";
        }
        if has_mod(symbol, "orpheus_apps::jack") || has_mod(symbol, "orpheus_apps::screens::jack") {
            return "jack";
        }
        if has_mod(symbol, "orpheus_apps::read_aloud") {
            return "speech";
        }
        if has_mod(symbol, "orpheus_apps::photos") || has_mod(symbol, "orpheus_apps::screens::pictures") {
            return "pictures";
        }
        if has_mod(symbol, "orpheus_apps::screens::steps") {
            return "steps";
        }
        if has_mod(symbol, "orpheus_apps::screens::clocks") || has_mod(symbol, "orpheus_apps::tools") {
            return "stopwatch";
        }
        if has_mod(symbol, "orpheus_apps::screens::auth") {
            return "authenticator";
        }
        if has_mod(symbol, "orpheus_apps::screens::drive") {
            return "usb_drive";
        }
        if has_mod(symbol, "orpheus_apps::screens::player")
            || has_mod(symbol, "orpheus_apps::screens::library")
            || has_mod(symbol, "orpheus_apps::screens::lists")
            || has_mod(symbol, "orpheus_apps::screens::seq")
            || has_mod(symbol, "orpheus_apps::browse")
            || has_mod(symbol, "orpheus_apps::lyrics")
            || has_mod(symbol, "orpheus_apps::seq")
        {
            return "music";
        }
        return "core_shell";
    }

    if krate == "firmware" {
        if has_mod(symbol, "firmware::books") {
            return "books";
        }
        if has_mod(symbol, "firmware::games") {
            return "games";
        }
        if has_mod(symbol, "firmware::speech") || has_mod(symbol, "firmware::audio::speech") {
            return "speech";
        }
        if has_mod(symbol, "firmware::bt") {
            return "bluetooth";
        }
        if has_mod(symbol, "firmware::fm") {
            return "radio";
        }
        if has_mod(symbol, "firmware::rec") || has_mod(symbol, "firmware::tape") {
            return "recorder";
        }
        if has_mod(symbol, "firmware::ir") {
            return "infrared";
        }
        if has_mod(symbol, "firmware::jack") || has_mod(symbol, "firmware::meas") {
            return "jack";
        }
        if has_mod(symbol, "firmware::pictures") || has_mod(symbol, "firmware::photos") {
            return "pictures";
        }
        if has_mod(symbol, "firmware::sensor") {
            return "steps";
        }
        if has_mod(symbol, "firmware::vault") || has_mod(symbol, "firmware::fido") {
            return "authenticator";
        }
        if has_mod(symbol, "firmware::drive") || has_mod(symbol, "firmware::usbdev") {
            return "usb_drive";
        }
        if ["audio", "library", "lyrics", "playlists"]
            .iter()
            .any(|m| has_mod(symbol, &format!("firmware::{m}")))
        {
            return "music";
        }
        return "core_shell";
    }

    if krate == "orpheus_ui" {
        if has_mod(symbol, "orpheus_ui::a11y") {
            return "speech";
        }
        return "core_shell";
    }

    match krate {
        "orpheus_input" | "orpheus_settings" | "orpheus_power" | "orpheus_update" | "orpheus_proto"
        | "orpheus_pager" | "orpheus_fs" | "orpheus_sdcard" | "atj2157_hal" | "yoton_bsp"
        | "embassy_executor" | "embassy_time" | "embassy_sync" | "embassy_futures" | "static_cell" => {
            "core_shell"
        }
        _ => "other",
    }
}

fn is_cold_section(s: &SectionInfo) -> bool {
    s.reason.starts_with("cold:") || s.reason.starts_with("cold-shared:")
}

fn per_app_breakdown(sections: &[SectionInfo]) -> Vec<(&'static str, AppSizes)> {
    let mut by_app: BTreeMap<&'static str, AppSizes> = BTreeMap::new();
    for s in sections {
        if s.placement != "paged" {
            continue;
        }
        let bucket = classify_app(&s.krate, &s.symbol);
        let entry = by_app.entry(bucket).or_default();
        let n = u64::from(s.size);
        if s.kind == "code" {
            if is_cold_section(s) {
                entry.cold_code += n;
            } else {
                entry.paged_code += n;
            }
        } else {
            entry.paged_rodata += n;
        }
    }
    let mut rows: Vec<(&'static str, AppSizes)> = by_app.into_iter().filter(|(_, a)| a.total() > 0).collect();
    rows.sort_by_key(|(name, a)| (std::cmp::Reverse(a.total()), *name));
    rows
}

fn per_app_report(l: &Layout) -> Vec<String> {
    let rows = per_app_breakdown(&l.sections);
    let mut out = vec![
        "  per-app paged breakdown (8 KiB pages):".into(),
        format!(
            "  {:<18}{:>10}{:>10}{:>10}{:>10}{:>8}",
            "app", "pg.code", "cold", "pg.ro", "total", "~pages"
        ),
    ];
    let mut tot = AppSizes::default();
    for (name, a) in &rows {
        tot.paged_code += a.paged_code;
        tot.cold_code += a.cold_code;
        tot.paged_rodata += a.paged_rodata;
        out.push(format!(
            "  {name:<18}{:>10}{:>10}{:>10}{:>10}{:>8.2}",
            a.paged_code,
            a.cold_code,
            a.paged_rodata,
            a.total(),
            a.pages_8k()
        ));
    }
    out.push(format!(
        "  {:<18}{:>10}{:>10}{:>10}{:>10}{:>8.2}",
        "TOTAL",
        tot.paged_code,
        tot.cold_code,
        tot.paged_rodata,
        tot.total(),
        tot.pages_8k()
    ));
    out
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn find_layout_path(explicit: Option<&Path>, bin: &str) -> PathBuf {
    let Some(e) = explicit else {
        return artefacts(bin).layout;
    };
    let stem = e.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    if let Some(dir) = e.parent().filter(|p| !p.as_os_str().is_empty()) {
        let file = if stem == "firmware" { "layout.json".into() } else { format!("{stem}.layout.json") };
        let sibling = dir.join(file);
        if sibling.exists() {
            return sibling;
        }
    }
    artefacts(stem).layout
}

fn check_budgets(elf: &Path, s: &Sizes, layout: Option<&Layout>) -> Result<Vec<String>> {
    let b = budgets()?;
    let is_bringup = elf.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bringup-"));
    let mut fails = Vec::new();
    if is_bringup {
        if let Some(max) = budget(&b, "bringup", "image_bytes")
            && s.resident > max
        {
            fails.push(format!("bring-up image {} > {max}", s.resident));
        }
    } else {
        for (what, val, key) in [("resident", s.resident, "resident_bytes"), ("bss", s.bss, "bss_bytes")] {
            if let Some(max) = budget(&b, "firmware", key)
                && val > max
            {
                fails.push(format!("{what} {val} > budget {max}"));
            }
        }
        if s.uses_core_fmt {
            fails.push("core::fmt::write is linked into the firmware".into());
        }
    }
    if let Some(l) = layout {
        let section = if is_bringup { "bringup" } else { "firmware" };
        let slot_key = if l.slot.layout == "full" { "slot_bytes_full" } else { "slot_bytes_dual" };
        for (what, val, key) in [
            ("code pages", u64::from(l.pages.code), "code_pages"),
            ("rodata pages", u64::from(l.pages.rodata), "rodata_pages"),
            ("slot", u64::from(l.slot.bytes), slot_key),
        ] {
            if let Some(max) = budget(&b, section, key)
                && val > max
            {
                fails.push(format!("{what} {val} > budget {max}"));
            }
        }
        if !is_bringup
            && let (Some(min), Some(max)) =
                (budget(&b, "firmware", "slot_room_min_bytes"), budget(&b, section, slot_key))
            && u64::from(l.slot.bytes) + min > max
        {
            fails.push(format!(
                "slot room {} B < slot_room_min_bytes {min}",
                max.saturating_sub(u64::from(l.slot.bytes))
            ));
        }
        // PG-4: the pages beside the bank window are what every feature
        // shares, in a bank or not.
        if !is_bringup
            && let Some(min) = budget(&b, "firmware", "common_pages_free_min")
            && u64::from(common_pages_free(l)) < min
        {
            fails.push(format!("{} < common_pages_free_min {min}", common_line(l).trim()));
        }
        // PG-3: the code window filled silently until a package no longer
        // fit (128/128 pages, 2026-11-28). A floor on the room for code.
        if !is_bringup
            && let Some(min) = budget(&b, "firmware", "code_room_min_bytes")
            && u64::from(l.pages.code_room) < min
        {
            fails.push(format!(
                "room for code {} B < code_room_min_bytes {min} (code window free {} B, [cold] code back {} B, rodata free {} B)",
                l.pages.code_room, l.pages.code_free, l.pages.cold_back, l.pages.rodata_free
            ));
        }
    }
    Ok(fails)
}

fn build_json(elf: &Path, s: &Sizes, layout: Option<&Layout>, fails: Vec<String>) -> SizeJson {
    let pages = layout.map(|l| PagesJson {
        code_used: l.pages.code,
        code_max: l.pages.code_max,
        rodata_used: l.pages.rodata,
        rodata_max: l.pages.rodata_max,
        code_bytes: l.pages.code_bytes,
        rodata_bytes: l.pages.rodata_bytes,
        cold_pages: l.pages.cold,
        cold_bytes: l.pages.cold_bytes,
        code_room: l.pages.code_room,
        code_free: l.pages.code_free,
        cold_back: l.pages.cold_back,
        rodata_free: l.pages.rodata_free,
        slot_bytes: l.slot.bytes,
        slot_layout: l.slot.layout.clone(),
    });
    let per_app = layout
        .map(|l| {
            per_app_breakdown(&l.sections)
                .into_iter()
                .map(|(app, a)| AppJson {
                    app: app.into(),
                    paged_code: a.paged_code,
                    cold_code: a.cold_code,
                    paged_rodata: a.paged_rodata,
                    total_paged: a.total(),
                    pages_8k: a.pages_8k(),
                })
                .collect()
        })
        .unwrap_or_default();
    SizeJson {
        elf: elf.display().to_string(),
        resident: s.resident,
        bss: s.bss,
        uses_core_fmt: s.uses_core_fmt,
        panic_callers: s.panic_callers,
        pages,
        per_app,
        budget_ok: fails.is_empty(),
        budget_failures: fails,
    }
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let check = args.flag("check");
    let per_app = args.flag("per-app");
    let json = args.flag("json");
    let bin = args.value("bin").unwrap_or_else(|| "firmware".into());
    let explicit = args.value("elf").map(PathBuf::from);
    if explicit.is_none() {
        crate::buildstate::require(&bin)?;
    }
    let elf = explicit.clone().unwrap_or_else(|| artefacts(&bin).elf);
    if !elf.exists() {
        bail!("{} does not exist; run `cargo xtask build` first", elf.display());
    }
    // A paged image has a layout.json next to it.
    let layout_path = find_layout_path(explicit.as_deref(), &bin);
    let layout = Layout::load(&layout_path).ok().filter(|l| paths_match(Path::new(&l.elf), &elf));
    let s = measure(&elf)?;
    if json {
        let fails = check_budgets(&elf, &s, layout.as_ref())?;
        let report = build_json(&elf, &s, layout.as_ref(), fails.clone());
        println!("{}", serde_json::to_string_pretty(&report)?);
        if check && !fails.is_empty() {
            bail!("{}", fails.join("; "));
        }
        return Ok(String::new());
    }
    log(&format!("{}", elf.display()));
    log(&format!("  resident (SRAM0 loaded)   {:>8} bytes", s.resident));
    log(&format!("  bss (SRAM0)               {:>8} bytes", s.bss));
    for (r, n) in &s.other {
        log(&format!("  {r:<26}{n:>8} bytes"));
    }
    log(&format!("  core::fmt linked          {}", s.uses_core_fmt));
    log(&format!("  panic symbols             {}", s.panic_callers));
    log("  largest symbols:");
    for (n, z) in &s.largest {
        log(&format!("    {z:>7}  {n}"));
    }
    if let Some(l) = &layout {
        log(&format!(
            "  room for code             {:>8} bytes (code window free {}, [cold] back {}, rodata free {})",
            l.pages.code_room, l.pages.code_free, l.pages.cold_back, l.pages.rodata_free
        ));
        log(&slot_line(l));
        log(&common_line(l));
        for line in paged_report(l) {
            log(&line);
        }
        if per_app {
            for line in per_app_report(l) {
                log(&line);
            }
        }
    } else if per_app {
        log("  per-app breakdown unavailable: no matching layout.json");
    }
    if !check {
        return Ok(format!("resident {} B, bss {} B", s.resident, s.bss));
    }
    let fails = check_budgets(&elf, &s, layout.as_ref())?;
    if fails.is_empty() {
        Ok(format!("within budgets (resident {} B, bss {} B)", s.resident, s.bss))
    } else {
        bail!("{}", fails.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pagelink::{PagesInfo, ResidentInfo, SlotInfo};

    fn sec(krate: &str, symbol: &str, kind: &str, placement: &str, reason: &str, size: u32) -> SectionInfo {
        SectionInfo {
            section: ".text.test".into(),
            symbol: symbol.into(),
            krate: krate.into(),
            kind: kind.into(),
            placement: placement.into(),
            reason: reason.into(),
            addr: 0x0020_0000,
            size,
            page: Some(0),
            store_offset: Some(0),
        }
    }

    fn sample_layout(sections: Vec<SectionInfo>) -> Layout {
        Layout {
            format: 1,
            bin: "firmware".into(),
            elf: "/tmp/firmware.elf".into(),
            map: "/tmp/firmware.map".into(),
            build_id: "00000000".into(),
            features: Vec::new(),
            slot: SlotInfo {
                layout: "full".into(),
                bytes: 1_500_000,
                resident_off: 0,
                resident_len: 60_000,
                resident_sum: 0,
                pages_off: 60_000,
                pages_len: 1_440_000,
                pages_crc: 0,
            },
            resident: ResidentInfo {
                load_addr: 0x0010_0000,
                entry: 0x0010_0001,
                image_bytes: 60_000,
                text: 30_000,
                rodata: 14_000,
                data: 16_000,
                bss: 140_000,
            },
            pages: PagesInfo {
                code: 120,
                rodata: 50,
                code_max: 128,
                rodata_max: 64,
                code_bytes: 950_000,
                rodata_bytes: 250_000,
                code_padding: 0,
                code_filler: 0,
                cold: 10,
                cold_bytes: 80_000,
                cold_conflicts: 0,
                cold_loads: 0,
                cold_unbounceable: 0,
                code_free: 65_536,
                cold_back: 40_000,
                rodata_free: 90_000,
                code_room: 105_536,
                bank_window: 0,
                banks: Default::default(),
                bank_branches: 0,
                bank_checked: 0,
            },
            groups: Vec::new(),
            clusters: Vec::new(),
            roots: Vec::new(),
            sections,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn classify_app_covers_all_buckets() {
        assert_eq!(classify_app("orpheus_codec_mp3", "orpheus_codec_mp3::decode"), "music");
        assert_eq!(classify_app("orpheus_player", "orpheus_player::play"), "music");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::player::draw"), "music");
        assert_eq!(classify_app("firmware", "firmware::audio::play_file"), "music");
        assert_eq!(classify_app("orpheus_books", "orpheus_books::epub::open"), "books");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::books::draw"), "books");
        assert_eq!(classify_app("firmware", "firmware::books::on"), "books");
        assert_eq!(classify_app("orpheus_games", "orpheus_games::salvo::step"), "games");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::bricks::draw"), "games");
        assert_eq!(classify_app("firmware", "firmware::games::tick"), "games");
        assert_eq!(classify_app("orpheus_tts", "orpheus_tts::Synth::frame"), "speech");
        assert_eq!(classify_app("firmware", "firmware::speech::run"), "speech");
        assert_eq!(classify_app("firmware", "firmware::audio::speech::mix"), "speech");
        assert_eq!(classify_app("orpheus_ui", "orpheus_ui::a11y::describe"), "speech");
        assert_eq!(classify_app("orpheus_bt", "orpheus_bt::scan"), "bluetooth");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::bluetooth::draw"), "bluetooth");
        assert_eq!(classify_app("firmware", "firmware::bt::status_reply"), "bluetooth");
        assert_eq!(classify_app("orpheus_fm", "orpheus_fm::tune"), "radio");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::radio::draw"), "radio");
        assert_eq!(classify_app("firmware", "firmware::fm::status_reply"), "radio");
        assert_eq!(classify_app("orpheus_rec", "orpheus_rec::encode"), "recorder");
        assert_eq!(classify_app("orpheus_tape", "orpheus_tape::write"), "recorder");
        assert_eq!(classify_app("firmware", "firmware::rec::record"), "recorder");
        assert_eq!(classify_app("orpheus_img", "orpheus_img::jpeg::decode"), "pictures");
        assert_eq!(classify_app("firmware", "firmware::pictures::make_art"), "pictures");
        assert_eq!(classify_app("orpheus_steps", "orpheus_steps::count"), "steps");
        assert_eq!(classify_app("firmware", "firmware::sensor::take"), "steps");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::clocks::draw"), "stopwatch");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::tools::Tools::poll"), "stopwatch");
        assert_eq!(classify_app("orpheus_otp", "orpheus_otp::totp"), "authenticator");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::auth::draw"), "authenticator");
        assert_eq!(classify_app("firmware", "firmware::vault::unlock"), "authenticator");
        assert_eq!(classify_app("orpheus_usb", "orpheus_usb::msc::poll"), "usb_drive");
        assert_eq!(
            classify_app("firmware", "<firmware::usbdev::Fw as orpheus_usb::Host>::poll"),
            "usb_drive"
        );
        assert_eq!(classify_app("orpheus_ui", "orpheus_ui::shell::draw"), "core_shell");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::AppScreen::draw"), "core_shell");
        assert_eq!(classify_app("firmware", "firmware::ui::Ui::step"), "core_shell");
        assert_eq!(classify_app("orpheus_ir", "orpheus_ir::learn"), "infrared");
        assert_eq!(classify_app("firmware", "firmware::ir::send"), "infrared");
        assert_eq!(classify_app("orpheus_apps", "orpheus_apps::screens::jack::draw"), "jack");
        assert_eq!(classify_app("firmware", "firmware::photos::next"), "pictures");
        assert_eq!(classify_app("firmware", "firmware::playlists::save"), "music");
        assert_eq!(classify_app("core", "core::slice::sort"), "other");
    }

    #[test]
    fn per_app_breakdown_splits_paged_cold_and_rodata() {
        let sections = vec![
            sec("orpheus_books", "orpheus_books::open", "code", "paged", "default", 4096),
            sec("orpheus_books", "orpheus_books::cold_fn", "code", "paged", "cold:default", 2048),
            sec("orpheus_books", "orpheus_books::shared_fn", "code", "paged", "cold-shared:default", 1024),
            sec("orpheus_books", "orpheus_books::TABLE", "rodata", "paged", "default", 1024),
            sec("orpheus_books", "orpheus_books::RES", "code", "resident", "rule:test", 9999),
            sec("orpheus_tts", "orpheus_tts::lexicon", "rodata", "paged", "default", 16384),
        ];
        let rows = per_app_breakdown(&sections);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "speech");
        assert_eq!(rows[0].1.paged_rodata, 16384);
        assert_eq!(rows[0].1.pages_8k(), 2.0);
        assert_eq!(rows[1].0, "books");
        assert_eq!(rows[1].1.paged_code, 4096);
        assert_eq!(rows[1].1.cold_code, 3072);
        assert_eq!(rows[1].1.paged_rodata, 1024);
        assert_eq!(rows[1].1.total(), 8192);
        assert_eq!(rows[1].1.pages_8k(), 1.0);
    }

    #[test]
    fn size_json_roundtrip_and_fields() {
        let layout = sample_layout(vec![
            sec("orpheus_codec_mp3", "orpheus_codec_mp3::decode", "code", "paged", "default", 8192),
            sec("orpheus_books", "orpheus_books::open", "code", "paged", "cold:default", 4096),
        ]);
        let sizes = Sizes { resident: 60_000, bss: 140_000, ..Sizes::default() };
        let report = build_json(Path::new("target/orpheus/firmware.elf"), &sizes, Some(&layout), Vec::new());
        let text = serde_json::to_string_pretty(&report).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["resident"], 60_000);
        assert_eq!(parsed["bss"], 140_000);
        assert_eq!(parsed["budget_ok"], true);
        assert_eq!(parsed["pages"]["code_used"], 120);
        assert_eq!(parsed["pages"]["code_max"], 128);
        assert_eq!(parsed["pages"]["rodata_used"], 50);
        assert_eq!(parsed["pages"]["rodata_max"], 64);
        assert_eq!(parsed["pages"]["code_room"], 105_536);
        assert_eq!(parsed["pages"]["code_free"], 65_536);
        assert_eq!(parsed["pages"]["cold_back"], 40_000);
        assert_eq!(parsed["pages"]["rodata_free"], 90_000);
        assert_eq!(parsed["per_app"][0]["app"], "music");
        assert_eq!(parsed["per_app"][0]["pages_8k"], 1.0);
        assert_eq!(parsed["per_app"][1]["app"], "books");
        assert_eq!(parsed["per_app"][1]["cold_code"], 4096);
        let back: SizeJson = serde_json::from_str(&text).unwrap();
        assert_eq!(back, report);
    }

    /// 2026-12-27: passing a relative `--elf` path caused `Path::new(&l.elf) == elf`
    /// to fail against the absolute path stored in `layout.json`, silently skipping
    /// paged size reporting. `paths_match` canonicalizes both paths as a fallback.
    #[test]
    fn regress_relative_elf_loads_layout() {
        let abs = std::fs::canonicalize(root().join("budgets.toml")).unwrap();
        let rel = abs.strip_prefix(std::env::current_dir().unwrap()).ok();
        if let Some(rel) = rel {
            assert_ne!(abs.as_path(), rel);
            assert!(paths_match(&abs, rel));
        } else {
            // Fallback when cwd is outside the repo: use a non-normalized path to the same file.
            let non_norm = root().join("xtask/../budgets.toml");
            assert_ne!(abs.as_path(), non_norm.as_path());
            assert!(paths_match(&abs, &non_norm));
        }
    }
}
