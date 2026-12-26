//! Plans and prepared players for the tests.
#![allow(dead_code)]

use orpheus_fs::host::FaultyDisk;
use orpheus_meas::plan::{Bt, Look, MAX_FILE, write};
use orpheus_meas::sim::{Sim, card, put};
use orpheus_meas::{Header, Kind, Step};
use orpheus_power::governor::PowerMode;

pub const PLAN: &str = "/.orpheus/meas/plan.bin";

pub fn header() -> Header {
    Header { run: 12, steps: 0, discharge: false, loud: false, floor_mv: 3550, delay_s: 20, max_s: 24 * 3600 }
}

pub fn step(kind: Kind) -> Step {
    Step {
        kind,
        look: Look { volume: 12, clock: None, power: PowerMode::Auto, light: None },
        bt: Bt::Off,
        secs: 60,
        loops: 0,
        until_mv: 0,
    }
}

pub fn file(h: &Header, steps: &[(Step, &str)]) -> Vec<u8> {
    let mut b = vec![0; MAX_FILE];
    let n = write(h, steps, &mut b).expect("a plan");
    b.truncate(n);
    b
}

/// A player with the plan on its card, the markers (1.2 s) and a song of
/// three minutes.
pub fn player(h: &Header, steps: &[(Step, &str)]) -> Sim {
    let mut s = Sim::new(FaultyDisk::new(card(2), None));
    put(&mut s.vol, PLAN, &file(h, steps));
    for i in 0..steps.len() {
        s.lengths.insert(format!("/.orpheus/meas/m{i}.wav"), 1.2);
    }
    s.lengths.insert("/Music/song.mp3".into(), 180.0);
    s
}

/// Armed, the cable out, the jack in.
pub fn away(h: &Header, steps: &[(Step, &str)]) -> Sim {
    let mut s = player(h, steps);
    s.arm().expect("armed");
    s.seconds(5);
    s.hw.usb = false;
    s.seconds(10);
    s.hw.jack = true;
    s
}

pub fn over(s: &Sim) -> bool {
    matches!(s.engine.phase(), orpheus_meas::engine::Phase::Ended(_)) && !s.hw.amp
}
