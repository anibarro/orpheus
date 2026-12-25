//! Remote files in every format, the built-in remotes, the search and the
//! deck (press, hold, macros, favourites).

use orpheus_ir::deck::{Order, STEP_PAUSE, SendError};
use orpheus_ir::layouts::LAYOUTS;
use orpheus_ir::receiver::{Demod, Frame, decode, pairs};
use orpheus_ir::remote::{LoadError, MAX_TEXT, encode};
use orpheus_ir::search::{Set, known};
use orpheus_ir::signal::MAX_DURS;
use orpheus_ir::{Code, Deck, Kind, Protocol, Remote, Signal};
use orpheus_jack::limits::Limits;
use orpheus_jack::{Engine, Mode};

struct File {
    text: Vec<u8>,
    remote: Remote,
}

fn open(text: &str, csv: bool) -> File {
    let mut remote = Remote::new();
    remote.parse(text.as_bytes(), csv, &mut Signal::new()).unwrap();
    File { text: text.as_bytes().to_vec(), remote }
}

impl File {
    fn names(&self) -> Vec<&str> {
        self.remote.buttons().iter().map(|b| str::from_utf8(b.name.of(&self.text)).unwrap()).collect()
    }

    fn signal(&self, name: &str) -> Signal {
        let i = self.remote.find(&self.text, name.as_bytes()).unwrap();
        let mut s = Signal::new();
        encode(&self.text, self.remote.buttons()[usize::from(i)].kind, false, &mut s).unwrap();
        s
    }

    /// A short press and one repeat, decoded.
    fn frames(&self, name: &str) -> Vec<Frame> {
        let s = self.signal(name);
        let mut t = pairs(s.once());
        t.extend(pairs(s.repeat()));
        decode(&t).into_iter().map(|f| f.unwrap()).collect()
    }
}

const POWER: Frame = Frame::Nec([4, 0xFB, 8, 0xF7]);

#[test]
fn own_format() {
    let f = open(
        "# Living room\r\nname: Living room TV\r\nlayout: grid 4\nvolume: Louder, Quieter\n\
         Power = nec 4 8\nLouder = samsung 0x07 7\nQuieter = samsung 7 0x0B\n\
         Input = nec 0x4E87 0x10\nLamp = sony20 26.73 21\nK = kaseikyo 0x2002:8.0 61\n\
         Heat 21 = raw 38000 x2: 9000 4500 560 \\\n 1690 560 | 9000 2250 560 96000\n\
         Once = raw 36000: 889 889 1778\nOld = pronto 0000 006D 0000 0002 0020 0020 0020 0600\n\
         macro Film = Power, 2 s, Input, 500 ms, Input\nmacro Broken = Power, Nothing\n\
         rubbish\nWrong = nec 4\nWrong 2 = nec 4 999\n",
        false,
    );
    assert_eq!(
        f.names(),
        ["Power", "Louder", "Quieter", "Input", "Lamp", "K", "Heat 21", "Once", "Old", "Film"]
    );
    assert_eq!(f.remote.skipped, 4);
    assert_eq!(f.remote.name.of(&f.text), b"Living room TV");
    assert_eq!(f.remote.columns, 4);
    assert_eq!(f.remote.volume, Some([1, 2]));
    assert_eq!(f.frames("Power"), [POWER, Frame::NecRepeat]);
    assert_eq!(f.frames("Input")[0], Frame::Nec([0x87, 0x4E, 0x10, 0xEF]));
    assert_eq!(f.frames("Lamp"), [Frame::Sirc { bits: 20, device: 26, ext: 73, function: 21 }]);
    let s = f.signal("Heat 21");
    assert_eq!(s.once(), [9000, 4500, 560, 1690, 560, 0]);
    assert_eq!(s.repeat(), [9000, 2250, 560, 65_535, 0, 30_465]);
    assert_eq!(s.min_repeats, 2);
    let s = f.signal("Once");
    assert_eq!((s.carrier, s.once(), s.repeat().len()), (36_000, &[889, 889, 1778, 0][..], 0));
    // 109 × 0.241246 µs = 26.2958 µs a period.
    assert_eq!(f.signal("Old").repeat()[..3], [841, 841, 841]);
}

