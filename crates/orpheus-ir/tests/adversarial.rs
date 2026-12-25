//! Adversarial inputs (VER-3, 07 §3.7) for remote files from the card:
//! every committed seed of the crate's fuzz target swept (`sweep` in
//! `tests/adversarial.rs`) through the fuzz body, whose oracles are in
//! `fuzz/src/lib.rs`; and texts made of the formats' own words.

#[path = "../../../tests/adversarial.rs"]
mod adversarial;
#[path = "../fuzz/src/lib.rs"]
#[allow(dead_code)]
mod bodies;

#[allow(unused_imports)]
use adversarial::{config, seeds, sweep};
use proptest::prelude::*;

/// Head bytes swept.
const HEAD: usize = 96;

#[test]
fn ir_file_seeds_swept() {
    let all = seeds("ir_file");
    assert!(!all.is_empty());
    for (name, s) in all {
        eprintln!("{name}");
        sweep(&s, 0, HEAD, bodies::ir_file);
    }
}

/// Words the parsers act on, and numbers at their limits.
const WORDS: &[&str] = &[
    "begin",
    "end",
    "remote",
    "codes",
    "raw_codes",
    "name",
    "flags",
    "SPACE_ENC",
    "REVERSE",
    "RAW_CODES",
    "CONST_LENGTH",
    "NO_HEAD_REP",
    "REPEAT_HEADER",
    "header",
    "one",
    "zero",
    "bits",
    "pre_data_bits",
    "pre_data",
    "post_data_bits",
    "ptrail",
    "plead",
    "foot",
    "gap",
    "repeat",
    "repeat_gap",
    "frequency",
    "toggle_bit_mask",
    "min_repeat",
    "0",
    "1",
    "16",
    "64",
    "65",
    "560",
    "65535",
    "65536",
    "2000000",
    "2000001",
    "4294967296",
    "0xFFFFFFFFFFFFFFFF",
    "nec",
    "sony20",
    "kaseikyo",
    "rc5",
    "4",
    "4.5",
    "1:2.3",
    "raw",
    "pronto",
    "0000",
    "006D",
    "0001",
    "FFFF",
    "5000",
    "900A",
    "|",
    "\\",
    "=",
    ":",
    ",",
    "x255",
    "x256",
    "macro ",
    "layout:",
    "volume:",
    "grid",
    "500",
    "ms",
    "2",
    "s",
    "\"",
    "#",
    "A",
    "é",
    "functionname",
    "protocol",
    "device",
    "function",
    "-1",
    "\n",
    "\n",
    "\n",
    "\n",
    "\r\n",
    " ",
    "\t",
];

proptest! {
    #![proptest_config(config("ir_words", 3000))]
    #[test]
    fn made_of_the_formats_words(csv: bool, w in prop::collection::vec(prop::sample::select(WORDS), 0..120)) {
        let mut t = vec![u8::from(csv)];
        for w in w {
            t.extend_from_slice(w.as_bytes());
            t.push(b' ');
        }
        bodies::ir_file(&t);
    }

    #[test]
    fn a_lirc_remote_of_any_numbers(v in prop::collection::vec(0u32..2_100_000, 20), bits in 0u32..70, pre in 0u32..40, code: u64, flags in 0usize..32) {
        let names = ["REVERSE", "CONST_LENGTH", "NO_HEAD_REP", "NO_FOOT_REP", "REPEAT_HEADER"];
        let f: Vec<&str> = names.iter().enumerate().filter(|(i, _)| flags >> i & 1 == 1).map(|(_, n)| *n).collect();
        let t = format!(
            "\0begin remote\nflags SPACE_ENC|{}\nbits {bits}\npre_data_bits {pre}\npre_data {code}\nheader {} {}\n\
             one {} {}\nzero {} {}\nptrail {}\nfoot {} {}\nrepeat {} {}\ngap {}\nbegin codes\nA {code}\nend codes\nend remote\n",
            f.join("|"), v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11],
        );
        bodies::ir_file(t.as_bytes());
    }
}
