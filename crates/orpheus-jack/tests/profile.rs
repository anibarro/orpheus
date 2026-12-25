//! JACK-3: profiles from the card: the shipped examples, every statement,
//! every way to be wrong, and sequences on their sample.

use orpheus_jack::control::{Contact, Doing, Line, Pulses, Serial, Signal};
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::profile::{Kind, MAX_CONTROLS, MAX_FILE, Profile, ProfileError, Step, What, Wrong};
use orpheus_jack::{Engine, Frame, SILENCE};
use proptest::prelude::*;

const L: Limits = Limits::UNMEASURED;

fn parse(s: &str) -> Result<Profile, ProfileError> {
    let mut p = Profile::EMPTY;
    p.parse(s.as_bytes(), 48_000, &L).map(|()| p)
}

fn wrong(s: &str) -> (u16, Wrong) {
    let e = parse(s).unwrap_err();
    (e.line, e.what)
}

fn engine(s: &str) -> Engine<4> {
    let mut e = Engine::new(48_000, L);
    e.rig.profile = parse(s).unwrap();
    e.open_rig();
    e
}

fn take(e: &mut Engine<4>, n: usize) -> Vec<Frame> {
    let mut v = vec![SILENCE; n];
    e.render(&mut v);
    v
}

#[test]
fn shipped_profiles_open() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hardware/profiles");
    let mut n = 0;
    for f in std::fs::read_dir(dir).unwrap() {
        let f = f.unwrap().path();
        let text = std::fs::read_to_string(&f).unwrap();
        let p = parse(&text).unwrap_or_else(|e| panic!("{}: {e:?}", f.display()));
        assert!(!p.name().is_empty() && p.controls().len() >= 2, "{}", f.display());
        assert!(text.contains("NOT BUILT OR TRIED BY ANYONE YET"), "{}", f.display());
        // The schematic it names is there.
        let doc = p.adapter().split(' ').next().unwrap();
        assert!(f.parent().unwrap().parent().unwrap().join(doc).is_file(), "{}: {doc}", f.display());
        n += 1;
    }
    assert_eq!(n, 5);
}

#[test]
fn every_statement() {
    let p = parse(
        "\u{feff}# a comment\r\nname  Été 1  # and here\r\nadapter my box\nlevel -6.5dB\n\
         button \"A\" left pulse 1.5ms every 20ms times 3\n\
         button \"B\" right pulse 1s tone 10kHz\n\
         toggle \"C \\\"q\\\"\" both tone 440Hz\n\
         slider \"D\" left servo 500us 2500us start 1ms step 5us\n\
         slider \"E\" right pwm 0.5kHz 10% 90% tone 8000Hz\n\
         slider \"F\" right level 0% 100% tone 1kHz start 50% step 1%\n\
         button \"G\" left serial 2400 \"a\\x00\\r\\n\\t\\\\\" inverted\n\
         button \"H\" left fsk \"x\"\n\
         sequence \"S\" repeat forever\n press \"A\"\n on \"C \\\"q\\\"\"\n off \"C \\\"q\\\"\"\n set \"D\" 2ms\n wait 1.5s\nend\n",
    )
    .unwrap();
    assert_eq!((p.name(), p.adapter()), ("Été 1", "my box"));
    let k = |i: usize| p.control(i).unwrap().kind;
    let db10 = -65;
    assert_eq!(k(0), Kind::Pulse(Pulses { width_us: 1500, period_us: 20_000, count: 3, tone: 0, db10 }));
    assert!(matches!(k(1), Kind::Pulse(Pulses { width_us: 1_000_000, count: 1, tone: 10_000, .. })));
    assert_eq!(k(2), Kind::Toggle(Signal::Tone { hz: 440, db10, part: 1000 }));
    assert_eq!((p.label(2), p.control(2).unwrap().on), ("C \"q\"", Contact::Both));
    assert_eq!(k(3), Kind::Slider { what: What::Servo, min: 500, max: 2500, step: 5, start: 1000, db10 });
    assert!(matches!(
        k(4),
        Kind::Slider {
            what: What::Duty { period_us: 2000, tone: 8000 },
            min: 10,
            max: 90,
            step: 5,
            start: 10,
            ..
        }
    ));
    assert!(matches!(
        k(5),
        Kind::Slider { what: What::Level { tone: 1000 }, min: 0, max: 100, step: 1, start: 50, .. }
    ));
    let Kind::Send { s, text } = k(6) else { panic!() };
    assert_eq!(s, Serial { line: Line::Uart { baud: 2400, invert: true }, db10 });
    assert_eq!(p.bytes(text), b"a\0\r\n\t\\");
    assert!(matches!(k(7), Kind::Send { s: Serial { line: Line::Fsk, .. }, .. }));
    assert_eq!(k(8), Kind::Sequence { first: 0, len: 5, repeat: 0 });
    let steps: Vec<_> = (0..6).map_while(|i| p.step(0, i)).collect();
    assert_eq!(steps, [Step::Press(0), Step::On(2), Step::Off(2), Step::Set(3, 2000), Step::Wait(1500)]);
    assert_eq!(p.loudest(), -65);
}

