//! Key scripts that type on the on-screen keyboard
//! (`orpheus_ui::widgets::text_entry`): for tests and goldens. Each script
//! starts and ends with the cursor on the first key and the letters layer
//! without shift, as a new field has it.

use std::fmt::Write as _;

/// The keys in layout order, 30 per layer; row 4 is the same everywhere.
const LAYERS: [&str; 3] =
    ["abcdefghijklmnopqrstuvwxyz.-_@", "1234567890-_.,:;/\\@#!?'\"()&+=%", "*$<>[]{}|~^`!\"#%&'()+,-./:;=?@"];
const SHIFT: usize = 30;
const SPACE: usize = 32;

/// To `cell`, OK, and back to the first key.
fn press(out: &mut String, cell: usize) {
    let (row, col) = (cell / 10, cell % 10);
    // Across first: only the bottom row has a wide key.
    let _ = write!(out, "next*{col} down*{row} ok up*{row} prev*{col} ");
}

/// Keys that type `text` into an empty or half-filled field.
#[must_use]
pub fn type_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c == ' ' {
            press(&mut out, SPACE);
        } else if c.is_ascii_uppercase() {
            press(&mut out, SHIFT);
            let i = LAYERS[0].find(c.to_ascii_lowercase()).unwrap_or(0);
            press(&mut out, i);
        } else {
            let (l, i) = LAYERS
                .iter()
                .enumerate()
                .find_map(|(l, s)| s.find(c).map(|i| (l, i)))
                .unwrap_or_else(|| panic!("no key for {c:?}"));
            out.push_str(&"menu ".repeat(l));
            press(&mut out, i);
            if l > 0 {
                out.push_str(&"menu ".repeat(3 - l));
            }
        }
    }
    out.replace("next*0 ", "").replace("down*0 ", "").replace("up*0 ", "").replace("prev*0 ", "")
}

/// Keys that type a base32 secret into its field.
#[must_use]
pub fn type_base32(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let i = if c == ' ' {
            SPACE
        } else {
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".find(c).unwrap_or_else(|| panic!("no key for {c:?}"))
        };
        press(&mut out, i);
    }
    out.replace("next*0 ", "").replace("down*0 ", "").replace("up*0 ", "").replace("prev*0 ", "")
}
