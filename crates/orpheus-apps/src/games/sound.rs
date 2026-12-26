//! The games' sounds (GAME-SND, 05 §7.13; feature `game-sound`): which
//! effect belongs to what a game did, the three settings every game shares
//! and what the service is asked. The effects themselves and their mixing
//! are `orpheus_dsp::effects`.
//!
//! [`Sounds`] collects what one key or one tick did (a game may run eight
//! logic steps in a tick) and [`Sounds::play`] sends it off once. Without
//! the feature it is empty and every call vanishes.

use orpheus_games::{Session, blocks, solitaire, tiles};

#[cfg(feature = "game-sound")]
pub use orpheus_dsp::effects::{Effect, VOLUMES};

#[cfg(feature = "game-sound")]
use crate::settings::{Choice, Setting, Unit, c, r, t};
#[cfg(feature = "game-sound")]
use crate::strings::Str;

/// The music stays lowered this long after the last tick of a game that
/// runs by itself …
pub const KEEP_TICK_MS: u16 = 1000;
/// … and this long after the last key of one that waits for the player
/// (4096).
pub const KEEP_KEY_MS: u16 = 10_000;

/// The stored word of the three settings.
#[cfg(feature = "game-sound")]
const W: u16 = 0x0ED0;
#[cfg(feature = "game-sound")]
const LEVELS: &[Choice] = &[Choice::S(Str::Low), Choice::S(Str::Medium), Choice::S(Str::High)];

/// The settings every game shares, in the order of the pause menu's
/// Sounds.
#[cfg(feature = "game-sound")]
pub const SETTINGS: [Setting; 3] = [
    t(0x0EC1, Str::GameEffects, 1).packed(W, 0, 1),
    c(0x0EC2, Str::KeysVolume, LEVELS, 1).packed(W, 1, 2),
    t(0x0EC3, Str::GameLowerMusic, 0).packed(W, 3, 1),
];

/// [`SETTINGS`] and their stored word (its default: theirs).
#[cfg(feature = "game-sound")]
pub(super) const PART: [Setting; 4] = {
    let mut v = 0;
    let mut i = 0;
    while i < SETTINGS.len() {
        if let Some((_, shift, _)) = SETTINGS[i].pack {
            v |= SETTINGS[i].default << shift;
        }
        i += 1;
    }
    [SETTINGS[0], SETTINGS[1], SETTINGS[2], r(W, Str::GameSounds, i16::MIN, i16::MAX, 1, Unit::None, v)]
};

/// What sounds for what a key or a tick did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Sounds {
    /// A bit per [`Effect`].
    #[cfg(feature = "game-sound")]
    bits: u32,
}

/// The names used below, without the feature too.
#[cfg(not(feature = "game-sound"))]
#[derive(Clone, Copy)]
enum Effect {
    Slide,
    Join,
    Land,
    Drop,
    Rows,
    FourRows,
    Level,
    Card,
    Refused,
    #[cfg(feature = "bricks")]
    Bounce,
    #[cfg(feature = "bricks")]
    Knock,
    #[cfg(feature = "bricks")]
    Brick,
    #[cfg(feature = "bricks")]
    Power,
    #[cfg(feature = "bricks")]
    Lost,
    #[cfg(feature = "salvo")]
    Fire,
    #[cfg(feature = "salvo")]
    Boom,
    Won,
    Over,
}

impl Sounds {
    #[inline(always)]
    fn add(&mut self, e: Effect, when: bool) {
        #[cfg(feature = "game-sound")]
        if when {
            self.bits |= e.bit();
        }
        #[cfg(not(feature = "game-sound"))]
        let _ = (e, when);
    }

    /// A bit per effect.
    #[cfg(feature = "game-sound")]
    #[must_use]
    pub fn bits(self) -> u32 {
        self.bits
    }

    /// Blocks: a piece came to rest; `level` is the level before.
    pub fn blocks(&mut self, out: &blocks::StepOut, level: u8, b: &blocks::Blocks) {
        if let Some(l) = out.lock {
            self.add(Effect::Drop, l.hard);
            self.add(Effect::Land, !l.hard);
            self.add(Effect::Rows, (1..4).contains(&l.cleared));
            self.add(Effect::FourRows, l.cleared >= 4);
        }
        self.add(Effect::Level, b.level() > level);
    }