#[test]
fn wrong_lines_are_named() {
    let ok = "button \"A\" left pulse 1ms\n";
    for (s, line, what) in [
        ("", 1, Wrong::Empty),
        ("# nothing\n\n", 3, Wrong::Empty),
        ("name\n", 1, Wrong::Missing),
        ("\nbuton \"A\" left pulse 1ms", 2, Wrong::Word),
        ("button A left pulse 1ms", 1, Wrong::Missing),
        ("button \"\" left pulse 1ms", 1, Wrong::Missing),
        ("button \"A left pulse 1ms", 1, Wrong::Text),
        ("button \"A\\q\" left pulse 1ms", 1, Wrong::Text),
        ("button \"A\\x1\" left pulse 1ms", 1, Wrong::Text),
        ("button \"A\\n\" left pulse 1ms", 1, Wrong::Text),
        ("button \"A\\xff\" left pulse 1ms", 1, Wrong::Text),
        ("button \"A\" middle pulse 1ms", 1, Wrong::Word),
        ("button \"A\" left pulse", 1, Wrong::Missing),
        ("button \"A\" left pulse 1", 1, Wrong::Number),
        ("button \"A\" left pulse 1.2345ms", 1, Wrong::Number),
        ("button \"A\" left pulse 9999999999us", 1, Wrong::Number),
        ("button \"A\" left pulse 2h tone 1kHz", 1, Wrong::Number),
        ("button \"A\" left pulse 0ms", 1, Wrong::Refused(Refused::Timing)),
        ("button \"A\" left pulse 1ms times 3", 1, Wrong::Missing),
        ("button \"A\" left pulse 100ms", 1, Wrong::Refused(Refused::Dc)),
        ("button \"A\" left pulse 1ms tone 40kHz", 1, Wrong::Refused(Refused::Frequency)),
        ("button \"A\" left serial 9601 \"x\"", 1, Wrong::Number),
        ("button \"A\" left serial 9600 \"\"", 1, Wrong::Refused(Refused::TooLong)),
        ("button \"A\" left fsk \"x\" inverted", 1, Wrong::Word),
        ("toggle \"A\" left dc", 1, Wrong::Refused(Refused::Dc)),
        ("toggle \"A\" left tone 1kHz loud", 1, Wrong::Missing),
        ("slider \"A\" left level 0% 100%", 1, Wrong::Refused(Refused::Dc)),
        ("slider \"A\" left level 50% 50% tone 1kHz", 1, Wrong::Number),
        ("slider \"A\" left level 0% 101% tone 1kHz", 1, Wrong::Number),
        ("slider \"A\" left servo 400us 2000us", 1, Wrong::Number),
        ("slider \"A\" left servo 1000us 2000us start 2001us", 1, Wrong::Number),
        ("slider \"A\" left servo 1000us 2000us step 0us", 1, Wrong::Number),
        ("slider \"A\" left servo 1000us 2000us tone 1kHz", 1, Wrong::Word),
        ("slider \"A\" left pwm 0.5Hz 0% 50%", 1, Wrong::Number),
        ("level 0\nslider \"A\" left pwm 1kHz 0% 50%", 2, Wrong::Refused(Refused::Dc)),
        ("level 3", 1, Wrong::Number),
        ("level -99", 1, Wrong::Number),
        ("sequence \"S\"\npress \"A\"\nend", 2, Wrong::Name),
        ("sequence \"S\"\nend", 2, Wrong::Sequence),
        ("sequence \"S\"\nwait 1s", 2, Wrong::Sequence),
        ("sequence \"S\"\nwait 25h\nend", 2, Wrong::Number),
        ("sequence \"S\"\nwait 1us\nend", 2, Wrong::Number),
        ("sequence \"S\" repeat 0\nwait 1s\nend", 1, Wrong::Number),
        ("sequence \"S\" again\nwait 1s\nend", 1, Wrong::Word),
        ("sequence \"S\"\nname x\nend", 2, Wrong::Word),
        ("sequence \"S\"\non \"S\"\nend", 2, Wrong::Name),
        ("name a\u{7}b", 1, Wrong::Text),
    ] {
        assert_eq!(wrong(s), (line, what), "{s:?}");
    }
    let seq = |body: &str| format!("{ok}sequence \"S\" repeat forever\n{body}\nend\n");
    assert_eq!(wrong(&seq("press \"A\"")), (4, Wrong::Sequence), "would never pause");
    assert_eq!(wrong(&seq("press \"A\"\nwait 9ms")), (5, Wrong::Sequence));
    assert_eq!(wrong(&seq("on \"A\"\nwait 1s")), (3, Wrong::Name), "a button is pressed, not on");
    // Sizes.
    let many: String = (0..=MAX_CONTROLS).map(|i| format!("button \"{i}\" left pulse 1ms\n")).collect();
    assert_eq!(wrong(&many), (17, Wrong::TooMuch));
    assert_eq!(wrong(&format!("name {}", "x".repeat(33))), (1, Wrong::TooMuch));
    let steps = seq(&"wait 1s\n".repeat(49));
    assert_eq!(wrong(&steps), (51, Wrong::TooMuch));
    let msgs: String = (0..9).map(|i| format!("button \"{i}\" left fsk \"{}\"\n", "x".repeat(64))).collect();
    assert_eq!(wrong(&msgs), (8, Wrong::TooMuch));
    assert_eq!(wrong(&format!("button \"A\" left fsk \"{}\"", "x".repeat(65))), (1, Wrong::TooMuch));
    let big = format!("{ok}{}", "#".repeat(MAX_FILE));
    assert_eq!(wrong(&big), (1, Wrong::TooMuch));
    let mut p = parse(ok).unwrap();
    assert!(p.parse(b"button \"A\" left pulse 1ms\n\xff\xfe", 48_000, &L).is_err());
    assert!(p.controls().is_empty(), "nothing is left of a wrong file");
}

