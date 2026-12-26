//! The language packs' texts (UI-7): how many are missing, and what fits
//! where nothing scrolls, in English too. (The texts of the screens the
//! golden images show are looked at in `golden.rs`.)

use orpheus_apps::settings::{Choice, GROUPS, Kind, format_choice};
use orpheus_apps::strings::{Lang, Str};
use orpheus_sim::AppSim;
use orpheus_sim::packs::{japanese, russian};
use orpheus_ui::font::FontId;
use orpheus_ui::text::StrBuf;

fn langs() -> [(&'static str, Lang); 3] {
    [("en", Lang::ENGLISH), ("ru", russian()), ("ja", japanese())]
}

/// Texts without a translation, which show in English: decided 2026-12-26
/// (the packs are the simulator's, and nobody has reviewed them). The number
/// goes up when a text is added without one; that is said here.
#[test]
fn missing_translations_are_counted() {
    let missing = |p: &[(Str, &str)]| Str::ALL.iter().filter(|s| !p.iter().any(|(id, _)| id == *s)).count();
    let got = (missing(orpheus_sim::packs::RU), missing(orpheus_sim::packs::JA));
    assert!(
        got.0 <= MISSING.0 && got.1 <= MISSING.1,
        "{got:?} texts of {} are not translated (were {MISSING:?}): add them to sim/src/packs.rs, or raise the number here",
        Str::ALL.len()
    );
}

/// (Russian, Japanese), of 1,282.
const MISSING: (usize, usize) = (575, 612);

/// Regression (2026-12-26): a hint, a dialog's title or a button's label too
/// long for its place ended in "…", and nothing scrolls it.
#[test]
fn regress_hints_titles_and_buttons_were_cut() {
    /// The strip less its margins; a dialog's title; one of two buttons.
    const HINT: i16 = 120;
    const TITLE: i16 = 112;
    const BUTTON: i16 = 50;
    let mut sim = AppSim::new();
    let mut cut = Vec::new();
    for (l, lang) in langs() {
        for id in Str::ALL {
            let name = format!("{id:?}");
            let t = lang.get(*id);
            let room = if name.starts_with("Hint") {
                HINT
            } else if t.ends_with(['?', '？']) {
                TITLE
            } else if name.ends_with("Btn") || matches!(id, Str::Cancel | Str::On | Str::Done | Str::Start) {
                BUTTON
            } else {
                continue;
            };
            let w = sim.text_width(t, FontId::Ui);
            if w > room {
                cut.push(format!("{l} {name} {t:?}: {w} of {room} px"));
            }
        }
    }
    assert!(cut.is_empty(), "{}", cut.join("\n"));
}

/// Regression (2026-12-26): a row keeps 24 bytes of its value; a longer one
/// lost its last letters without a sign ("Не заряжаетс").
#[test]
fn regress_values_lost_their_last_letters() {
    let mut long = Vec::new();
    for (l, lang) in langs() {
        let mut look = |c: &Choice| {
            let mut b = StrBuf::<96>::new();
            format_choice(*c, lang, &mut b);
            if b.as_str().len() > 24 {
                long.push(format!("{l} {:?}", b.as_str()));
            }
        };
        for s in GROUPS.iter().flat_map(|g| g.items) {
            if let Kind::Choice(c) = s.kind {
                c.iter().for_each(&mut look);
            }
        }
        // (Battery › State.)
        for s in [Str::Charging, Str::Charged, Str::NoBattery, Str::ChargerFault, Str::NotCharging] {
            look(&Choice::S(s));
        }
    }
    assert!(long.is_empty(), "{}", long.join("\n"));
}

/// A letter the simulator's CJK font lacks shows as a box.
#[test]
fn the_japanese_texts_have_their_glyphs() {
    let have: std::collections::HashSet<&str> =
        orpheus_sim::fallback::UNIFONT_SUBSET.lines().filter_map(|l| l.split(':').next()).collect();
    let mut missing = std::collections::BTreeSet::new();
    for id in Str::ALL {
        for c in japanese().get(*id).chars().filter(|c| *c >= '\u{2E80}') {
            if !have.contains(format!("{:04X}", u32::from(c)).as_str()) {
                missing.insert(c);
            }
        }
    }
    assert!(missing.is_empty(), "not in sim/assets/unifont-subset.hex: {missing:?}");
}
