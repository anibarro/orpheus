//! Every short timer wait in the firmware says what it waits for (RAM-1;
//! docs/plan/02-architecture.md §3.2 item 7).
//!
//! The RT executor preempts thread mode. If it polls with a short timer for
//! something thread mode has to do, its wake-ups can evict the very code
//! line thread mode runs from, and neither gets further. Whether that
//! happens depends on the addresses of one build, and which executor a
//! future runs on is not in the ELF file, so no check of the image finds it.
//! This one is of the source: a wait below [`SHORT_MS`] (or of a computed
//! length) needs a comment `WAITS: <kind>` on its line or up to [`REACH`]
//! lines above it, one of [`KINDS`]. There is no kind for "the RT executor
//! waits for thread mode": that is a signal, not a timer.

const SHORT_MS: u64 = 10;
const REACH: usize = 4;

/// The kinds and what each claims.
const KINDS: [&str; 4] = [
    // For a peripheral, which goes on whatever the CPU does.
    "hardware",
    // For nobody: gives the CPU away between two pieces of work.
    "rest",
    // Thread mode for the RT executor or an interrupt, which preempt it.
    "from thread for rt",
    // For a task of the same executor: they take turns.
    "same executor",
];

/// The short waits of a source text without a valid `WAITS:` (line, why).
fn undeclared(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut bad = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let code = l.split("//").next().unwrap_or("");
        let short = code.contains("Timer::after_micros(")
            || code.contains("Timer::after(")
            || code.split("Timer::after_millis(").skip(1).any(|a| {
                let n: String = a.chars().take_while(|c| c.is_ascii_digit() || *c == '_').collect();
                n.replace('_', "").parse().is_ok_and(|n: u64| n < SHORT_MS)
            });
        if !short {
            continue;
        }
        let said = lines[i.saturating_sub(REACH)..=i].iter().rev().find_map(|l| l.split_once("// WAITS: "));
        match said {
            None => bad.push((i + 1, "a short wait without `// WAITS: <kind>`".into())),
            Some((_, k)) if !KINDS.iter().any(|kind| k.trim_start().starts_with(kind)) => {
                bad.push((i + 1, format!("`WAITS: {k}` is none of {KINDS:?}")));
            }
            Some(_) => {}
        }
    }
    bad
}

#[test]
fn what_counts() {
    let n = |s: &str| undeclared(s).len();
    assert_eq!(n("Timer::after_micros(500).await;"), 1);
    assert_eq!(n("Timer::after_millis(2).await;"), 1);
    assert_eq!(n("Timer::after(took).await;"), 1);
    assert_eq!(n("Timer::after_millis(10).await;\nTimer::after_millis(1_000).await;"), 0);
    assert_eq!(n("Timer::after_millis(wait).await; // Timer::after_micros(5)"), 0);
    assert_eq!(n("// WAITS: hardware (the card)\nTimer::after_micros(50).await;"), 0);
    assert_eq!(n("// WAITS: thread mode\nTimer::after_micros(50).await;"), 1);
    assert_eq!(n("// WAITS: rest\n\n\n\n\nTimer::after_micros(50).await;"), 1);
}

/// RAM-1, 2026-12-25: `end_staging` polled every 500 us on the RT executor
/// for the USB task and starved it (the watchdog reset the player). A new
/// wait of that kind has to be declared, and has no valid declaration.
#[test]
fn regress_rt_polled_for_thread_mode() {
    let mut found = Vec::new();
    for dir in ["fw/firmware/src", "fw/atj2157-hal/src", "fw/yoton-bsp/src"] {
        walk(&crate::util::root().join(dir), &mut found);
    }
    assert!(found.is_empty(), "02 §3.2 item 7:\n{}", found.join("\n"));
}

/// AU-12b, 2026-12-25: with the feature `playlists` the idle and the paused
/// loop ran a job's pieces one after the other; each spins on the card on
/// the RT executor, so a big folder put into a list (minutes) kept the
/// screen, USB and the watchdog's feeding from running. Found by reading.
/// Such a loop goes through `audio::job_piece`, which rests.
#[test]
fn regress_a_long_job_leaves_thread_mode_its_turns() {
    let unpaced = |text: &str| {
        let l: Vec<&str> = text.lines().collect();
        let head = |s: &&str| s.contains(".has_job()") && (s.contains("while ") || s.contains("if "));
        l.windows(4).filter(|w| head(&w[0]) && w[1..].iter().any(|s| s.contains("srv.step("))).count()
    };
    assert_eq!(unpaced("while srv.has_job() {\n    srv.step(vol, m).await;\n}\n\n"), 1);
    for f in ["audio.rs", "audio/synth.rs", "uac.rs", "rec.rs", "tape.rs", "jack.rs"] {
        let p = crate::util::root().join("fw/firmware/src").join(f);
        assert_eq!(unpaced(&std::fs::read_to_string(&p).unwrap()), 0, "{f}");
    }
}

