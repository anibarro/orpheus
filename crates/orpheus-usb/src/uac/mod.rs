//! USB sound card (milestone M16, 06-connectivity §2.7): the USB Audio
//! Class 2.0 (high speed) and 1.0 (full speed, older hosts) device.
//!
//! **State (2026-12-25): host side only.** Whether the player's controller
//! can serve isochronous endpoints at all is not measured yet (U-USB-12,
//! `docs/status-inbox/UAC-0-device.md`). Nothing in here depends on the
//! answer: this is the class and its arithmetic, tested on the host.
//!
//! * [`Card`]: what the device offers (class version, directions,
//!   feedback, notifications, media keys) and the four-FIFO budget;
//! * [`desc`]: descriptors through `embassy-usb`'s builder;
//! * [`request`]: every class request, against [`Controls`];
//! * [`class`]: the `embassy-usb` handler joining the two;
//! * [`feedback`]: the asynchronous feedback value;
//! * [`packet`]: the size of each capture packet;
//! * [`ring`]: the playback ring between packets and the DAC's DMA;
//! * [`convert`]: 16/24-bit samples between USB and the converters;
//! * [`adaptive`]: the resampler for a controller without feedback;
//! * [`keys`]: the HID consumer-control interface.
//!
//! Written from the specifications (USB 2.0; USB Audio Devices 1.0 and
//! 2.0, Audio Data Formats 1.0 and 2.0; HID 1.11); no other
//! implementation's code was used.

pub mod adaptive;
pub mod class;
pub mod convert;
pub mod desc;
pub mod feedback;
pub mod keys;
pub mod packet;
pub mod request;
pub mod ring;

/// The class version the device speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Version {
    /// USB Audio 2.0 at high speed: Linux, macOS, Windows 10 1703 and on.
    #[default]
    Uac2,
    /// USB Audio 1.0 at full speed: everything else.
    Uac1,
}

/// Sample width on the bus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Width {
    S16,
    /// 24 bits: in 4-byte slots, left-justified, in USB Audio 2.0 (whole
    /// words: the frame can be narrowed in place), packed in 3 bytes in
    /// 1.0 (full speed has no bytes to spare).
    S24,
}

impl Width {
    /// The alternate setting of each width.
    #[must_use]
    pub const fn alt(self) -> u8 {
        match self {
            Width::S16 => 1,
            Width::S24 => 2,
        }
    }
    /// The width of an alternate setting; `None`: stream closed (0) or
    /// unknown.
    #[must_use]
    pub const fn from_alt(alt: u8) -> Option<Width> {
        match alt {
            1 => Some(Width::S16),
            2 => Some(Width::S24),
            _ => None,
        }
    }
    /// Significant bits.
    #[must_use]
    pub const fn bits(self) -> u8 {
        match self {
            Width::S16 => 16,
            Width::S24 => 24,
        }
    }
    /// Bytes of one sample on the bus.
    #[must_use]
    pub const fn slot(self, v: Version) -> usize {
        match (self, v) {
            (Width::S16, _) => 2,
            (Width::S24, Version::Uac1) => 3,
            (Width::S24, Version::Uac2) => 4,
        }
    }
}

/// Playback sample rates (both PLL families; 96 kHz waits for U-AUD-2).
pub const PLAY_RATES: [u32; 2] = [44_100, 48_000];
/// Capture sample rates.
pub const CAPTURE_RATES: [u32; 2] = [16_000, 48_000];
/// Data FIFOs of the controller, so endpoints besides EP0 (06 §2.1).
pub const FIFOS: usize = 4;

/// Longest packet in frames: one more than 48 kHz needs in the packet
/// interval (1 ms at either speed).
pub const MAX_FRAMES: usize = 49;

/// What the sound card offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Card {
    pub version: Version,
    /// The computer's output plays on the player.
    pub playback: bool,
    /// Channels of the input the computer sees: 0 none, 1, or 2 (the mono
    /// microphone on both).
    pub capture: u8,
    /// Playback has the explicit feedback endpoint (asynchronous); without
    /// it the endpoint is adaptive and the player resamples
    /// ([`adaptive`]).
    pub feedback: bool,
    /// Volume and mute changes made on the player are told through the
    /// audio control interface's interrupt endpoint.
    pub notify: bool,
    /// The HID consumer-control interface.
    pub keys: bool,
}

/// What the controller can do, from UAC-0's measurements.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Abilities {
    /// Frame counter and feedback endpoint work (U-USB-12, U-USB-15).
    pub feedback: bool,
    /// Two interrupt endpoints can share a FIFO (U-USB-16).
    pub shared_interrupt: bool,
}

