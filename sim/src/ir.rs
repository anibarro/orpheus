//! The simulator's IR remote back end (M18, JACK-2, 05 §7.18): the state
//! the screens use, its card files (`orpheus_apps::ir::card` over the
//! simulated card, as the firmware's card task would run it), and an IR
//! adapter in the jack with a receiver in front of it: what the jack
//! tools' engine (`jack.rs`) gives while a code goes out passes through
//! `orpheus_ir::receiver`, which finds the marks and decodes the frames.
//!
//! As on the player the state exists only while the output is kept for
//! codes, and is gone when something else takes it; card work takes until
//! the next step of the simulated time.
//!
//! Script hooks (`set:`): `irdemo=1` puts example remotes into `/IR/`;
//! `irclear=1` forgets what was received.

use orpheus_apps::ir::{IrRequest, IrState, Lease, card};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_ir::receiver::{Demod, FRAME_GAP, Frame, decode_frame};

use crate::jack::SimJack;
use crate::media::Media;

/// Example files for `/IR/`: one of each format.
pub const DEMO: [(&str, &str); 4] = [
    (
        "Living room.txt",
        "# The owner's own file\nname: Living room\nlayout: grid 2\n\
         TV = nec 4 8\nAmplifier = rc5 16 12\nLouder = rc5 16 16\nQuieter = rc5 16 17\n\
         volume: Louder, Quieter\n\
         Heater 21° = raw 38000 x1: 4400 4400 550 1600 550 550 550 1600 550 | 5200 4400 550 1600 550 20000\n\
         macro Film = TV, 1 s, Amplifier, 500 ms, Louder\nmacro Off = TV, Amplifier\n\
         Old lamp = raw 56000: 600 600 600 600 600 30000\n",
    ),
    (
        "Hi-fi.conf",
        "begin remote\n  name  HIFI\n  bits 16\n  flags SPACE_ENC|CONST_LENGTH\n  header 9000 4500\n\
         \x20 one 560 1690\n  zero 560 560\n  ptrail 560\n  repeat 9000 2250\n  pre_data_bits 16\n\
         \x20 pre_data 0x20DF\n  gap 108000\n  begin codes\n    KEY_POWER 0x10EF\n    KEY_VOLUMEUP 0x40BF\n\
         \x20   KEY_VOLUMEDOWN 0xC03F\n    KEY_MUTE 0x906F\n  end codes\nend remote\n",
    ),
    ("Lamp.csv", "functionname,protocol,device,subdevice,function\nOn,Sony12,1,-1,21\nDim,JVC,3,-1,20\n"),
    (
        "Pronto.hex",
        "Power\n5000 0073 0000 0001 0000 000C\nLearned: 0000 006D 0000 0003 00AB 00AB 0015 0040 0015 0300\n",
    ),
];

/// The app's back end.
pub struct SimIr {
    state: Option<Box<IrState>>,
    /// Card work asked for.
    work: Option<IrRequest>,
    /// Something else took the output.
    lost: bool,
    /// The receiver's front end.
    demod: Demod,
    /// Frames received since the start or `set:irclear`, `None` for one
    /// the decoder does not know; with the time each ended, ms.
    pub seen: Vec<(u64, Option<Frame>)>,
    /// Trains not decoded.
    pub unknown: Vec<Vec<(u32, u32)>>,
    /// The carrier of the last code, Hz.
    pub carrier: f64,
    /// Frames in which right was not −left.
    pub unbalanced: u64,
    /// The highest level on the left contact since `set:irclear`.
    pub peak: u16,
    /// Samples given to the jack.
    pub samples: u64,
    ms: u64,
}

impl Default for SimIr {
    fn default() -> Self {
        SimIr {
            state: None,
            work: None,
            lost: false,
            demod: Demod::new(48_000),
            seen: Vec::new(),
            unknown: Vec::new(),
            carrier: 0.0,
            unbalanced: 0,
            peak: 0,
            samples: 0,
            ms: 0,
        }
    }
}

impl SimIr {
    /// The state (panics without: tests).
    #[must_use]
    pub fn state(&self) -> &IrState {
        self.get().expect("the IR app is open")
    }