#[test]
fn volume_limit_applies_to_profiles() {
    let mut p = Profile::EMPTY;
    let f = b"level -6\ntoggle \"A\" left tone 1kHz";
    assert!(p.parse(f, 48_000, &L.with_volume_limit(26)).is_ok());
    let e = p.parse(f, 48_000, &L.with_volume_limit(25)).unwrap_err();
    assert_eq!((e.line, e.what), (1, Wrong::Refused(Refused::Level)));
}

#[test]
fn toggles_and_sliders_share_a_contact() {
    let mut e = engine(
        "toggle \"A\" left tone 1kHz\ntoggle \"B\" both tone 2kHz\nslider \"C\" right servo 1000us 2000us\n",
    );
    assert!(!e.sounding());
    e.rig.press(1).unwrap();
    assert!(e.rig.is_on(1) && e.sounding());
    // A takes the left contact, B keeps the right one.
    e.rig.press(0).unwrap();
    assert!(e.rig.is_on(0) && e.rig.is_on(1));
    e.rig.press(2).unwrap();
    assert!(!e.rig.is_on(1), "both of its contacts are taken");
    assert_eq!((e.rig.doing(0), e.rig.doing(1)), (Doing::Tone, Doing::Pulses));
    e.rig.press(1).unwrap();
    e.rig.press(1).unwrap();
    assert_eq!((e.rig.doing(0), e.rig.doing(1)), (Doing::Off, Doing::Off));
    // A slider that is off only remembers.
    e.rig.set(2, 5000).unwrap();
    assert_eq!((e.rig.value(2), e.rig.is_on(2)), (2000, false));
}

/// Pulses start on their sample through 100 passes, whatever the blocks.
#[test]
fn an_intervalometer_does_not_drift() {
    let mut e = engine(
        "button \"A\" left pulse 1ms\nsequence \"S\" repeat 100\npress \"A\"\nwait 333ms\npress \"A\"\nwait 1ms\nend\n",
    );
    e.rig.press(1).unwrap();
    assert_eq!(e.rig.progress().unwrap().repeat, 100);
    let mut x = Vec::new();
    let mut k = 1;
    while x.len() < 48 * 33_400 + 4800 {
        k = k % 997 + 13;
        x.extend(take(&mut e, k));
    }
    for pass in 0..100usize {
        let at = 48 * 334 * pass;
        assert_ne!(x[at][0], 0, "pass {pass}");
        assert!(x[at + 96..at + 48 * 333].iter().all(|f| f[0] == 0), "pass {pass}");
        assert_ne!(x[at + 48 * 333][0], 0);
    }
    assert!(x[48 * 33_400 + 48..].iter().all(|f| *f == SILENCE));
    assert!(e.rig.progress().is_none() && !e.sounding());
}