#[test]
fn pronto_files() {
    // LG's power as a learned code, made here from the protocol's numbers:
    // 9 ms/4.5 ms and 560 µs in periods of 26.3 µs.
    let mut words = vec![0u16, 0x6D, 34, 2, 342, 171];
    let v = u32::from_le_bytes([4, 0xFB, 8, 0xF7]);
    for i in 0..32 {
        words.extend([21, if v >> i & 1 == 1 { 64 } else { 21 }]);
    }
    words.extend([21, 1500, 342, 86, 21, 3600]);
    let hex: Vec<String> = words.iter().map(|w| format!("{w:04X}")).collect();
    let (a, b) = hex.split_at(30);
    let text = format!(
        "Power: {}\n  {}\n\nStandby RC5\n5000 0073 0000 0001 0000 000C\n\
         Six, 6000 0073 0000 0001 0004 0010\nLG = 900A 006D 0000 0001 04FB 08F7\n\
         Bad 0000 006D 0002 0000 0001\n",
        a.join(" "),
        b.join(" ")
    );
    let f = open(&text, false);
    assert_eq!(f.names(), ["Power", "Standby RC5", "Six", "LG"]);
    assert_eq!(f.remote.skipped, 1);
    assert_eq!(f.signal("Power").carrier, 38_029);
    assert_eq!(f.frames("Power"), [POWER, Frame::NecRepeat]);
    assert_eq!(f.frames("LG"), [POWER, Frame::NecRepeat]);
    assert_eq!(f.frames("Standby RC5"), [Frame::Rc5 { toggle: false, device: 0, function: 12 }]);
    assert_eq!(f.frames("Six"), [Frame::Rc6 { toggle: false, device: 4, function: 16 }]);
}

const LIRC: &str = "
# a remote written for this test
begin remote
  name  LG_TV
  bits           16
  flags SPACE_ENC|CONST_LENGTH
  eps            30
  aeps          100
  header       9000  4500
  one           560  1690
  zero          560   560
  ptrail        560
  repeat       9000  2250
  pre_data_bits   16
  pre_data       0x20DF
  gap          108000
  min_repeat 1
  toggle_bit_mask 0x0
      begin codes
          KEY_POWER                0x10EF   # Was: power
          KEY_VOLUMEUP             0x40BF
          KEY_VOLUMEDOWN           0xC03F
          KEY_TWO                  0x10EF 0x40BF
      end codes
end remote
begin remote
  name raw_one
  flags RAW_CODES
  gap 40000
  frequency 36000
  begin raw_codes
      name POWER
          889 889 1778 889
          889
      name OTHER
          500 500 500
  end raw_codes
end remote
begin remote
  name biphase
  flags RC5
  bits 13
  one 889 889
  zero 889 889
  begin codes
    POWER 0x100C
  end codes
end remote
";

#[test]
fn lirc_files() {
    let f = open(LIRC, false);
    assert_eq!(f.names(), ["KEY_POWER", "KEY_VOLUMEUP", "KEY_VOLUMEDOWN", "POWER", "OTHER"]);
    assert_eq!(f.remote.skipped, 2, "a sequence and an RC-5 code");
    assert_eq!(f.remote.volume, Some([1, 2]));
    assert_eq!(f.frames("KEY_POWER"), [POWER, Frame::NecRepeat]);
    let s = f.signal("KEY_VOLUMEUP");
    assert_eq!((Signal::us(s.once()), Signal::us(s.repeat()), s.min_repeats), (108_000, 108_000, 1));
    let s = f.signal("OTHER");
    assert_eq!((s.carrier, s.repeat()), (36_000, &[500, 500, 500, 40_000][..]));
    let mut r = Remote::new();
    let rc5 = &LIRC[LIRC.rfind("begin remote").unwrap()..];
    assert_eq!(r.parse(rc5.as_bytes(), false, &mut Signal::new()), Err(LoadError::Unsupported));
}

