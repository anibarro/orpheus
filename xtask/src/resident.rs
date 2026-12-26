//! `xtask check-resident` (docs/plan/07-tooling-testing.md §4.3): prove on
//! the *final* link that nothing reachable from the hard roots lies in a
//! page.
//!
//! Method: the reference graph of the final ELF (`linkgraph`: input
//! sections of the final map as nodes, `--emit-relocs` relocations decoded
//! from the linked bytes as edges: calls, tail calls, branches, literal
//! words, `MOVW`/`MOVT` address pairs, data pointers). Relocations rather
//! than a linear disassembly: they mark exactly the places that refer to
//! another section, so literal pools and jump tables cannot be mistaken
//! for instructions, and no instruction decoder beyond the branch and
//! immediate encodings is needed. What relocations cannot show are
//! indirect branches; the walk lists every `blx rN`/`bx rN`/`ldr pc` it
//! finds (Thumb sweep guided by the `$t`/`$d` mapping symbols) so their
//! targets can be named as roots in `resident.toml`.
//!
//! Roots are those of `resident.toml` (`@vectors` = every vector-table
//! entry except `vector_skip`, plus symbol patterns), resolved on the final
//! link. The walk follows every edge, through RAM data too (a static holding
//! a function pointer). It fails with the chain `root -> ... -> offender`
//! for every reachable node in a page window.

use std::path::Path;

use anyhow::{Result, bail};

use crate::args::Args;
use crate::linkgraph::{Graph, Kind};
use crate::linkmap;
use crate::pagelink::{Layout, SRAM0, artefacts, resolve_roots};
use crate::rules::{self, Border, Cluster, Listed, Rules};
use crate::util::{log, root};

pub struct Report {
    pub roots: usize,
    pub reached: usize,
    /// Chains `root -> ... -> offender`.
    pub violations: Vec<Vec<String>>,
    /// `(function, address, instruction)`.
    pub indirect: Vec<(String, u32, String)>,
    /// Reachable panic entry points.
    pub panics: Vec<String>,
    pub unresolved: usize,
    /// Patterns of `resident.toml` that match nothing.
    pub stale: Vec<Listed>,
    /// Crossings of the border ([`border`]).
    pub crossings: Vec<Crossing>,
    /// Functions in the border's set.
    pub inside: usize,
    /// Patterns of `hot.toml` that match nothing ([`rules::stale_hot`]).
    pub stale_hot: Vec<String>,
}

/// A call over the border of the resident set that nothing allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crossing {
    /// Out of the set: the callee is the paged one; else the caller is.
    pub out: bool,
    pub from: String,
    pub to: String,
    /// Bytes of the paged function.
    pub bytes: u32,
}

/// The patterns that nothing in the image matches and that do not say so
/// with a leading `?`: a function was renamed, inlined or removed, and what
/// the pattern kept resident (or out of the code window) may not be any
/// more. The lists above the `[bin.…]` tables are for every image and are
/// checked on the shipped one only.
fn stale(g: &Graph, rules: &Rules, bin: &str) -> Vec<Listed> {
    let own = format!("bin.{bin}.");
    rules
        .listed
        .iter()
        .filter(|l| bin == "firmware" || l.list.starts_with(&own))
        .filter(|l| !rules::optional_pattern(&l.pattern).0 && !g.nodes.iter().any(|s| l.matches(s)))
        .cloned()
        .collect()
}

