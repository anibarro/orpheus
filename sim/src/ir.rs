//! The simulator's IR remote back end (M18, JACK-2, 05 §7.18): the state
//! the screens use, its card files (`orpheus_apps::ir::card` over the
//! simulated card, as the firmware's card task would run it), and in
//! place of the jack an IR adapter with a receiver in front of it: the
//! samples of `Deck::render` go through `orpheus_ir::receiver`, which
//! finds the marks and decodes the frames.
//!
//! Script hooks (`set:`): `irdemo=1` puts example remotes into `/IR/`;
//! `irclear=1` forgets what was received; `goto:Ir` opens the app (until
//! the jack tools have a row for it).

use orpheus_apps::ir::{Focus, IrRequest, IrState, card};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_ir::receiver::{Demod, FRAME_GAP, Frame, decode_frame};

use crate::media::Media;

/// Samples a millisecond.
const PER_MS: usize = 48;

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
    pub state: Box<IrState>,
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
    /// Samples given to the jack.
    pub samples: u64,
    ms: u64,
}

impl Default for SimIr {
    fn default() -> Self {
        SimIr {
            state: Box::new(IrState::new()),
            demod: Demod::new(48_000),
            seen: Vec::new(),
            unknown: Vec::new(),
            carrier: 0.0,
            unbalanced: 0,
            samples: 0,
            ms: 0,
        }
    }
}

impl SimIr {
    pub fn request(&mut self, media: &mut Media, r: IrRequest) {
        block_on(card::run(media.volume(), &mut self.state, r));
    }

    pub fn focus(&mut self, f: Focus) {
        match f {
            Focus::Here => {}
            Focus::Under => self.state.deck.release(),
            // The memory goes back, as on the player.
            Focus::Away => {
                if self.state.source.is_some() || self.state.result.is_some() {
                    *self.state = IrState::new();
                }
            }
        }
    }

    /// Whether the jack is the IR remote's: the music waits.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.state.deck.active()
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

    /// Let `ms` pass; `true` when the screen has something new to show.
    pub fn advance(&mut self, ms: u64) -> bool {
        let mut new = false;
        for _ in 0..ms {
            self.ms += 1;
            new |= self.state.poll(self.ms as u32);
            if self.state.deck.sending() {
                let mut b = [[0i16; 2]; PER_MS];
                self.state.deck.render(&mut b);
                self.demod.push(&b);
                self.samples += PER_MS as u64;
                self.listen(false);
                if !self.state.deck.sending() {
                    self.listen(true);
                    self.carrier = self.demod.carrier();
                    self.unbalanced += self.demod.unbalanced;
                    self.demod = Demod::new(48_000);
                }
            }
        }
        // The end of a code is news too.
        new | self.state.poll(self.ms as u32)
    }

    /// The frames decoded (panics on one that was not: tests).
    #[must_use]
    pub fn frames(&self) -> Vec<Frame> {
        self.seen.iter().map(|&(t, f)| f.unwrap_or_else(|| panic!("undecoded frame at {t} ms"))).collect()
    }

    /// `set:irdemo=1`.
    pub fn add_demo(&mut self, media: &mut Media) -> bool {
        let vol = media.volume();
        let _ = block_on(vol.create_dir("/IR"));
        let ok = DEMO.iter().all(|(name, text)| {
            let Ok(mut f) = block_on(vol.open(&format!("/IR/{name}"), OpenMode::Truncate)) else {
                return false;
            };
            block_on(vol.write(&mut f, text.as_bytes())).is_ok() && block_on(vol.close(f)).is_ok()
        });
        ok && block_on(vol.flush()).is_ok()
    }

    /// `set:irclear=1`.
    pub fn clear(&mut self) {
        self.seen.clear();
        self.unknown.clear();
        self.samples = 0;
    }
}