    /// The state, while the screens have it.
    #[must_use]
    pub fn get(&self) -> Option<&IrState> {
        self.state.as_deref().filter(|_| self.work.is_none())
    }

    pub fn get_mut(&mut self) -> Option<&mut IrState> {
        self.state.as_deref_mut().filter(|_| self.work.is_none())
    }

    #[must_use]
    pub fn lease(&self) -> Lease {
        match (self.lost, self.work, &self.state) {
            (true, ..) => Lease::Lost,
            (_, Some(_), _) => Lease::Coming,
            (_, _, Some(_)) => Lease::Here,
            _ => Lease::No,
        }
    }

    pub fn request(&mut self, r: IrRequest) {
        self.work = Some(r);
        self.lost = false;
    }

    /// The app was left.
    pub fn end(&mut self) {
        self.state = None;
        self.work = None;
        self.lost = false;
    }

    /// Whether anything goes on.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.get().is_some_and(|st| st.deck.active())
    }

    /// The card task's part: the state comes and goes with the output,
    /// card work. `true`: the screens have something new to show.
    pub fn serve(&mut self, media: &mut Media, jack: &mut SimJack) -> bool {
        if !jack.keep {
            // Something else has the output.
            if matches!(self.lease(), Lease::No | Lease::Lost) {
                return false;
            }
            self.end();
            self.lost = true;
            return true;
        }
        let Some(r) = self.work.take() else { return false };
        let st = self.state.get_or_insert_with(|| Box::new(IrState::new()));
        block_on(card::run(media.volume(), st, r));
        true
    }

    /// The marks received up to now, frame by frame.
    fn listen(&mut self, end: bool) {
        if end {
            self.demod.flush();
        }
        let train = &mut self.demod.train;
        while let Some(i) = train
            .iter()
            .position(|p| p.1 >= FRAME_GAP)
            .or((end && !train.is_empty()).then(|| train.len() - 1))
        {
            let f: Vec<_> = train.drain(..=i).collect();
            let d = decode_frame(&f);
            if d.is_none() {
                self.unknown.push(f);
            }
            self.seen.push((self.ms, d));
        }
    }

    /// The clock of [`SimIr::seen`] and of the deck, ms.
    #[must_use]
    pub fn now(&self) -> u32 {
        self.ms as u32
    }

    /// A step of the simulated time: what the jack gave in it.
    pub fn hear(&mut self, ms: u64, jack: &mut SimJack) {
        self.ms += ms;
        let b = jack.heard.replace(Vec::new()).unwrap_or_default();
        if b.is_empty() {
            return;
        }
        self.demod.push(&b);
        self.samples += b.len() as u64;
        self.peak = b.iter().map(|f| f[0].unsigned_abs()).fold(self.peak, u16::max);
        self.listen(false);
        if !jack.state().sounding {
            self.listen(true);
            self.carrier = self.demod.carrier();
            self.unbalanced += self.demod.unbalanced;
            self.demod = Demod::new(48_000);
        }
    }

    /// The frames decoded (panics on one that was not: tests).
    #[must_use]
    pub fn frames(&self) -> Vec<Frame> {
        self.seen.iter().map(|&(t, f)| f.unwrap_or_else(|| panic!("undecoded frame at {t} ms"))).collect()
    }

    /// `set:irdemo=1`.
    pub fn add_demo(media: &mut Media) -> bool {
        DEMO.iter().all(|(name, text)| Self::write_file(media, name, text))
    }

    /// Write a file into `/IR/`.
    pub fn write_file(media: &mut Media, name: &str, text: &str) -> bool {
        let vol = media.volume();
        let _ = block_on(vol.create_dir("/IR"));
        let Ok(mut f) = block_on(vol.open(&format!("/IR/{name}"), OpenMode::Truncate)) else {
            return false;
        };
        block_on(vol.write(&mut f, text.as_bytes())).is_ok()
            && block_on(vol.close(f)).is_ok()
            && block_on(vol.flush()).is_ok()
    }

    /// `set:irclear=1`.
    pub fn clear(&mut self) {
        self.seen.clear();
        self.unknown.clear();
        self.samples = 0;
        self.peak = 0;
    }
}