/// `REVERSE`, post data, a foot, `NO_HEAD_REP` and a toggle mask, checked
/// against a frame written out by hand.
#[test]
fn lirc_frame_order() {
    let f = open(
        "begin remote\nname x\nflags SPACE_ENC|REVERSE|NO_HEAD_REP\nheader 10 20\none 1 3\nzero 1 2\n\
         plead 7\npre_data_bits 1\npre_data 1\npre 4 5\nbits 2\npost_data_bits 1\npost_data 0\npost 6 8\n\
         ptrail 9\nfoot 11 12\ngap 1000\ntoggle_bit_mask 0x9\nbegin codes\nA 1\nend codes\nend remote\n",
        false,
    );
    // header, plead+pre(1), pre, data 1 then 0 (lowest first), post, post
    // data 0, ptrail+foot, gap.
    let body = [7 + 1, 3, 4, 5, 1, 3, 1, 2, 6, 8, 1, 2, 9 + 11, 12 + 1000];
    let s = f.signal("A");
    assert_eq!(s.once(), [&[10, 20][..], &body].concat());
    assert_eq!(s.repeat(), body);
    let mut t = Signal::new();
    encode(&f.text, f.remote.buttons()[0].kind, true, &mut t).unwrap();
    // Mask 1001 over pre(1) data(2) post(1): pre and post change.
    let body = [7 + 1, 2, 4, 5, 1, 3, 1, 2, 6, 8, 1, 3, 9 + 11, 12 + 1000];
    assert_eq!(t.repeat(), body);
}

#[test]
fn csv_files() {
    let f = open(
        "functionname,protocol,device,subdevice,function\nPOWER,NEC1,4,-1,8\n\
         \"VOL, UP\",NEC1,4,251,2\nBAD,XMP,1,1,1\nTV,Sony12,1,-1,21\n",
        true,
    );
    assert_eq!(f.names(), ["POWER", "VOL, UP", "TV"]);
    assert_eq!(f.remote.skipped, 1);
    assert_eq!(f.frames("POWER"), [POWER, Frame::NecRepeat]);
    assert_eq!(f.frames("VOL, UP")[0], Frame::Nec([4, 251, 2, 253]));
    // Other columns, other order; found without the file's name.
    let f = open("Button;Function;Device;Protocol\nPower;0x08;4;NEC\n", false);
    assert_eq!(f.frames("Power"), [POWER, Frame::NecRepeat]);
    // No heading.
    let f = open("Power,NEC,4,,8\n", false);
    assert_eq!(f.frames("Power"), [POWER, Frame::NecRepeat]);
}

#[test]
fn what_is_no_remote() {
    let mut r = Remote::new();
    let mut s = Signal::new();
    for t in ["", "\n\n", "hello", "a = b\n", "PK\u{3}\u{4}", "begin remote\nend remote\n"] {
        assert_eq!(r.parse(t.as_bytes(), false, &mut s), Err(LoadError::NoButtons), "{t:?}");
    }
    assert_eq!(r.parse(&[b'\n'; MAX_TEXT + 1], false, &mut s), Err(LoadError::TooBig));
    // More buttons than fit are counted.
    let many: String = (0..100).map(|i| format!("B{i} = nec 4 {i}\n")).collect();
    let f = open(&many, false);
    assert_eq!((f.names().len(), f.remote.skipped), (96, 4));
}

#[test]
fn built_in_remotes() {
    for l in &LAYOUTS {
        let f = open(l.text, false);
        assert_eq!(f.remote.skipped, 0, "{}", l.name);
        let names = f.names();
        for (i, n) in names.iter().enumerate() {
            assert!(!names[..i].contains(n), "{}: {n} twice", l.name);
            assert!(!f.frames(n).is_empty());
        }
        assert!(names.len() >= 6, "{}", l.name);
        assert_eq!(f.remote.volume.is_some(), !l.name.starts_with("CD"), "{}", l.name);
    }
}

#[test]
fn search_sets() {
    let mut v = Vec::new();
    known(&mut Remote::new(), &mut Signal::new(), |c| v.push(c));
    let table: Vec<Code> = (0..Set::Known.count()).map(|i| Set::Known.code(i).unwrap()).collect();
    assert_eq!(table, v, "the table is the built-in remotes' power codes");
    let mut s = Signal::new();
    for set in Set::ALL {
        let codes: Vec<Code> = (0..set.count()).map(|i| set.code(i).unwrap()).collect();
        for (i, c) in codes.iter().enumerate() {
            c.encode(false, &mut s).unwrap();
            assert!(!codes[..i].contains(c), "{set:?}: {c:?} twice");
        }
        assert_eq!(set.code(set.count()), None);
        eprintln!("{set:?}: {} codes", codes.len());
    }
}

// ---- the deck ----

/// Run the deck, the jack's engine and the clock; returns the frames
/// received.
struct Bench {
    deck: Deck,
    engine: Engine<MAX_DURS>,
    demod: Demod,
    samples: u64,
}

impl Bench {
    fn new(text: &str) -> Bench {
        let mut deck = Deck::new();
        deck.buffer()[..text.len()].copy_from_slice(text.as_bytes());
        deck.open(text.len(), false).unwrap();
        let engine = Engine::new(48_000, Limits::UNMEASURED);
        Bench { deck, engine, demod: Demod::new(48_000), samples: 0 }
    }