impl Card {
    /// The richest card the FIFOs carry for the wanted directions. The
    /// audio endpoints come first. Of the FIFOs left, the media keys get
    /// one before the notifications: the volume keys change the computer's
    /// volume through them, which comes back as a class request, so both
    /// sides agree without a notification; the reverse has no substitute
    /// for play/pause and next.
    #[must_use]
    pub const fn plan(version: Version, playback: bool, capture: u8, can: Abilities) -> Card {
        let feedback = playback && can.feedback;
        let capture = if capture > 2 { 2 } else { capture };
        let left = FIFOS - playback as usize - feedback as usize - (capture > 0) as usize;
        Card {
            version,
            playback,
            capture,
            feedback,
            keys: left >= 1,
            notify: left >= 2 || (left == 1 && can.shared_interrupt),
        }
    }

    /// Interrupt endpoints beyond the FIFO budget: the keys and the
    /// notifications take turns on one.
    #[must_use]
    pub const fn shares_interrupt(&self) -> bool {
        self.keys && self.notify && self.audio_endpoints() + 2 > FIFOS
    }

    const fn audio_endpoints(&self) -> usize {
        self.playback as usize + (self.playback && self.feedback) as usize + (self.capture > 0) as usize
    }

    /// FIFOs the card takes.
    #[must_use]
    pub const fn fifos(&self) -> usize {
        self.audio_endpoints() + self.keys as usize + self.notify as usize - self.shares_interrupt() as usize
    }

    /// Bytes of one frame in `dir` at `w`.
    #[must_use]
    pub const fn frame_bytes(&self, dir: Dir, w: Width) -> usize {
        let ch = match dir {
            Dir::Playback => 2,
            Dir::Capture => self.capture as usize,
        };
        ch * w.slot(self.version)
    }

    /// wMaxPacketSize of a data endpoint.
    #[must_use]
    pub const fn max_packet(&self, dir: Dir, w: Width) -> usize {
        MAX_FRAMES * self.frame_bytes(dir, w)
    }
}

/// A stream's direction, from the computer's side of the jack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Playback,
    Capture,
}

/// Endpoint addresses.
pub mod ep {
    pub const PLAY: u8 = 0x01;
    pub const FEEDBACK: u8 = 0x81;
    pub const CAPTURE: u8 = 0x82;
    pub const NOTIFY: u8 = 0x83;
    pub const KEYS: u8 = 0x84;
}

/// Entity ids of the audio function (terminals, units, clocks).
pub mod entity {
    /// Clock sources (USB Audio 2.0).
    pub const PLAY_CLOCK: u8 = 1;
    pub const CAPTURE_CLOCK: u8 = 2;
    /// Clock selector in front of the capture path: pin 1 the ADC's own
    /// clock, pin 2 the playback's (the "monitor" source records what is
    /// played, at its rate).
    pub const CAPTURE_SELECTOR: u8 = 3;
    /// Computer → feature unit → headphones.
    pub const PLAY_IN: u8 = 4;
    pub const PLAY_FEATURE: u8 = 5;
    pub const PLAY_OUT: u8 = 6;
    /// Microphone → feature unit → computer.
    pub const CAPTURE_IN: u8 = 7;
    pub const CAPTURE_FEATURE: u8 = 8;
    pub const CAPTURE_OUT: u8 = 9;
}

/// A volume control's range in 1/256 dB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Range {
    pub min: i16,
    pub max: i16,
    pub res: i16,
}

impl Range {
    /// The nearest value of the range (a request may ask for anything;
    /// `0x8000`, "silence", is the minimum).
    #[must_use]
    pub const fn snap(&self, v: i16) -> i16 {
        let v = if v < self.min {
            self.min
        } else if v > self.max {
            self.max
        } else {
            v
        };
        let steps = (v as i32 - self.min as i32 + self.res as i32 / 2) / self.res as i32;
        let v = self.min as i32 + steps * self.res as i32;
        if v > self.max as i32 { self.max } else { v as i16 }
    }
}

/// Playback volume: the DAC's digital volume, 0.375 dB a step, down to
/// −60 dB (code 31 of 191).
pub const PLAY_RANGE: Range = Range { min: -60 * 256, max: 0, res: 96 };
/// Capture gain around the microphone's default: the ADC's digital gain,
/// 0.526 dB (135/256) a step, steps 0–59 with the default at 40.
pub const CAPTURE_RANGE: Range = Range { min: -40 * 135, max: 19 * 135, res: 135 };

/// The DAC volume code (0xBF = 0 dB, 0.375 dB a step; 0 = off) for a
/// playback volume.
#[must_use]
pub const fn dac_code(volume: i16, mute: bool) -> u8 {
    if mute {
        return 0;
    }
    let v = PLAY_RANGE.snap(volume) as i32;
    (0xBF + v / 96) as u8
}