/// AU-14b, 2026-12-25: thumbnails were made one after the other without a
/// rest around their card work, and one that took seconds held up an alert,
/// speech and a book read aloud. Found by reading; the feature `photos` was
/// off in the firmware.
#[test]
fn regress_thumbnails_rest_and_give_way() {
    let src = |f: &str| std::fs::read_to_string(crate::util::root().join("fw/firmware/src").join(f)).unwrap();
    let (_, after) =
        src("audio.rs").split_once("photos::build(").map(|(a, b)| (a.len(), b.to_owned())).unwrap();
    let pass = after.split("continue;").next().unwrap();
    assert!(pass.contains("rest().await"), "the idle loop's pass after a thumbnail");
    let photos = src("photos.rs");
    let body = |name: &str| {
        let at = photos.find(name).unwrap_or_else(|| panic!("no {name}"));
        photos[at..].split("\n}\n").next().unwrap().to_owned()
    };
    for f in ["fn thumbs(", "fn build(", "fn set_turns(", "fn keep(", "fn wallpaper("] {
        assert!(body(f).contains("audio::rest().await"), "{f}");
    }
    for what in ["work_waiting()", "ALERT", "speaking()", "wants_idle()"] {
        assert!(body("fn waiting()").contains(what), "{what}");
    }
}

fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            walk(&p, found);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            found.extend(undeclared(&text).iter().map(|(l, why)| format!("{}:{l}: {why}", p.display())));
        }
    }
}

/// The files of `fw/firmware/src` whose code runs in thread mode (or is
/// for measurements only): their loops keep nobody waiting.
const THREAD: [&str; 6] = ["usbdev.rs", "speech.rs", "ui.rs", "main.rs", "bench.rs", "meas.rs"];
/// TAPE-2 rewrites its loop with the same helper; take this out with it.
const LATER: [&str; 1] = ["tape.rs"];
/// What a card session, a decoder's or an installer's step looks like: it
/// runs to its end without giving the CPU to anybody. (A plain
/// `vol.read(…).await` is none: the card rests before each transfer.)
const STEPS: [&str; 12] = [
    "poll_fn(",
    "with_io(",
    "with_lib(",
    "with_index(",
    "spin(",
    "_step(",
    "step_once(",
    "step_as(",
    "name_now(",
    "dec.step(",
    "reader.step(",
    "run_steps(",
];
const RESTS: [&str; 5] = ["rest().await", "rest_or_work().await", "job_piece(", "turn(", "piece_left()"];

/// The loops of a source text with such a step and without a rest (line).
fn unrested(text: &str) -> Vec<usize> {
    let code = |l: &str| l.split("//").next().unwrap_or("").to_owned();
    let lines: Vec<&str> = text.lines().collect();
    let mut bad = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let c = code(l);
        let t = c.trim_start();
        let t = t.strip_prefix("let ").and_then(|x| x.split_once("= ")).map_or(t, |x| x.1);
        let t = if t.starts_with('\'') { t.split_once(": ").map_or(t, |x| x.1) } else { t };
        if !(t.starts_with("loop {") || t.starts_with("while ") || t.starts_with("for ")) {
            continue;
        }
        // Formatted by rustfmt: the loop ends at the brace of its indent.
        let indent = c.len() - c.trim_start().len();
        let body: Vec<String> = lines[i..]
            .iter()
            .enumerate()
            .take_while(|(k, l)| *k == 0 || l.trim().is_empty() || !closes(l, indent))
            .map(|(_, l)| code(l))
            .collect();
        let has = |what: &[&str]| body.iter().any(|l| what.iter().any(|w| l.contains(w)));
        let said = lines[i.saturating_sub(REACH)..=i].iter().any(|l| l.contains("// RESTS: "));
        if has(&STEPS) && !has(&RESTS) && !said {
            bad.push(i + 1);
        }
    }
    bad
}

fn closes(l: &str, indent: usize) -> bool {
    l.len() - l.trim_start().len() == indent
        && l.trim_start().starts_with('}')
        && !l.trim_end().ends_with('{')
}

#[test]
fn what_an_unrested_loop_is() {
    let n = |s: &str| unrested(s).len();
    assert_eq!(n("loop {\n    with_io(vol, m, |io| f(io)).await;\n}\n"), 1);
    assert_eq!(n("loop {\n    with_io(vol, m, |io| f(io)).await;\n    rest().await;\n}\n"), 0);
    assert_eq!(n("loop {\n    with_io(vol, m, |io| f(io)).await;\n}\nrest().await;\n"), 1);
    assert_eq!(n("let r = 'a: loop {\n    a.write_step(b);\n};\n"), 1);
    assert_eq!(n("while x\n    && y\n{\n    a.write_step(b);\n}\n"), 1);
    assert_eq!(n("// RESTS: the caller\nwhile n < 3 {\n    spin(cx, f());\n}\n"), 0);
    assert_eq!(n("for x in y {\n    vol.read(f, x).await;\n}\n"), 0);
}

/// Bug (2026-12-30, on the player): three watchdog resets in a week had one
/// cause, a loop of the card task that gave thread mode no turn (stereo
/// FLAC from the radio, a long delete, a picture of 9 MB; then a tape's
/// long song). Every loop with a card session or a decoder's step calls the
/// one helper (`audio::rest`), or says above it who rests: `// RESTS: `.
#[test]
fn regress_a_loop_of_card_work_without_a_rest() {
    let mut found = Vec::new();
    let mut dirs = vec![crate::util::root().join("fw/firmware/src")];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_str().unwrap().to_owned();
            if p.is_dir() {
                dirs.push(p);
            } else if !THREAD.contains(&name.as_str()) && !LATER.contains(&name.as_str()) {
                let text = std::fs::read_to_string(&p).unwrap();
                found.extend(unrested(&text).iter().map(|l| format!("{}:{l}", p.display())));
            }
        }
    }
    assert!(found.is_empty(), "loops without `audio::rest()` (02 §3.2 item 7):\n{}", found.join("\n"));
}