/// The calls over the border of the set `b.of` (the per-block audio code
/// that is resident): out of it into paged code, and from paged code into
/// it. The paged side must be in a `hot.toml` cluster (its place is
/// thought about) or named in `b.calls` / `b.callers`; the panic paths are
/// left out. So a piece split off a resident function under a name no
/// pattern has is found at the call to it (2026-12-24: 5,916 B of the DSP
/// chain's per-sample stages were paged, and every check passed because
/// `run` and `process*` still matched), and a renamed entry at the calls
/// it makes into the rest. Returns the crossings and the size of the set.
///
/// Not seen: a function inlined into a paged one, calls through a pointer
/// that is not taken in the caller, and a paged function called only from
/// a cluster (`xtask stack --check` counts those for clusters with `from`).
pub fn border(g: &Graph, b: &Border, hot: &[Cluster]) -> (Vec<Crossing>, usize) {
    let name = |n: usize, pats: &[String]| {
        g.nodes[n].symbols.iter().any(|s| {
            let d = crate::linkgraph::demangle(&s.name);
            pats.iter().any(|p| rules::symbol_matches(p, &d))
        })
    };
    let cold: Vec<String> = crate::hot::COLD.iter().map(|p| (*p).to_string()).collect();
    let code = |n: usize| g.kinds[n] == Kind::Code;
    let paged = |n: usize| code(n) && orpheus_pager::Page::of(g.nodes[n].addr).is_some();
    let placed = |n: usize| hot.iter().any(|c| c.rank(&g.nodes[n]).is_some());
    let set: Vec<bool> = (0..g.nodes.len()).map(|n| code(n) && !paged(n) && name(n, &b.of)).collect();
    let mut found = Vec::new();
    for n in 0..g.nodes.len() {
        let mut add = |out: bool, t: usize, far: usize| {
            found.push(Crossing { out, from: g.label(n), to: g.label(t), bytes: g.nodes[far].size });
        };
        if set[n] {
            for &t in &g.edges[n] {
                if paged(t) && !placed(t) && !name(t, &b.calls) && !name(t, &cold) {
                    add(true, t, t);
                }
            }
        } else if paged(n)
            && let Some(&t) = g.edges[n].iter().find(|&&t| set[t])
            && !placed(n)
            && !name(n, &b.callers)
        {
            add(false, t, n);
        }
    }
    (found, set.iter().filter(|&&x| x).count())
}

/// The roots that match no symbol (each one is an error).
fn unmatched_roots(roots: &[(String, Vec<usize>)]) -> Vec<&str> {
    roots.iter().filter(|(_, v)| v.is_empty()).map(|(p, _)| p.as_str()).collect()
}

pub fn check(elf: &Path, map: &Path, bin: &str) -> Result<Report> {
    let m = linkmap::parse(&std::fs::read_to_string(map)?)?;
    let g = Graph::load(elf, m)?;
    let rules = Rules::load(&root().join("resident.toml"), bin)?;
    let roots = resolve_roots(&g, &rules);
    let root_nodes: Vec<usize> = roots.iter().flat_map(|(_, v)| v.iter().copied()).collect();
    // A root that matches nothing proves nothing: an inlined root's callees
    // go unchecked (2026-11-25: `log::init` was inlined into `main` and
    // called paged code before the pager started; every start faulted and
    // stage 2 fell back to the other slot).
    let unmatched = unmatched_roots(&roots);
    if !unmatched.is_empty() {
        bail!(
            "root(s) {} match nothing in {} (inlined? mark them #[inline(never)])",
            unmatched.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", "),
            elf.display()
        );
    }
    let parent = g.walk(&root_nodes);
    let mut r = Report {
        roots: root_nodes.len(),
        reached: parent.iter().filter(|p| p.is_some()).count(),
        violations: Vec::new(),
        indirect: Vec::new(),
        panics: Vec::new(),
        unresolved: g.unresolved.len(),
        stale: stale(&g, &rules, bin),
        crossings: Vec::new(),
        inside: 0,
        stale_hot: rules::stale_hot(&g, &rules::load_hot(&root().join("hot.toml"), bin)?),
    };
    if let Some(b) = &rules.border {
        let hot = rules::load_hot(&root().join("hot.toml"), bin)?;
        (r.crossings, r.inside) = border(&g, b, &hot);
        if r.inside == 0 {
            bail!("resident.toml bin.{bin}.border.of selects no resident function");
        }
    }
    for n in 0..g.nodes.len() {
        if parent[n].is_none() {
            continue;
        }
        let s = &g.nodes[n];
        if orpheus_pager::Page::of(s.addr).is_some() || orpheus_pager::Page::of(s.addr + s.size - 1).is_some()
        {
            let mut chain = g.chain(&parent, n);
            if let Some(last) = chain.last_mut() {
                *last = format!("{last} [{} at {:#x}]", s.out, s.addr);
            }
            r.violations.push(chain);
        }
        let label = g.label(n);
        if label.starts_with("core::panicking::") {
            r.panics.push(label.clone());
        }
        if g.kinds[n] == Kind::Code && SRAM0.contains(&s.addr) {
            for (a, d) in g.indirect_branches(n) {
                r.indirect.push((label.clone(), a, d));
            }
        }
    }
    Ok(r)
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let bin = args.value("bin").unwrap_or_else(|| "firmware".into());
    let a = artefacts(&bin);
    let explicit = args.value("elf");
    if explicit.is_none() {
        crate::buildstate::require(&bin)?;
    }
    let elf = explicit.map_or(a.elf, Into::into);
    let map = args.value("map").map_or(a.map, Into::into);
    if !elf.exists() || !map.exists() {
        bail!("{} / {} missing; run `cargo xtask build` (or pagelink) first", elf.display(), map.display());
    }
    if let Ok(l) = Layout::load(&a.layout) {
        log(&format!("{bin}: {} code + {} rodata pages (layout.json)", l.pages.code, l.pages.rodata));
    }
    let r = check(&elf, &map, &bin)?;
    print(&r);
    if r.roots == 0 {
        // The placeholder firmware has no vector table yet.
        return Ok("no root resolves in this image (no vector table?): nothing to check".into());
    }
    let mut wrong = Vec::new();
    if !r.violations.is_empty() {
        wrong.push(format!("{} paged sections reachable from the roots", r.violations.len()));
    }
    if !r.stale.is_empty() {
        wrong.push(format!(
            "{} pattern(s) of resident.toml match nothing (renamed? inlined? else delete them, or write `?` before one a build may lack, with the reason)",
            r.stale.len()
        ));
    }
    if !r.crossings.is_empty() {
        wrong.push(format!(
            "{} call(s) over the border of the resident per-block code (make the paged side resident, put it in a hot.toml cluster, or name it in [bin.{bin}.border] with the reason)",
            r.crossings.len()
        ));
    }
    if !r.stale_hot.is_empty() {
        wrong.push(format!(
            "{} pattern(s) of hot.toml match nothing or name an anonymous constant (as above; constants: `constants_of`)",
            r.stale_hot.len()
        ));
    }
    if wrong.is_empty() {
        Ok(format!(
            "ok, {} sections reachable from {} roots, none paged; {} indirect branches listed; {} per-block functions resident, their border as listed",
            r.reached,
            r.roots,
            r.indirect.len(),
            r.inside
        ))
    } else {
        bail!("{}", wrong.join("; "))
    }
}

