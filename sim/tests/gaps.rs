//! Menus, dialogs and messages no golden image opens (UI-7: found by the
//! coverage of orpheus-apps, 2026-12-26).

use orpheus_apps::settings::id;
use orpheus_apps::strings::{Lang, Str};
use orpheus_sim::AppSim;
use orpheus_sim::packs::{japanese, russian};
use orpheus_ui::font::FontId;

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
    s
}

fn langs() -> [(&'static str, Lang); 3] {
    [("en", Lang::ENGLISH), ("ru", russian()), ("ja", japanese())]
}

/// Every choice of Radio › Menu › Tape settings… sets its own setting.
#[test]
fn the_tapes_menu_sets_what_it_says() {
    // (rows down in the sheet, choices down, setting, value)
    for (row, down, sid, want) in [
        (0, 2, id::TAPE_FORMAT, 2),
        (1, 2, id::TAPE_QUALITY, 2),
        (3, 1, id::TAPE_KEEP, 1),
        (5, 3, id::TAPE_LENGTH, 3),
        (6, 1, id::TAPE_BUFFER, 5),
        (7, 2, id::TAPE_SPLIT, 2),
    ] {
        let zero = format!("set:0x{:04X}={}", sid.0, if sid == id::TAPE_BUFFER { 2 } else { 0 });
        let mut s = sim(&format!(
            "set:0x0705=0 set:tapestation=on set:radio=101900 {zero} goto:Radio wait:300 menu down*4 ok wait:300"
        ));
        s.run_script(&format!("{} ok wait:300", "down ".repeat(row))).unwrap();
        s.run_script(&format!("{} ok wait:300", "down ".repeat(down))).unwrap();
        assert_eq!(setting(&s, sid), want, "row {row}");
    }
}

fn setting(s: &AppSim, sid: orpheus_apps::settings::SettingId) -> i16 {
    orpheus_apps::services::SettingsService::setting(&s.sys, sid)
}

/// Regression (2026-12-26): "Clear caches?" lost the last line of its text
/// (also "Original firmware?" in Russian). Texts that are wrapped and do not
/// scroll have room for their last line, in every language: a dialog's three
/// lines, and the messages under a title.
#[test]
fn regress_wrapped_texts_lost_their_last_line() {
    let mut s = AppSim::new();
    let mut cut = Vec::new();
    for (l, lang) in langs() {
        for id in Str::ALL {
            let name = format!("{id:?}");
            // Screens that lay these out themselves have golden images.
            let own = matches!(id, Str::CardNoticeText | Str::AuthNoAccountsAction);
            let (w, most) = if own || name.starts_with("Help") {
                continue;
            } else if name.ends_with("Text") || name.ends_with("Warning") {
                (112, 3)
            } else if name.ends_with("Action") {
                (116, 4)
            } else if matches!(
                id,
                Str::DriveFragmented
                    | Str::DriveTooSmall
                    | Str::DriveTooLarge
                    | Str::DriveIncomplete
                    | Str::DriveCardError
                    | Str::DriveNotFound
                    | Str::DriveNotAllowed
            ) {
                (120, 4)
            } else if matches!(
                id,
                Str::UpdDamaged
                    | Str::UpdWrongPlayer
                    | Str::UpdBattery
                    | Str::UpdCard
                    | Str::UpdWrite
                    | Str::UpdBusy
                    | Str::BooksNoneCard
                    | Str::BooksNoneFolder
            ) {
                (112, 4)
            } else {
                continue;
            };
            let t = lang.get(*id);
            // (Japanese lines are taller.)
            let most = if t.chars().any(|c| c >= '\u{2E80}') { most.min(3) } else { most };
            let n = s.wrapped_lines(t, FontId::Ui, w);
            if n > most {
                cut.push(format!("{l} {name} {t:?}: {n} lines of {most}"));
            }
        }
    }
    assert!(cut.is_empty(), "{}", cut.join("\n"));
}