#[test]
fn a_sequence_leaves_nothing_on_and_all_off_ends_it() {
    let text = "toggle \"A\" left tone 1kHz\nsequence \"S\"\non \"A\"\nwait 100ms\nend\n\
                sequence \"T\" repeat forever\non \"A\"\nwait 1h\nend\n";
    let mut e = engine(text);
    e.rig.press(1).unwrap();
    take(&mut e, 480);
    assert!(e.rig.is_on(0) && e.rig.is_on(1));
    take(&mut e, 4800);
    assert!(!e.sounding(), "off with the sequence");
    e.rig.press(2).unwrap();
    take(&mut e, 480);
    let p = e.rig.progress().unwrap();
    assert_eq!((p.control, p.pass, p.next_s), (2, 0, 3600));
    // The other sequence takes its place; again on its button: stop.
    e.rig.press(1).unwrap();
    assert!(!e.rig.is_on(2) && e.rig.is_on(1));
    e.rig.press(1).unwrap();
    assert!(!e.sounding());
    e.rig.press(2).unwrap();
    take(&mut e, 480);
    e.all_off();
    assert!(!e.sounding());
    assert!(take(&mut e, 960).iter().all(|f| *f == SILENCE));
}

#[test]
fn messages_in_a_sequence_wait_for_each_other() {
    let mut e = engine(
        "button \"A\" left serial 300 \"AB\"\nsequence \"S\"\npress \"A\"\npress \"A\"\nwait 1s\nend\n",
    );
    e.rig.press(1).unwrap();
    let x = take(&mut e, 48_000);
    // Two messages of 23 bits at 300 baud, end to end.
    let n = x.iter().filter(|f| f[0] != 0).count();
    assert!((n as i32 - 2 * 23 * 160).abs() <= 2, "{n}");
}

proptest! {
    /// Any bytes: an error with a line of the file, or a profile.
    #[test]
    fn any_bytes(b in prop::collection::vec(any::<u8>(), 0..5000)) {
        let mut p = Profile::EMPTY;
        if let Err(e) = p.parse(&b, 48_000, &L) {
            prop_assert!(e.line >= 1);
            prop_assert!(p.controls().is_empty());
        }
    }

    /// Lines of the language's own words in any order.
    #[test]
    fn any_words(w in prop::collection::vec(0usize..40, 0..200)) {
        const W: [&str; 40] = [
            "name", "adapter", "level", "button", "toggle", "slider", "sequence", "end", "press", "on", "off",
            "set", "wait", "repeat", "forever", "left", "right", "both", "pulse", "every", "times", "tone",
            "serial", "fsk", "servo", "pwm", "start", "step", "\"A\"", "\"B\"", "9600", "-6", "10ms", "1500us",
            "1kHz", "50%", "\n", "\n", "\n", "#",
        ];
        let s = w.iter().map(|i| W[*i]).collect::<Vec<_>>().join(" ");
        let mut p = Profile::EMPTY;
        let _ = p.parse(s.as_bytes(), 48_000, &L);
    }
}

/// 2026-12-25, found beside `regress_a_very_long_plain_pulse_is_refused`: a
/// duration of many hours overflowed (a panic here, a wrong time in a
/// release build).
#[test]
fn regress_a_duration_of_many_hours_is_refused() {
    let file = |w: &str| {
        std::format!("button \"A\" left pulse 10ms tone 1kHz\nsequence \"B\"\npress \"A\"\nwait {w}\nend\n")
    };
    for w in ["999999999h", "999999999.999min", "6000000h"] {
        let e = Profile::EMPTY.clone().parse(file(w).as_bytes(), 48_000, &Limits::UNMEASURED);
        assert_eq!(e.map_err(|e| e.line), Err(4), "{w}");
    }
    assert!(Profile::EMPTY.clone().parse(file("1h").as_bytes(), 48_000, &Limits::UNMEASURED).is_ok());
}
