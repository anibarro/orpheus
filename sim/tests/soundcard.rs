//! The USB sound card (UAC-4) with a fake computer (`sim/src/soundcard.rs`)
//! that sets the card by the real class requests.

use orpheus_apps::services::{PlaybackService, PlayerService, UsbMode};
use orpheus_apps::settings::id::USB_WHEN_CONNECTED;
use orpheus_apps::soundcard::{
    Info, MediaKey, Phase, Request, SoundCardService, VOLUME_STEPS, id, volume_level,
};
use orpheus_sim::AppSim;
use orpheus_sim::apps::Logged;
use orpheus_ui::event::Source;
use orpheus_usb::uac::{CAPTURE_RANGE, PLAY_RANGE, Version};

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

fn info(s: &AppSim) -> Info {
    s.sys.sound_card()
}

/// The notice read, a computer that plays and records, the card chosen in
/// the question.
const OPEN: &str = "set:0x1405=1 set:uachost=both set:usb=host wait:100 expect-screen:UsbConnect down*4 ok \
                    wait:200 expect-screen:SoundCard";

/// The first time, nothing is offered to the computer before the notice
/// about the jack is read; Back leaves it at that; read once, it does not
/// come again.
#[test]
fn the_notice_comes_first_and_once() {
    let mut s = sim("set:uachost=both set:usb=host wait:100 down*4 ok wait:500 expect-screen:SoundCard");
    assert_eq!(info(&s).phase, Phase::Off);
    assert!(!s.sys.log.contains(&Logged::Usb(UsbMode::Audio)));
    run(&mut s, "back wait:100 expect-screen:Home");
    assert_eq!((info(&s).phase, s.sys.settings.get(id::NOTICE_READ)), (Phase::Off, 0));
    run(&mut s, "goto:SoundCard wait:50 ok wait:200 expect-screen:SoundCard");
    assert_eq!(info(&s).phase, Phase::Active);
    assert!(s.sys.log.contains(&Logged::Usb(UsbMode::Audio)));
    assert!(s.sys.sound_card.keys.is_empty(), "the OK that read the notice is not a media key");
    run(&mut s, "back wait:50 down ok wait:100 goto:SoundCard wait:100");
    assert_eq!(info(&s).phase, Phase::Active, "no notice the second time");
}

/// "Always do this" and Settings › USB › When connected: the next computer
/// gets the card without a question.
#[test]
fn always_the_sound_card() {
    let mut s = sim("set:0x1405=1 set:uachost=ready set:usb=host wait:100 down*5 ok up ok wait:200");
    assert_eq!(s.sys.settings.get(USB_WHEN_CONNECTED), 5);
    run(
        &mut s,
        "expect-screen:SoundCard back wait:100 set:usb=off set:usb=host wait:200 expect-screen:SoundCard",
    );
    assert_eq!(info(&s).phase, Phase::Ready);
}

/// Offered before the cable is plugged in: connecting asks nothing.
#[test]
fn offered_before_the_computer_is_there() {
    let mut s = sim("set:0x1405=1 set:uachost=ready goto:SoundCard wait:200");
    assert_eq!(info(&s).phase, Phase::Waiting);
    run(&mut s, "set:usb=host wait:200 expect-screen:SoundCard");
    assert_eq!(info(&s).phase, Phase::Ready);
}

/// Music stops when the card starts: the output is the computer's.
#[test]
fn music_stops() {
    let mut s = sim("set:queue=takk wait:200");
    assert_eq!(s.sys.player().source, Source::Playing);
    run(&mut s, "set:0x1405=1 goto:SoundCard wait:200");
    assert_ne!(s.sys.player().source, Source::Playing);
}

/// The player's volume keys: the computer gets them, changes its volume and
/// sets the card's, so both agree. The player's own volume (for music) is
/// left alone.
#[test]
fn volume_keys_go_through_the_computer() {
    let mut s = sim(OPEN);
    let music = s.sys.volume;
    run(&mut s, "vol- vol- vol- wait:100");
    assert_eq!(s.sys.sound_card.keys, [MediaKey::VolumeDown; 3]);
    let v = info(&s).controls.play.volume;
    assert_eq!(v, -9 * 256, "the computer's steps of 3 dB");
    run(&mut s, "vol+ wait:100");
    assert_eq!(info(&s).controls.play.volume, -6 * 256);
    // With the screen off too.
    run(&mut s, "power wait:100 vol- wait:100");
    assert_eq!(info(&s).controls.play.volume, -9 * 256);
    assert_eq!(s.sys.volume, music);
}