    /// 4096: a slide.
    pub fn tiles(&mut self, out: &tiles::TilesOut, t: &tiles::Tiles) {
        if let tiles::TilesOut::Moved(m) = out {
            self.add(Effect::Join, m.merges > 0);
            self.add(Effect::Slide, m.merges == 0);
            self.add(Effect::Won, t.phase() == tiles::Phase::Won);
        }
    }

    /// Solitaire: cards moved, or may not go there.
    pub fn solitaire(&mut self, out: solitaire::SolOut) {
        self.add(Effect::Card, matches!(out, solitaire::SolOut::Moved | solitaire::SolOut::Undone));
        self.add(Effect::Refused, out == solitaire::SolOut::Refused);
    }

    #[cfg(feature = "salvo")]
    pub fn salvo(&mut self, out: &orpheus_games::salvo::SalvoOut) {
        self.add(Effect::Fire, out.fired);
        self.add(Effect::Boom, out.exploded);
    }

    #[cfg(feature = "bricks")]
    pub fn bricks(&mut self, out: &orpheus_games::bricks::StepOut) {
        self.add(Effect::Bounce, out.paddle);
        self.add(Effect::Knock, out.hits > 0);
        self.add(Effect::Brick, out.broke > 0);
        self.add(Effect::Power, out.caught.is_some());
        self.add(Effect::Lost, out.lost && !out.ended);
        self.add(Effect::Level, out.cleared);
    }

    /// The game ended: won (its goal met, a human first in Salvo) or over.
    pub fn end(&mut self, s: &Session) {
        let won = match s {
            Session::Blocks(b) => b.phase() == blocks::Phase::Done,
            Session::Solitaire(s) => s.won(),
            #[cfg(feature = "salvo")]
            Session::Salvo(s) => s.human_result().is_some_and(|r| r.1),
            _ => false,
        };
        self.add(Effect::Won, won);
        self.add(Effect::Over, !won);
    }

    /// Send it off, at the settings' volume, unless they say no effects.
    #[inline(always)]
    pub fn play<S: super::GamesService + crate::services::SettingsService + ?Sized>(self, svc: &mut S) {
        #[cfg(feature = "game-sound")]
        if self.bits != 0 && svc.setting(super::id::EFFECTS) != 0 {
            let volume = u8::try_from(svc.setting(super::id::EFFECTS_VOLUME)).unwrap_or(1).min(2);
            svc.game_effects(self.bits, volume);
        }
        #[cfg(not(feature = "game-sound"))]
        let _ = svc;
    }
}

/// A game is being played: the music is lowered for the next `ms` if the
/// settings say so (0: not any more).
#[inline(always)]
pub fn playing<S: super::GamesService + crate::services::SettingsService + ?Sized>(svc: &mut S, ms: u16) {
    #[cfg(feature = "game-sound")]
    if svc.setting(super::id::LOWER_MUSIC) != 0 {
        svc.game_lowers_music(ms);
    }
    #[cfg(not(feature = "game-sound"))]
    let _ = (svc, ms);
}

#[cfg(all(test, feature = "game-sound"))]
mod tests {
    use super::*;
    use orpheus_games::{Button, Input};

    fn bits(f: impl FnOnce(&mut Sounds)) -> u32 {
        let mut s = Sounds::default();
        f(&mut s);
        s.bits()
    }

    #[test]
    fn blocks_sounds() {
        let cfg = blocks::Config::DEFAULT;
        let mut b = blocks::Blocks::new(cfg, 1);
        let out = b.input(Input::Press(Button::Left));
        assert_eq!(bits(|s| s.blocks(&out, 1, &b)), 0, "the keys have their click");
        b.input(Input::Press(Button::Down));
        let out = b.input(Input::Long(Button::Down));
        assert!(out.lock.is_some());
        assert_eq!(bits(|s| s.blocks(&out, 1, &b)), Effect::Drop.bit());
        let at = out.lock.unwrap().at;
        let locked =
            |cleared, hard| blocks::StepOut { lock: Some(blocks::Lock { at, cleared, hard }), ended: false };
        assert_eq!(bits(|s| s.blocks(&locked(0, false), 1, &b)), Effect::Land.bit());
        assert_eq!(bits(|s| s.blocks(&locked(3, false), 1, &b)), Effect::Land.bit() | Effect::Rows.bit());
        assert_eq!(bits(|s| s.blocks(&locked(4, true), 1, &b)), Effect::Drop.bit() | Effect::FourRows.bit());
        assert_eq!(bits(|s| s.blocks(&blocks::StepOut::default(), 0, &b)), Effect::Level.bit());
        assert_eq!(bits(|s| s.end(&Session::Blocks(b))), Effect::Over.bit());
    }

