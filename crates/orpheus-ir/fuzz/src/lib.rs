//! Fuzz-target body of `orpheus-ir` (VER-4), shared by the cargo-fuzz
//! target in `fuzz_targets/` (nightly) and the stable replay of the
//! committed corpus (`tests/fuzz_corpus.rs`, every `cargo test`).
//!
//! * [`ir_file`] — a remote file from the card in any format (the first
//!   byte's lowest bit: its name ends in `.csv`). Oracles: no panic; every
//!   button kept has a name that can be shown and a code that encodes to a
//!   signal with light in it, starting with a mark, of even parts; its
//!   favourites line reads back to the same signal; taking a line out
//!   leaves the others.

#![forbid(unsafe_code)]

use orpheus_ir::remote::{MAX_NAME, MAX_TEXT, encode};
use orpheus_ir::{Deck, Kind, Remote, Signal};

pub fn ir_file(data: &[u8]) {
    let Some((&first, text)) = data.split_first() else { return };
    if text.len() > MAX_TEXT {
        let mut r = Remote::new();
        assert!(r.parse(text, false, &mut Signal::new()).is_err());
        return;
    }
    let mut d = Box::new(Deck::new());
    d.buffer()[..text.len()].copy_from_slice(text);
    let ok = d.open(text.len(), first & 1 == 1).is_ok();
    let n = d.remote().buttons().len();
    assert_eq!(ok, n > 0);
    let (mut s, mut back) = (Signal::new(), Signal::new());
    let mut favourites = Vec::new();
    let mut kept = 0;
    for i in 0..n as u8 {
        let b = d.button(i).unwrap();
        let name = d.name(i);
        assert!(!name.is_empty() && name.len() <= MAX_NAME);
        if matches!(b.kind, Kind::Macro(_)) {
            continue;
        }
        encode(d.text(), b.kind, false, &mut s).expect("a button kept can be sent");
        assert!(s.has_mark());
        assert!(s.once().len() % 2 == 0 && s.repeat().len() % 2 == 0);
        let Some(line) = d.favourite(i, "x").map(<[u8]>::to_vec) else {
            assert!(text.len() > MAX_TEXT - 5000, "a favourite of any code, if there is room");
            continue;
        };
        let len = line.len();
        let mut r = Remote::new();
        r.parse(&line, false, &mut back).expect("a favourites line is read back");
        assert_eq!(r.buttons().len(), 1);
        encode(&line, r.buttons()[0].kind, false, &mut back).unwrap();
        assert_eq!(s, back, "a favourite is another signal");
        if favourites.len() + len <= MAX_TEXT {
            favourites.extend_from_slice(&line);
            kept += 1;
        }
        // Not every button of a big file: this is quadratic.
        if i > 8 {
            break;
        }
    }
    if kept > 1 {
        d.buffer()[..favourites.len()].copy_from_slice(&favourites);
        d.open(favourites.len(), false).unwrap();
        assert_eq!(d.remote().buttons().len(), kept);
        let second = d.name(1).to_owned();
        d.remove(0).unwrap();
        assert_eq!(d.remote().buttons().len(), kept - 1);
        assert_eq!(d.name(0), second);
    }
}