    fn now(&self) -> u32 {
        (self.samples / 48) as u32
    }

    fn run(&mut self, ms: u32) {
        for _ in 0..ms {
            if self.deck.out() && self.engine.mode() == Mode::Off {
                self.deck.ended(self.now());
            }
            self.deck.poll(self.now()).unwrap();
            match self.deck.order() {
                Some(Order::Send { held }) => {
                    self.engine.key(self.deck.code(), held);
                    self.deck.sent();
                }
                Some(Order::Release) => self.engine.release_key(),
                Some(Order::Stop) => self.engine.stop(),
                None => {}
            }
            let mut b = [[0; 2]; 48];
            self.engine.render(&mut b);
            self.demod.push(&b);
            self.samples += 48;
        }
    }

    fn frames(&mut self) -> Vec<Frame> {
        self.demod.flush();
        let t = std::mem::take(&mut self.demod.train);
        decode(&t).into_iter().map(|f| f.unwrap()).collect()
    }
}

const FILE: &str = "Power = nec 4 8\nTV = rc5 0 12\nHigh = raw 56000: 500 500 500 20000\n\
                    Heat = raw 36000: 889 889 889 889 1778 90000\nmacro All = TV, 300 ms, Power, TV\n";

#[test]
fn press_hold_release() {
    let mut b = Bench::new(FILE);
    // A tap: once.
    b.deck.press(0, b.now()).unwrap();
    assert_eq!(b.deck.last(), "NEC 4 8");
    b.run(20);
    b.deck.release();
    b.run(200);
    assert!(!b.deck.active());
    assert_eq!(b.frames(), [POWER]);
    // Held for a second: the frame and its repeats, every 108 ms.
    b.deck.press(0, b.now()).unwrap();
    b.run(1000);
    b.deck.release();
    b.run(200);
    let f = b.frames();
    assert_eq!(f.len(), 10);
    assert_eq!((f[0], f[9]), (POWER, Frame::NecRepeat));
    // The toggle bit changes with every press, not with the repeats.
    let mut toggles = Vec::new();
    for _ in 0..3 {
        b.deck.press(1, b.now()).unwrap();
        b.run(150);
        b.deck.release();
        b.run(200);
        let f = b.frames();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0], f[1]);
        let Frame::Rc5 { toggle, .. } = f[0] else { panic!() };
        toggles.push(toggle);
    }
    assert_eq!(toggles, [toggles[0], !toggles[0], toggles[0]]);
    // A key held for ever is let go of.
    b.deck.press(0, b.now()).unwrap();
    b.run(20_200);
    assert!(!b.deck.active());
}

/// What the output is told: a code until it has it, a key let go of before
/// that makes it a tap; one press after another needs no stop.
#[test]
fn orders() {
    let mut d = Bench::new(FILE).deck;
    assert_eq!(d.order(), None);
    d.press(0, 0).unwrap();
    assert_eq!(d.order(), Some(Order::Send { held: true }));
    d.release();
    // The output was not ready: again, once now.
    assert_eq!(d.order(), Some(Order::Send { held: false }));
    d.sent();
    assert!(d.out() && d.order().is_none());
    d.press(1, 0).unwrap();
    assert_eq!(d.order(), Some(Order::Send { held: true }));
    d.sent();
    d.release();
    assert_eq!((d.order(), d.order()), (Some(Order::Release), None));
    d.stop();
    assert_eq!((d.order(), d.order()), (Some(Order::Stop), None));
    // Stopped before the output had it: nothing to stop.
    d.press(0, 0).unwrap();
    d.stop();
    assert_eq!(d.order(), None);
    // A refused code still ends the one before.
    d.press(0, 0).unwrap();
    d.sent();
    d.press(2, 0).unwrap_err();
    assert_eq!(d.order(), Some(Order::Stop));
}

#[test]
fn carriers_out_of_reach_say_so() {
    let mut b = Bench::new(FILE);
    assert_eq!(b.deck.press(2, 0), Err(SendError::Carrier(56_000)));
    assert!(!b.deck.active());
    assert!(b.deck.press(99, 0).is_err());
}

