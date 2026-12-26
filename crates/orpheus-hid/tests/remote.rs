//! What was pressed is released (BT-4, 06 §4.3.1): the remote's taps over a
//! link that fails, loses reports, goes and comes back at any moment, and
//! is taken over by something else.

use embassy_futures::block_on;
use orpheus_hid::combo::Report;
use orpheus_hid::host::RemoteHost;
use orpheus_hid::keys::{Keys, QUEUE, step};
use orpheus_hid::remote::{Action, Button, CUSTOM_DEFAULT, Profile};
use orpheus_hid::{Layout, Transport};
use proptest::prelude::*;

/// What happens to the next report.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fate {
    Arrives,
    /// Lost, and the sender knows.
    Lost,
    /// It arrived, but the sender is told it did not.
    Doubtful,
}

struct Wire {
    pc: RemoteHost,
    fate: Fate,
}

impl Transport for Wire {
    type Error = ();
    async fn report(&mut self, b: &[u8]) -> Result<(), ()> {
        if self.fate != Fate::Lost {
            self.pc.feed(b);
        }
        if self.fate == Fate::Arrives { Ok(()) } else { Err(()) }
    }
}

fn wire() -> Wire {
    Wire { pc: RemoteHost::default(), fate: Fate::Arrives }
}

fn drain(w: &mut Wire, k: &mut Keys) {
    w.fate = Fate::Arrives;
    for _ in 0..2 * QUEUE + 3 {
        if block_on(step(w, k)).is_none() {
            return;
        }
    }
    panic!("it does not end");
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Tap(u8),
    Step(Fate),
    /// Handed out, and the task was dropped before it knew more.
    Cut(bool),
    Stop,
    /// The app is left, or something else takes the computer: what is due
    /// goes out before the cable changes hands.
    TakeOver,
    Unplug,
    Plug,
}

fn op() -> impl Strategy<Value = Op> {
    let fate = prop_oneof![4 => Just(Fate::Arrives), 1 => Just(Fate::Lost), 1 => Just(Fate::Doubtful)];
    prop_oneof![
        6 => (0u8..34).prop_map(Op::Tap),
        8 => fate.prop_map(Op::Step),
        1 => any::<bool>().prop_map(Op::Cut),
        1 => Just(Op::Stop),
        1 => Just(Op::TakeOver),
        1 => Just(Op::Unplug),
        2 => Just(Op::Plug),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]
    #[test]
    fn what_was_pressed_is_released(ops in prop::collection::vec(op(), 0..80)) {
        let (mut w, mut k) = (wire(), Keys::new());
        let mut taps = 0;
        for o in ops {
            match o {
                Op::Tap(i) => {
                    let r = Action::from_index(i).report(Layout::De);
                    taps += u32::from(r.is_some_and(|r| k.tap(r)));
                }
                Op::Step(f) => {
                    w.fate = f;
                    let _ = block_on(step(&mut w, &mut k));
                }
                Op::Cut(arrived) => {
                    if let Some(o) = k.due() && arrived {
                        let (b, n) = o.report.bytes();
                        w.pc.feed(&b[..n]);
                    }
                }
                Op::Stop => k.stop(),
                Op::TakeOver => {
                    k.stop();
                    let before = w.pc.count();
                    drain(&mut w, &mut k);
                    prop_assert!(k.idle() && w.pc.all_released());
                    prop_assert_eq!(w.pc.count(), before, "only releases");
                    k.link(false);
                }
                Op::Unplug => {
                    k.link(false);
                    w.pc.unplug();
                }
                Op::Plug => k.link(true),
            }
            // Whatever is down, the remote knows of it.
            prop_assert!(w.pc.all_released() || !k.idle());
            prop_assert!(k.live() || w.pc.all_released());
        }
        // Nobody asks for anything more: it comes to rest released.
        drain(&mut w, &mut k);
        prop_assert!(w.pc.all_released());
        prop_assert!(w.pc.count() <= taps, "never more than was asked for");
        prop_assert_eq!(w.pc.bad, 0);
    }
}

/// Each profile's keys, as the program's documentation has them.
#[test]
fn profiles() {
    use Button as B;
    let show =
        [B::Start, B::Next, B::Previous, B::Down, B::Up, B::End, B::Resume, B::VolumeUp, B::VolumeDown];
    let keys = |p: Profile| {
        let (mut w, mut k) = (wire(), Keys::new());
        k.link(true);
        for b in show {
            if let Some(r) = p.action(b, &CUSTOM_DEFAULT).report(Layout::Us) {
                assert!(k.tap(r));
                drain(&mut w, &mut k);
            }
        }
        assert!(w.pc.all_released());
        let v: Vec<&str> =
            w.pc.presses().map(|r: Report| Action::of(r, Layout::Us).unwrap().label()).collect();
        v.join(" ")
    };
    let slides = "Right Left B W Esc";
    let volume = "Volume + Volume −";
    for (p, want) in [
        (Profile::PowerPoint, format!("F5 {slides} Shift+F5 {volume}")),
        (Profile::PowerPointMac, format!("Cmd+Shift+Enter {slides} Cmd+Enter {volume}")),
        (Profile::Keynote, format!("Cmd+Option+P {slides} Cmd+Option+P {volume}")),
        (Profile::GoogleSlides, format!("Ctrl+F5 {slides} Ctrl+F5 {volume}")),
        (Profile::GoogleSlidesMac, format!("Cmd+Shift+Enter {slides} Cmd+Enter {volume}")),
        (Profile::Impress, format!("F5 {slides} Shift+F5 {volume}")),
        (Profile::Browser, format!("F11 Right Left Down Up F11 F11 {volume}")),
        (Profile::Generic, format!("{slides} {volume}")),
        (Profile::Media, format!("Play/Pause Next track Previous track Mute Play/Pause {volume}")),
        (Profile::Custom, format!("F5 {slides} F5 {volume}")),
    ] {
        assert_eq!(keys(p), want, "{p:?}");
    }
}