    #[test]
    fn tiles_and_solitaire_sounds() {
        let slide = |cells: &[u8], goal| {
            let mut t = tiles::Tiles::from_cells(tiles::Config { goal, ..tiles::Config::DEFAULT }, 3, cells);
            let out = t.input(Input::Press(Button::Left));
            bits(|s| s.tiles(&out, &t))
        };
        let row = |a: [u8; 4]| {
            let mut c = [0u8; 16];
            c[..4].copy_from_slice(&a);
            c
        };
        assert_eq!(slide(&row([0, 1, 0, 0]), 12), Effect::Slide.bit());
        assert_eq!(slide(&row([1, 1, 0, 0]), 12), Effect::Join.bit());
        assert_eq!(slide(&row([1, 2, 0, 0]), 12), 0, "nothing moved");
        assert_eq!(slide(&row([10, 10, 0, 0]), 11), Effect::Join.bit() | Effect::Won.bit());
        use solitaire::SolOut;
        assert_eq!(bits(|s| s.solitaire(SolOut::Cursor)), 0);
        assert_eq!(bits(|s| s.solitaire(SolOut::Moved)), Effect::Card.bit());
        assert_eq!(bits(|s| s.solitaire(SolOut::Refused)), Effect::Refused.bit());
    }

    #[cfg(feature = "bricks")]
    #[test]
    fn bricks_sounds() {
        use orpheus_games::bricks::{Bricks, Config};
        let mut b = Bricks::new(Config::DEFAULT, 5);
        b.input(Input::Press(Button::Ok));
        let mut heard = 0;
        for _ in 0..60 * 60 {
            let out = b.step();
            heard |= bits(|s| s.bricks(&out));
            if b.ended() {
                break;
            }
        }
        // A served ball meets bricks and comes down (on the paddle or
        // past it).
        assert_ne!(heard & Effect::Brick.bit(), 0);
        assert_ne!(heard & (Effect::Bounce.bit() | Effect::Lost.bit()), 0);
        assert_eq!(heard & (Effect::Card.bit() | Effect::Boom.bit()), 0);
        // Straight down on the middle of the paddle.
        let mut b = Bricks::new(Config::DEFAULT, 5);
        let (x, w) = b.paddle();
        assert!(b.place_ball(0, x + i32::from(w) * 128 - 256, 100 * 256, 0, false, false));
        let bounced = (0..60).map(|_| bits(|s| s.bricks(&b.step()))).fold(0, |a, b| a | b);
        assert_eq!(bounced & Effect::Bounce.bit(), Effect::Bounce.bit());
        // The last ball is the end's own sound, not a lost one too.
        let last = orpheus_games::bricks::StepOut { lost: true, ended: true, ..Default::default() };
        assert_eq!(bits(|s| s.bricks(&last)), 0);
        let cleared = orpheus_games::bricks::StepOut { broke: 1, cleared: true, ..Default::default() };
        assert_eq!(bits(|s| s.bricks(&cleared)), Effect::Brick.bit() | Effect::Level.bit());
    }

    /// The three share one stored word, each in bits of its own.
    #[test]
    fn packed_settings() {
        use super::super::id;
        use crate::settings::{SettingId, SettingsCache};
        let mut c = SettingsCache::new();
        let word = SettingId(W);
        assert_eq!(
            (c.get(word), c.get(id::EFFECTS), c.get(id::EFFECTS_VOLUME), c.get(id::LOWER_MUSIC)),
            (3, 1, 1, 0)
        );
        c.set(id::EFFECTS_VOLUME, 2);
        assert_eq!((c.get(word), c.get(id::EFFECTS), c.get(id::LOWER_MUSIC)), (5, 1, 0));
        c.set(id::LOWER_MUSIC, 1);
        c.set(id::EFFECTS, 0);
        assert_eq!((c.get(word), c.get(id::EFFECTS_VOLUME)), (12, 2));
    }
}