#[test]
fn macros() {
    let mut b = Bench::new(FILE);
    b.deck.press(4, b.now()).unwrap();
    assert_eq!(b.deck.running(), Some(4));
    let start = b.now();
    while b.deck.active() {
        b.run(1);
        assert!(b.now() - start < 5000);
    }
    // 114 + 100, 300 pause, 108 + 100, 114 + 100 ms.
    let took = b.now() - start;
    assert!(took.abs_diff(114 + 108 + 114 + 300 + 3 * STEP_PAUSE) < 20, "{took}");
    let f = b.frames();
    assert!(matches!(f[0], Frame::Rc5 { function: 12, .. }));
    assert_eq!(f[1], POWER);
    assert!(matches!(f[2], Frame::Rc5 { function: 12, .. }));
    // Stopped in the middle.
    b.deck.press(4, b.now()).unwrap();
    b.run(150);
    b.deck.stop();
    b.run(1000);
    assert_eq!(b.frames().len(), 1);
}

#[test]
fn searching() {
    let mut b = Bench::new(FILE);
    b.deck.search_start(Set::Known, 500, b.now());
    // Stopped in the pause after Sony's second frame (the third would begin
    // in the engine's ramp down).
    b.run(1280);
    b.deck.stop();
    b.run(300);
    // Samsung 108 ms + 500, NEC 108 + 500, Sony.
    let f = b.frames();
    assert_eq!(f[..2], [Frame::Samsung([7, 7, 2, 0xFD]), POWER]);
    assert_eq!(b.deck.search.index, 2);
    assert_eq!(b.deck.search_code(), Some(Code::new(Protocol::Sirc12, 1, None, 21)));
    // Back one, by hand.
    b.deck.search_step(-1, b.now()).unwrap();
    b.run(200);
    assert_eq!(b.frames(), [POWER]);
    // Goes on where it was, ends at the end.
    b.deck.search_start(Set::Known, 100, b.now());
    b.run(4000);
    assert!(!b.deck.active());
    assert_eq!(b.deck.search.index, Set::Known.count() - 1);
}

#[test]
fn favourites_round_trip() {
    let mut b = Bench::new(FILE);
    let mut fav = Vec::new();
    for i in [0, 1, 3] {
        fav.extend_from_slice(b.deck.favourite(i, "Den = TV").unwrap());
    }
    assert_eq!(b.deck.favourite(4, "Den"), None, "a macro");
    fav.extend_from_slice(b.deck.favourite_found("Found").unwrap());
    let text = String::from_utf8(fav).unwrap();
    assert!(text.starts_with("Power · Den - TV = nec 4 8\nTV · Den - TV = rc5 0 12\nHeat · Den - TV = raw"));
    let mut c = Bench::new(&text);
    for i in [0, 1, 3] {
        let (x, y) = (b.deck.button(i).unwrap().kind, c.deck.button([0, 1, 9, 2][usize::from(i)]).unwrap());
        let (mut p, mut q) = (Signal::new(), Signal::new());
        encode(b.deck.text(), x, false, &mut p).unwrap();
        encode(c.deck.text(), y.kind, false, &mut q).unwrap();
        assert_eq!(p, q);
    }
    // Take out the middle one, then all.
    c.deck.remove(1).unwrap();
    assert_eq!(c.deck.remote().buttons().len(), 3);
    assert_eq!(c.deck.name(1), "Heat · Den - TV");
    c.deck.remove(2).unwrap();
    c.deck.remove(0).unwrap();
    assert_eq!(c.deck.remove(0), Err(LoadError::NoButtons));
    assert!(c.deck.text().is_empty());
    assert!(matches!(b.deck.button(4).unwrap().kind, Kind::Macro(_)));
}

/// The RAM the app needs while it is open (05 §7.18 "as built").
#[test]
fn sizes() {
    eprintln!("Deck {} B, Remote {} B", size_of::<Deck>(), size_of::<Remote>());
    assert!(size_of::<Deck>() <= 25 * 1024);
}

/// Bug (2026-12-25, fuzzing `ir_file`): a favourite of a button named like
/// a CSV line ("P,Panasonic,128,0,60") or like the start of a LIRC file was
/// read back as that format, and the favourites were gone from the screen.
#[test]
fn regress_favourite_named_like_another_format() {
    for name in ["P,Panasonic,128,0,60", "begin remote", "0000 006D"] {
        let f = open(&format!("{name} = samsung 7 17\n"), false);
        assert_eq!(f.names(), [name]);
        assert_eq!(f.frames(name), [Frame::Samsung([7, 7, 17, 238])]);
    }
}
