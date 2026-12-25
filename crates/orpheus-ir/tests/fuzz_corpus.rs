//! The fuzz target's committed corpus and regression inputs, replayed on
//! stable through the same body the cargo-fuzz target runs (VER-4); and
//! the seed inputs (`ORPHEUS_WRITE_SEEDS=1 cargo test -p orpheus-ir --test
//! fuzz_corpus` rewrites `tests/fuzz-corpus/ir_file/seed-*`).

#[path = "../fuzz/src/lib.rs"]
mod bodies;
#[path = "../../../tests/replay.rs"]
mod replay;

#[test]
fn ir_file_corpus() {
    replay::replay("ir_file", bodies::ir_file);
}

fn seeds_of() -> Vec<(String, Vec<u8>)> {
    let own = "name: A\nlayout: grid 2\nvolume: Up, Down\nUp = samsung 7 7\nDown = nec 0x4E87 4\n\
               L = sony20 26.73 21\nK = kaseikyo 0x2002:8.0 61\nR = raw 36000 x2: 900 450 \\\n 560 | 900 70000\n\
               P = pronto 0000 006D 0001 0001 0020 0020 0020 0600\nmacro M = Up, 2 s, Down\n";
    let pronto = "Power: 0000 006D 0000 0002 0020 0020\n 0020 0600\nFive\n5000 0073 0000 0001 0000 000C\n\
                  N = 900A 006D 0000 0001 04FB 08F7\n";
    let lirc = "begin remote\nname x\nflags SPACE_ENC|CONST_LENGTH|NO_HEAD_REP|REVERSE\nbits 4\nheader 9000 4500\n\
                one 560 1690\nzero 560 560\nptrail 560\npre_data_bits 4\npre_data 0x5\npre 1 2\npost_data_bits 2\n\
                post_data 1\npost 3 4\nplead 5\nfoot 6 7\nrepeat_gap 9000\ngap 108000\nmin_repeat 1\n\
                toggle_bit_mask 0x40\nbegin codes\nKEY_POWER 0xA # x\nB 3 4\nend codes\nend remote\n\
                begin remote\nname r\nflags RAW_CODES\ngap 9000\nbegin raw_codes\nname P\n889 889\n889\nend raw_codes\n\
                end remote\n";
    let repeat = "begin remote\nbits 8\nheader 9 4\nrepeat 9 2\nflags REPEAT_HEADER\none 1 3\nzero 1 1\n\
                  gap 100\nbegin codes\nA 0x81\nend codes\nend remote\n";
    let csv = "functionname,protocol,device,subdevice,function\nPOWER,NEC1,4,-1,8\n\"A,B\",Sony12,1,,21\n\
               K,RC6,4,-1,12\nJ,JVC,3,-1,23\nS,Sharp,1,-1,22\nP,Panasonic,128,0,61\n";
    let mut v: Vec<(String, Vec<u8>)> = [
        ("own", 0u8, own),
        ("pronto", 0, pronto),
        ("lirc", 0, lirc),
        ("lirc-repeat", 0, repeat),
        ("csv", 1, csv),
    ]
    .iter()
    .map(|&(n, k, t)| (n.to_string(), [&[k][..], t.as_bytes()].concat()))
    .collect();
    for (i, l) in orpheus_ir::layouts::LAYOUTS.iter().enumerate().take(2) {
        v.push((format!("layout-{i}"), [&[0][..], l.text.as_bytes()].concat()));
    }
    v
}

#[test]
fn seeds() {
    let v = seeds_of();
    for (_, d) in &v {
        bodies::ir_file(d);
    }
    replay::write_seeds("ir_file", &v);
}