/// The ADC's digital gain step (0–59) for a capture gain; `default` is the
/// input's vendor default (40 for the microphone).
#[must_use]
pub const fn adc_step(gain: i16, default: u8) -> u8 {
    let v = CAPTURE_RANGE.snap(gain) as i32 / 135 + default as i32;
    if v < 0 {
        0
    } else if v > 59 {
        59
    } else {
        v as u8
    }
}

/// Volume (or gain) and mute of one direction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Level {
    /// 1/256 dB, on its [`Range`]'s grid.
    pub volume: i16,
    pub mute: bool,
}

/// Everything the class requests read and write. One copy, shared by the
/// USB side and the player's screen, so the two agree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Controls {
    pub play: Level,
    pub capture: Level,
    pub play_rate: u32,
    pub capture_rate: u32,
    /// Capture clock selector pin, 1 or 2.
    pub capture_clock: u8,
}

impl Default for Controls {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Controls {
    pub const DEFAULT: Controls = Controls {
        play: Level { volume: 0, mute: false },
        capture: Level { volume: 0, mute: false },
        play_rate: 48_000,
        capture_rate: 48_000,
        capture_clock: 1,
    };

    /// The rate the capture stream runs at.
    #[must_use]
    pub const fn effective_capture_rate(&self) -> u32 {
        if self.capture_clock == 2 { self.play_rate } else { self.capture_rate }
    }
}

/// What a class request (or the player) changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    PlayVolume,
    PlayMute,
    CaptureVolume,
    CaptureMute,
    PlayRate,
    CaptureRate,
    CaptureClock,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Abilities = Abilities { feedback: true, shared_interrupt: true };
    const FEW: Abilities = Abilities { feedback: true, shared_interrupt: false };

    #[test]
    fn four_fifos_are_never_exceeded_and_the_keys_come_first() {
        for can in [ALL, FEW, Abilities { feedback: false, shared_interrupt: false }] {
            for playback in [false, true] {
                for capture in 0..=3 {
                    let c = Card::plan(Version::Uac2, playback, capture, can);
                    assert!(c.fifos() <= FIFOS, "{c:?}");
                    assert!(c.keys, "{c:?}");
                    assert!(c.capture <= 2);
                }
            }
        }
        let c = Card::plan(Version::Uac2, true, 1, FEW);
        assert!(c.keys && !c.notify && c.feedback && !c.shares_interrupt());
        let c = Card::plan(Version::Uac2, true, 1, ALL);
        assert!(c.keys && c.notify && c.shares_interrupt() && c.fifos() == 4);
        // One direction only, or no feedback: room for both.
        let c = Card::plan(Version::Uac2, true, 0, FEW);
        assert!(c.keys && c.notify && !c.shares_interrupt());
        let c = Card::plan(Version::Uac2, true, 1, Abilities { feedback: false, ..FEW });
        assert!(c.keys && c.notify && !c.feedback);
    }

    #[test]
    fn packets_fit_the_endpoint_limits() {
        for version in [Version::Uac2, Version::Uac1] {
            let c = Card::plan(version, true, 2, ALL);
            for dir in [Dir::Playback, Dir::Capture] {
                for w in [Width::S16, Width::S24] {
                    let n = c.max_packet(dir, w);
                    // One 512-byte FIFO block holds a packet.
                    assert!(n <= 512, "{version:?} {dir:?} {w:?} {n}");
                    assert_eq!(n % c.frame_bytes(dir, w), 0);
                }
            }
        }
        assert_eq!(Card::plan(Version::Uac2, true, 1, ALL).max_packet(Dir::Playback, Width::S24), 392);
    }

    #[test]
    fn ranges_snap_to_their_grid() {
        for r in [PLAY_RANGE, CAPTURE_RANGE] {
            assert_eq!((i32::from(r.max) - i32::from(r.min)) % i32::from(r.res), 0);
            for v in i16::MIN..=i16::MAX {
                let s = r.snap(v);
                assert!(s >= r.min && s <= r.max);
                assert_eq!((i32::from(s) - i32::from(r.min)) % i32::from(r.res), 0);
                if v >= r.min && v <= r.max {
                    assert!((i32::from(s) - i32::from(v)).abs() <= i32::from(r.res) / 2 + 1);
                }
                assert_eq!(r.snap(s), s);
            }
        }
    }

    #[test]
    fn hardware_codes() {
        assert_eq!(dac_code(0, false), 0xBF);
        assert_eq!(dac_code(-96, false), 0xBE);
        assert_eq!(dac_code(i16::MIN, false), 0xBF - 160);
        assert_eq!(dac_code(0, true), 0);
        assert_eq!(adc_step(0, 40), 40);
        assert_eq!(adc_step(i16::MIN, 40), 0);
        assert_eq!(adc_step(i16::MAX, 40), 59);
        assert_eq!(adc_step(i16::MAX, 59), 59);
        assert_eq!(adc_step(i16::MIN, 25), 0);
    }
}
