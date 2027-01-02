//! JACK-0: the engine: ramps, silence at every end, changes, the guard.

use orpheus_jack::generator::{Config, Tone, Wave};
use orpheus_jack::keyed::{Carrier, Code};
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::{End, Engine, Frame, Mode, SILENCE};

const L: Limits = Limits::UNMEASURED;

fn take(e: &mut Engine<8>, n: usize) -> Vec<Frame> {
    let mut v = vec![[99; 2]; n];
    e.render(&mut v);
    v
}

fn peak(x: &[Frame]) -> i32 {
    x.iter().flatten().map(|v| i32::from(*v).abs()).max().unwrap_or(0)
}

fn jump(x: &[Frame]) -> i32 {
    x.windows(2).map(|w| (i32::from(w[1][0]) - i32::from(w[0][0])).abs()).max().unwrap_or(0)
}

fn sine(chz: u32) -> Config {
    Config { left: Tone { wave: Wave::Sine, chz, db10: 0 }, ..Config::DEFAULT }
}

#[test]
fn ramps_at_start_and_stop() {
    let mut e = Engine::<8>::new(48_000, L);
    assert!(take(&mut e, 64).iter().all(|f| *f == SILENCE), "silent until started");
    e.generate(&sine(10_000)).unwrap();
    assert!(e.sounding());
    let x = take(&mut e, 4800);
    assert!(peak(&x[..48]) < 1000 && peak(&x[480..]) > 32_700);
    e.stop();
    let y = take(&mut e, 4800);
    assert!(y[480..].iter().all(|f| *f == SILENCE), "silent 10 ms after the stop");
    let all: Vec<Frame> = x.into_iter().chain(y).collect();
    // 100 Hz at full scale moves 430 a sample; the ramp adds a little.
    assert!(jump(&all) < 600, "{}", jump(&all));
    assert_eq!((e.mode(), e.end()), (Mode::Off, End::Stopped));
}

#[test]
fn hard_edges_have_no_ramp() {
    let mut e = Engine::<8>::new(48_000, L);
    let mut cfg = sine(100_000);
    cfg.left.wave = Wave::Square;
    cfg.hard = true;
    e.generate(&cfg).unwrap();
    assert!(peak(&take(&mut e, 4)) > 30_000);
    e.stop();
    assert!(take(&mut e, 32).iter().all(|f| *f == SILENCE));
}

/// Stopped in the ramp up: down from where it was.
#[test]
fn a_stop_during_the_start_does_not_jump() {
    let mut e = Engine::<8>::new(48_000, L);
    e.generate(&sine(100_000)).unwrap();
    let mut x = take(&mut e, 160);
    e.stop();
    x.extend(take(&mut e, 960));
    // 1 kHz at full scale moves 4,290 a sample.
    assert!(jump(&x) < 4300, "{}", jump(&x));
    assert_eq!(x[1119], SILENCE);
}

#[test]
fn a_new_wave_comes_after_a_ramp_and_a_new_frequency_at_once() {
    let mut e = Engine::<8>::new(48_000, L);
    e.generate(&sine(100_000)).unwrap();
    take(&mut e, 960);
    e.generate(&sine(50_000)).unwrap();
    let x = take(&mut e, 960);
    assert!(peak(&x[..96]) > 30_000, "no gap");
    let mut tri = sine(50_000);
    tri.left.wave = Wave::Triangle;
    e.generate(&tri).unwrap();
    let y = take(&mut e, 2400);
    assert_eq!(y[485], SILENCE);
    assert!(peak(&y[1440..]) > 32_000);
    assert_eq!(e.generator().unwrap().config().left.wave, Wave::Triangle);
    // Refused: what runs goes on.
    assert_eq!(e.generate(&sine(3_000_000)), Err(Refused::Frequency));
    assert_eq!(e.generate(&Config { rate: 44_100, ..sine(100_000) }), Err(Refused::Rate));
    assert!(peak(&take(&mut e, 960)) > 32_000);
}

#[test]
fn the_timer_ends_it_with_a_ramp() {
    let mut e = Engine::<8>::new(48_000, L);
    e.generate(&Config { timer: 1, ..sine(10_000) }).unwrap();
    let x = take(&mut e, 48_000 + 480);
    assert!(peak(&x[47_000..47_500]) > 32_000);
    assert!(jump(&x) < 600, "{}", jump(&x));
    assert!(x[48_000..].iter().all(|f| *f == SILENCE));
    assert_eq!((e.mode(), e.end()), (Mode::Off, End::Finished));
}

#[test]
fn a_code_runs_to_its_end() {
    let mut e = Engine::<8>::new(48_000, L);
    let mut c = Code::new(Carrier::antiphase(38_000, 48_000, 0, &L).unwrap());
    c.extend_first([(true, 100), (false, 100), (true, 100)]).unwrap();
    c.extend_repeat([(true, 50), (false, 150)]).unwrap();
    e.key(&c, true);
    assert_eq!(e.mode(), Mode::Keyed);
    let x = take(&mut e, 320);
    assert!(x[0][0] == -x[0][1] && x[0] != SILENCE, "no ramp: the first sample is the mark's");
    assert_eq!(x[100], SILENCE);
    e.release_key();
    take(&mut e, 480);
    assert_eq!((e.mode(), e.end()), (Mode::Off, End::Finished));
    e.key(&c, true);
    take(&mut e, 96);
    e.kill();
    assert!(take(&mut e, 96).iter().all(|f| *f == SILENCE));
}

#[test]
fn elapsed_time() {
    let mut e = Engine::<8>::new(48_000, L);
    e.generate(&sine(100_000)).unwrap();
    take(&mut e, 72_000);
    assert_eq!(e.elapsed_ms(), 1500);
}