pub fn print(r: &Report) {
    for v in &r.violations {
        log(&format!("  PAGED: {}", v.join(" -> ")));
    }
    for p in &r.stale_hot {
        log(&format!("  MATCHES NOTHING: hot.toml {p}"));
    }
    for l in &r.stale {
        log(&format!("  MATCHES NOTHING: `{}` in {}", l.pattern, l.list));
    }
    for c in &r.crossings {
        let way =
            if c.out { "resident per-block code calls paged" } else { "paged code calls per-block code" };
        log(&format!("  BORDER: {way}: {} -> {} ({} B paged)", c.from, c.to, c.bytes));
    }
    if !r.indirect.is_empty() {
        log("  indirect branches reachable from the roots (their targets must be roots):");
        for (f, a, d) in &r.indirect {
            log(&format!("    {a:#010x}  {d:<18} in {f}"));
        }
    }
    if !r.panics.is_empty() {
        log(&format!("  panic paths reachable: {}", r.panics.join(", ")));
    }
    if r.unresolved > 0 {
        log(&format!("  {} relocations not decoded", r.unresolved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Functions (name, address, bytes) and the calls between them.
    fn image(f: &[(&str, u32, u32)], calls: &[(usize, usize)]) -> Graph {
        let nodes = f.iter().map(|&(name, addr, size)| crate::linkmap::InputSection {
            out: ".text".into(),
            file: "a.o".into(),
            name: format!(".text.{name}"),
            addr,
            size,
            align: 2,
            symbols: vec![crate::linkmap::MapSymbol { addr: addr | 1, size, name: name.into() }],
        });
        Graph::from_parts(nodes.collect(), calls)
    }

    const RULES: &str = r#"
        roots = []
        [bin.firmware.resident]
        symbols = ["dsp::chain::*process*", "dsp::chain::*run*", "dsp::eq::*process*"]
        [bin.firmware.border]
        of = ["dsp::*"]
        calls = ["dsp::chain::refresh"]
        callers = ["fw::seek"]
    "#;

    /// Regression (2026-12-24, AU-6): the DSP chain's per-sample stages were
    /// moved out of `Chain::run` into a function of another name. The
    /// patterns of `resident.toml` still matched `run` and `process`, so
    /// nothing noticed that the 5,916 B of the stages were paged.
    #[test]
    fn regress_stages_split_off_the_resident_chain_were_paged() {
        const RAM: u32 = 0x10_0000;
        const PAGED: u32 = 0x20_0000;
        let r = Rules::parse(RULES, "firmware").unwrap();
        let b = r.border.as_ref().unwrap();
        let hot = rules::parse_hot("[[cluster]]\nname = \"play\"\nsymbols = [\"fw::play\"]\n").unwrap();
        let split = |stages: u32| {
            image(
                &[
                    ("fw::play", PAGED, 100),
                    ("dsp::chain::process", RAM, 300),
                    ("dsp::chain::run", RAM + 0x1000, 200),
                    ("dsp::chain::stages", stages, 5916),
                    ("dsp::chain::refresh", PAGED + 0x4000, 600),
                    ("dsp::eq::process", RAM + 0x5000, 900),
                    ("fw::seek", PAGED + 0x5000, 80),
                    ("core::panicking::panic_fmt", PAGED + 0x6000, 40),
                ],
                &[(0, 1), (1, 2), (1, 4), (1, 7), (2, 3), (3, 5), (6, 1)],
            )
        };
        // Resident by name: the callers are in a cluster or listed.
        assert_eq!(border(&split(RAM + 0x2000), b, &hot), (vec![], 4));
        // Paged: every pattern matches, but the calls to and from it cross.
        let g = split(PAGED + 0x2000);
        assert!(stale(&g, &r, "firmware").is_empty());
        let cross =
            |out, from: &str, to: &str| Crossing { out, from: from.into(), to: to.into(), bytes: 5916 };
        assert_eq!(
            border(&g, b, &hot).0,
            vec![
                cross(true, "dsp::chain::run", "dsp::chain::stages"),
                cross(false, "dsp::chain::stages", "dsp::eq::process"),
            ]
        );
        // In a cluster its place is thought about: no error.
        let hot = rules::parse_hot(
            "[[cluster]]\nname = \"play\"\nsymbols = [\"fw::play\", \"dsp::chain::stages\"]\n",
        );
        assert!(border(&g, b, &hot.unwrap()).0.is_empty());
    }

    /// Regression (2026-12-25): 44 patterns of `resident.toml` matched
    /// nothing in the image and only roots were checked. A pattern that
    /// matches nothing is an error in every list, unless it starts with `?`.
    #[test]
    fn regress_patterns_that_match_nothing_were_not_reported() {
        let g = image(&[("dsp::chain::process", 0x10_0000, 300)], &[]);
        let r = Rules::parse(
            r#"
            roots = []
            [resident]
            symbols = ["?hal::cs::*", "hal::time::*"]
            sections = [".text.dsp*", ".rodata.resident.*"]
            files = ["a.o", "?b.o"]
            [bin.firmware.cold]
            symbols = ["fw::settings"]
            exclude = ["dsp::*", "dsp::fade::*"]
            [bin.firmware.border]
            of = ["dsp::*"]
            calls = ["dsp::design"]
            "#,
            "firmware",
        )
        .unwrap();
        let named =
            |bin| stale(&g, &r, bin).iter().map(|l| format!("{} {}", l.list, l.pattern)).collect::<Vec<_>>();
        assert_eq!(
            named("firmware"),
            [
                "resident.symbols hal::time::*",
                "resident.sections .rodata.resident.*",
                "bin.firmware.cold.symbols fw::settings",
                "bin.firmware.cold.exclude dsp::fade::*",
                "bin.firmware.border.calls dsp::design",
            ]
        );
        // The mark is not part of the pattern where it is used.
        assert_eq!(r.resident.symbols[0], "hal::cs::*");
        // The lists for every image are not checked on the small ones.
        assert!(named("bringup-pagetoy").is_empty());
    }

    /// Regression (2026-12-25, merge of AU-6 and M16): the DAC's half
    /// interrupt clears the half of the PCM ring that was played (AU-6). The
    /// USB sound card runs a shorter ring at the same place and channel, and
    /// the interrupt, left on, would have wiped all of it every 10 ms,
    /// played or not. Whoever starts the DAC's channel outside
    /// `audio.rs` takes the interrupt off first and gives it back
    /// (`audio::dac_irq`). The controller itself: `UAC-2-device.md`.
    #[test]
    fn regress_dac_interrupt_wiped_the_sound_cards_ring() {
        let src = root().join("fw/firmware/src");
        let mut rings = 0;
        for f in std::fs::read_dir(&src).unwrap().map(|e| e.unwrap().path()) {
            if f.extension().is_none_or(|e| e != "rs") || f.ends_with("audio.rs") {
                continue;
            }
            let t = std::fs::read_to_string(&f).unwrap();
            let Some(at) = t.find("steal(DAC_CH)") else { continue };
            let Some(start) = t[at..].find("ch.start(") else { continue };
            rings += 1;
            assert!(t[at..at + start].contains("ch.disable_irq();"), "{}", f.display());
            assert!(t[at + start..].contains("crate::audio::dac_irq();"), "{}", f.display());
        }
        assert_eq!(rings, 1, "the sound card's");
    }

    /// Regression (2026-12-25, found by reading, before it ran): when the USB
    /// sound card ended, the card task dropped the requests' future wherever
    /// it was: a file half read, a job's state half written, and with
    /// Books beside the sound card a shelf locked for good. Now only the
    /// requests can end the pair: the converters' future never returns, and
    /// the memory's end waits for the requests. (Firmware code: its source.)
    #[test]
    fn regress_the_sound_cards_end_cut_a_request_off() {
        let t = std::fs::read_to_string(root().join("fw/firmware/src/uac.rs")).unwrap();
        assert!(t.contains("async fn converters(b: *mut Block) -> ! {"));
        let at = t.find("select(Apart(converters(block)), async {").expect("the pair");
        let body = &t[at..at + t[at..].find("})").unwrap()];
        assert!(body.contains("requests(vol, srv, spare).await;"), "{body}");
        assert_eq!(t.matches("requests(vol, srv, spare)").count(), 1);
    }

    /// Regression (2026-12-25, found by reading, before it ran): the USB
    /// interrupt was below the card task's executor, which spins on the card
    /// for up to 8 ms: the sound card's packets, one each millisecond, would
    /// have been lost at every card access. With a packet handler bound the
    /// interrupt has the level of the audio DMA; the handler is bound before
    /// the driver is made, which installs the interrupt. (That packets do
    /// arrive: `UAC-2-device.md` step 17.)
    #[test]
    fn regress_the_card_task_held_the_packets_off() {
        let read = |f: &str| std::fs::read_to_string(root().join(f)).unwrap();
        let iso = read("fw/atj2157-hal/src/usb/iso.rs");
        assert!(iso.contains("pub const LEVEL: Level = Level::Deadline;"));
        assert!(read("fw/atj2157-hal/src/usb.rs").contains("interrupt::install(irq::USB, level(), on_irq);"));
        let dev = read("fw/firmware/src/usbdev.rs");
        let run = &dev[dev.find("async fn run_uac()").expect("the personality")..];
        let bound = run.find("iso::set_handler(").or_else(|| run.find(".start(")).expect("a handler");
        assert!(bound < run.find("builder_in(").unwrap(), "bound after the driver");
    }

    /// Every optional pattern of the real file says why it is one: beside
    /// it or in the comment above.
    #[test]
    fn optional_patterns_have_a_reason() {
        for file in ["resident.toml", "hot.toml"] {
            let t = std::fs::read_to_string(root().join(file)).unwrap();
            // A comment holds for the patterns up to the next that is not
            // optional.
            let mut reason = false;
            for l in t.lines().map(str::trim) {
                let optional = l.starts_with("\"?");
                assert!(!optional || l.contains("\", # ") || reason, "{file}: {l} has no reason");
                reason = l.starts_with('#') || (reason && optional && file == "hot.toml");
            }
        }
        Rules::load(&root().join("resident.toml"), "firmware").unwrap();
    }

    /// Regression (2026-11-25): `atj2157_hal::log::init` was inlined into
    /// `main`, its root matched nothing, `check-resident` only warned, and
    /// the firmware called paged `log::line` before the pager started — a
    /// fault at every start, caught only by stage 2's slot fallback. An
    /// unmatched root must be reported.
    #[test]
    fn regress_unmatched_resident_root_is_an_error() {
        let roots = vec![
            ("atj2157_hal::log::init".to_string(), vec![]),
            ("firmware::start_pager".to_string(), vec![3]),
        ];
        assert_eq!(unmatched_roots(&roots), vec!["atj2157_hal::log::init"]);
        assert!(unmatched_roots(&roots[1..]).is_empty());
    }

    /// Regression (2026-12-26, REC-FIX): alarms were silent beside the
    /// Recorder and the tape, which keep the card task. Each of their starts
    /// in the card task goes through `alarm::beside` (it also ends speech
    /// that sounds alone, whose ring nobody would stop).
    #[test]
    fn regress_alarm_beside_every_mode() {
        let t = std::fs::read_to_string(root().join("fw/firmware/src/audio.rs")).unwrap();
        let starts: Vec<usize> = ["crate::rec::run(", "crate::tape::run_in_arena("]
            .iter()
            .flat_map(|f| t.match_indices(f).map(|(i, _)| i))
            .collect();
        assert!(starts.len() >= 2, "{starts:?}");
        for i in starts {
            let next = t[i..].lines().nth(1).unwrap_or("");
            assert!(next.contains("alarm::beside("), "started without the alert beside it: {next}");
        }
    }
}