/// A computer that ignores the volume keys: nothing changes by itself (it
/// was not double-stepped either), and Up and Down on the card's screen
/// still set the player's own volume over its whole range.
#[test]
fn a_computer_that_ignores_the_volume_keys() {
    let mut s = sim(&format!("set:uackeys=0 {OPEN}"));
    run(&mut s, "vol- vol- wait:100");
    assert_eq!(s.sys.sound_card.keys, [MediaKey::VolumeDown; 2]);
    assert_eq!(info(&s).controls.play.volume, 0);
    run(&mut s, "down wait:50");
    assert_eq!(volume_level(&info(&s).controls).0, VOLUME_STEPS - 1);
    run(&mut s, &format!("down*{VOLUME_STEPS} wait:50"));
    assert_eq!(info(&s).controls.play.volume, PLAY_RANGE.min);
    run(&mut s, &format!("up*{VOLUME_STEPS} wait:50"));
    assert_eq!(info(&s).controls.play.volume, 0);
    // Its mute too, from the menu: the key does nothing, the player's own
    // does.
    run(&mut s, "menu ok wait:50");
    assert!(!info(&s).controls.play.mute);
    run(&mut s, "menu down ok wait:50");
    assert!(info(&s).controls.play.mute);
}

/// Without a computer the volume keys must not fail either.
#[test]
fn volume_keys_without_a_computer() {
    let mut s = sim("set:0x1405=1 goto:SoundCard wait:100 vol- wait:50 down wait:50");
    assert_eq!(volume_level(&info(&s).controls).0, VOLUME_STEPS - 1);
    assert_eq!(s.sys.volume_step(1), (VOLUME_STEPS - 1, VOLUME_STEPS));
}

#[test]
fn media_keys_mute_gain() {
    let mut s = sim(OPEN);
    run(&mut s, "ok next prev wait:50");
    assert_eq!(s.sys.sound_card.keys, [MediaKey::PlayPause, MediaKey::Next, MediaKey::Previous]);
    run(&mut s, "menu ok wait:50");
    assert!(info(&s).controls.play.mute, "the computer muted");
    run(&mut s, "menu down*2 ok back wait:50");
    assert!(info(&s).controls.capture.mute);
    run(&mut s, "menu down*3 ok wait:50 down ok wait:50");
    assert_eq!(info(&s).controls.capture.volume, CAPTURE_RANGE.snap(-12 * 256), "the input gain's menu");
}

/// Back asks while the computer uses the card, and takes it away.
#[test]
fn back_takes_the_card_away() {
    let mut s = sim(OPEN);
    run(&mut s, "back wait:50 expect-screen:SoundCard back wait:50 expect-screen:SoundCard");
    assert_eq!(info(&s).phase, Phase::Active, "Cancel keeps it");
    run(&mut s, "back wait:50 down ok wait:100");
    assert_eq!(info(&s).phase, Phase::Off);
    assert_eq!(s.sys.log.last(), Some(&Logged::Usb(UsbMode::ChargeOnly)));
    // The volume keys are the player's again.
    let v = s.sys.volume;
    run(&mut s, "vol-");
    assert_eq!(s.sys.volume, v - 1);
}

mod settings_effects {
    use super::*;

    fn reopened(set: &str) -> AppSim {
        sim(&format!("{set} {OPEN}"))
    }

    /// Source (0x1401): the computer's input is the microphone's level, the
    /// radio's, or what is played.
    #[test]
    fn source() {
        let level =
            |v: i16| info(&reopened(&format!("set:0x1401={v} set:uaclevel=-6 set:uacmic=-40"))).input.bar[0];
        assert_eq!((level(0), level(2)), (-40, -6));
    }

    /// Channels (0x1402) and USB Audio version (0x1403): other descriptors,
    /// so a running card is set up again; the source and monitor are not
    /// worth that.
    #[test]
    fn what_reconnects() {
        let mut s = reopened("");
        assert_eq!((s.sys.sound_card.card().capture, s.sys.sound_card.version()), (1, Version::Uac2));
        assert_eq!(s.sys.sound_card.enumerations, 1);
        for (set, n) in [("0x1402=1", 2), ("0x1403=1", 3), ("0x1401=1", 3), ("0x1401=0", 3), ("0x1404=1", 3)]
        {
            run(&mut s, &format!("set:{set}"));
            s.sys.sound_card_request(Request::Apply);
            assert_eq!(s.sys.sound_card.enumerations, n, "{set}");
        }
        assert_eq!((s.sys.sound_card.card().capture, s.sys.sound_card.version()), (2, Version::Uac1));
    }

    /// Monitor (0x1404): the microphone only.
    #[test]
    fn monitor() {
        assert!(!reopened("").sys.sound_card.options.monitor);
        assert!(reopened("set:0x1404=1").sys.sound_card.options.monitor);
        assert!(!reopened("set:0x1404=1 set:0x1401=2").sys.sound_card.options.monitor);
    }
}

/// The shipping firmware has no sound card yet: neither the question nor
/// Settings › USB may offer it, and their other rows stay where they were.
#[test]
fn a_firmware_without_the_card_does_not_offer_it() {
    let mut s =
        sim("set:uacbuilt=0 set:usb=host expect-screen:UsbConnect down*4 ok up*3 ok expect-screen:Home");
    assert!(s.sys.log.contains(&Logged::Usb(UsbMode::FileTransfer)));
    assert_eq!(s.sys.settings.get(USB_WHEN_CONNECTED), 2, "the last row is still Always");
    // Six rows: the seventh step is back on the first, "When connected".
    run(&mut s, "prev ok down*8 ok expect-screen:SettingsGroup down*6 ok expect-screen:Choice");
}
