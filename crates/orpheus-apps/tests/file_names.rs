//! The on-screen keyboard's file names (OTP-2b) are the ones the file
//! system takes: `orpheus-ui` cannot depend on `orpheus-fs`, so the two
//! rules are compared here.

use orpheus_ui::widgets::text_entry::{file_char_ok, file_name_ok};

#[test]
fn the_keyboard_and_the_file_system_agree() {
    let mut names: Vec<String> =
        ["", ".", "..", "...", " ", "a.", "a ", " a", ".a", "a.b", "ä", "日本", "..a", "a. "]
            .map(String::from)
            .to_vec();
    for c in (0..0x3000).chain(0xFF00..0x1_0100).chain(0x1_F600..0x1_F700).filter_map(char::from_u32) {
        names.extend([format!("{c}"), format!("x{c}"), format!("{c}x"), format!("x{c}x")]);
    }
    for n in names {
        assert_eq!(file_name_ok(&n), orpheus_fs::name_ok(&n), "{n:?}");
    }
    // Every character the keyboard offers and lets through can be in a name.
    for c in (0x20u8..0x7F).map(char::from) {
        assert_eq!(file_char_ok(c), orpheus_fs::name_ok(&format!("x{c}x")), "{c:?}");
    }
}
