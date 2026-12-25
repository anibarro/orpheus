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

/// Now Playing › Levels shows the player's music (AU-6, merged with UAC-4):
/// it stops for the sound card, and the bars are at rest while the computer
/// plays (the card's own screen has its meters).
#[test]
fn levels_of_the_music_rest_under_the_sound_card() {
    let bars = |s: &AppSim| {
        let l = s.sys.levels();
        l.peak.iter().chain(&l.bands).map(|&x| u32::from(x)).sum::<u32>()
    };
    let mut s = sim("set:queue=takk set:track=1 wait:500");
    assert!(bars(&s) > 0);
    run(&mut s, OPEN);
    assert!(info(&s).phase != Phase::Off);
    assert_eq!((bars(&s), s.sys.media.state().source == Source::Playing), (0, false));
}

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
    /// radio's, or what is played; or there is none.
    #[test]
    fn source() {
        let level =
            |v: i16| info(&reopened(&format!("set:0x1401={v} set:uaclevel=-6 set:uacmic=-40"))).input.bar[0];
        assert_eq!((level(0), level(1), level(2), level(3)), (-40, -40, -6, -60));
        assert_eq!(reopened("set:0x1401=3").sys.sound_card.card().capture, 0);
    }

    /// Channels (0x1402) and USB Audio version (0x1403): other descriptors,
    /// so a running card is set up again; the source and monitor are not
    /// worth that.
    #[test]
    fn what_reconnects() {
        let mut s = reopened("");
        assert_eq!((s.sys.sound_card.card().capture, s.sys.sound_card.version()), (1, Version::Uac2));
        assert_eq!(s.sys.sound_card.enumerations, 1);
        for (set, n) in [
            ("0x1402=1", 2),
            ("0x1403=1", 3),
            ("0x1401=1", 3),
            ("0x1401=0", 3),
            ("0x1404=1", 3),
            ("0x1401=3", 4),
            ("0x1401=0", 5),
        ] {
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

/// The output and the microphone have one user at a time (06 §2.7): each
/// other sound of the player against the card, in both orders.
mod one_output {
    use super::*;
    use orpheus_apps::books::BooksService as _;
    use orpheus_apps::jack::JackService as _;
    use orpheus_apps::seq::SeqService as _;
    use orpheus_apps::services::{
        PlayerCmd, RadioRequest, RadioService as _, RecPhase, RecRequest, RecorderService as _,
        SettingsService as _, TapePhase, TapeRequest, ToolsService as _,
    };
    use orpheus_books::aloud::State;

    /// The card in use, then Home.
    const CARD: &str = "set:0x1405=1 set:uachost=both set:usb=host goto:SoundCard wait:200 goto:Home wait:50";
    const BOOK: &str = "set:books=on goto:Books wait:50 ok wait:50 expect-screen:Reader menu up ok wait:200";
    const TONE: &str =
        "set:jack=on set:0x121D=1 goto:JackTools ok wait:50 expect-screen:Generator ok wait:200";
    const ALARM: &str = "set:0x0d32=1 set:clock=06:59:59 set:clockrun=1 wait:2000 expect-screen:Alert";

    fn card() -> AppSim {
        let s = sim(CARD);
        assert_eq!(info(&s).phase, Phase::Active);
        s
    }

    /// The card is gone and the computer saw it unplugged.
    fn ended(s: &AppSim) {
        assert_eq!(info(s).phase, Phase::Off);
        assert_eq!(s.sys.log.last(), Some(&Logged::Usb(UsbMode::ChargeOnly)));
    }

    fn start_card(s: &mut AppSim) {
        run(s, "set:0x1405=1 set:uachost=both goto:SoundCard wait:300");
        assert!(info(s).phase.is_on());
    }

    /// Regression (2026-12-25): music played beside the computer in the
    /// simulator; on the player the request waited, and the music burst out
    /// when the card ended.
    #[test]
    fn regress_music_ends_the_card() {
        let mut s = card();
        run(&mut s, "set:queue=takk set:track=1");
        if s.sys.player().source != Source::Playing {
            s.sys.command(PlayerCmd::PlayPause);
        }
        run(&mut s, "wait:100");
        assert_eq!(s.sys.player().source, Source::Playing);
        ended(&s);
    }

    /// (The card ending the music: `music_stops`.) OK, Next and Prev with
    /// the screen off are the computer's, not a way to start the music.
    #[test]
    fn locked_keys_are_the_computers() {
        let mut s = sim(&format!("set:queue=takk wait:100 set:0x0404=2 {CARD} power wait:100 ok next prev"));
        assert_eq!(s.sys.sound_card.keys, [MediaKey::PlayPause, MediaKey::Next, MediaKey::Previous]);
        assert_eq!(info(&s).phase, Phase::Active);
        assert_ne!(s.sys.player().source, Source::Playing);
        run(&mut s, "power wait:50");
    }

    #[test]
    fn radio() {
        let mut s = card();
        s.sys.radio_request(RadioRequest::Start);
        run(&mut s, "wait:500");
        assert!(s.sys.radio.info().phase.is_on());
        ended(&s);
        start_card(&mut s);
        assert!(!s.sys.radio.info().phase.is_on(), "the card ends the radio");
    }

    /// The radio is the source: both go on, in either order, until another
    /// source is chosen.
    #[test]
    fn radio_as_the_source() {
        let mut s = sim(&format!("set:0x1401=1 {CARD}"));
        s.sys.radio_request(RadioRequest::Start);
        run(&mut s, "wait:500");
        assert!(s.sys.radio.info().phase.is_on() && info(&s).phase.is_on());
        s.sys.sound_card_request(Request::Stop);
        start_card(&mut s);
        assert!(s.sys.radio.info().phase.is_on());
        s.sys.set_setting(id::SOURCE, 0);
        s.sys.sound_card_request(Request::Apply);
        run(&mut s, "wait:500");
        assert!(!s.sys.radio.info().phase.is_on() && info(&s).phase.is_on());
    }

    /// Regression (2026-12-25): the card started over a running recording,
    /// both with the microphone. The recording ends, with its file.
    #[test]
    fn regress_a_recording_ends_for_the_card() {
        let mut s = card();
        s.sys.rec_request(RecRequest::Start);
        run(&mut s, "wait:1500");
        assert!(s.sys.recorder().phase.is_recording());
        ended(&s);
        start_card(&mut s);
        assert!(!s.sys.recorder().phase.is_recording());
        assert!(s.sys.rec.last_file.as_ref().is_some_and(|f| f.1 > 1000), "{:?}", s.sys.rec.last_file);
    }

    /// Looking at the Recorder's meters does not cost a call.
    #[test]
    fn the_recorders_meters_do_not() {
        let mut s = card();
        s.sys.rec_request(RecRequest::Arm);
        run(&mut s, "wait:200");
        assert_ne!(s.sys.recorder().phase, RecPhase::Recording);
        assert_eq!(info(&s).phase, Phase::Active);
    }

    /// The radio's tape, with the radio as the source (else the radio had
    /// ended one of them).
    #[test]
    fn tape() {
        const ON_AIR: &str =
            "set:0x0705=0 set:0x070A=2 set:clock=14:05:00 set:tapestation=on set:radio=101900";
        let mut s = sim(&format!("{ON_AIR} set:0x1401=1 goto:Radio wait:300 {CARD} wait:300"));
        assert!(info(&s).phase.is_on());
        s.sys.tape_request(TapeRequest::Start);
        run(&mut s, "wait:1000");
        assert_eq!(s.sys.tape().phase, TapePhase::Recording);
        ended(&s);
        start_card(&mut s);
        run(&mut s, "wait:3000");
        assert_eq!(s.sys.tape().phase, TapePhase::Off);
        assert!(s.sys.radio.info().phase.is_on());
    }

    /// Regression (2026-12-25, merge of UAC-4 and JACK-1, built apart): the
    /// signal generator and the computer had the jack at the same time.
    #[test]
    fn regress_the_jack_tools_and_the_card() {
        let mut s = card();
        run(&mut s, TONE);
        assert!(s.sys.jack.on());
        ended(&s);
        start_card(&mut s);
        assert!(!s.sys.jack.on());
        assert_eq!(s.sys.jack().mode, orpheus_apps::jack::JackState::OFF.mode);
    }

    /// The IR remote drives the jack: opened, it ends the card; the card,
    /// started, takes the output, and OK takes it back.
    #[test]
    fn the_ir_remote_and_the_card() {
        use orpheus_apps::ir::{IrService as _, Lease};
        let mut s = card();
        run(&mut s, "set:0x121D=1 goto:JackTools down*2 ok wait:50 expect-screen:IrList");
        assert!(s.sys.jack.on());
        assert_eq!(s.sys.ir_lease(), Lease::Here);
        ended(&s);
        // Its codes go out.
        run(&mut s, "down*3 ok wait:50 expect-screen:IrRemote ok wait:200");
        assert!(!s.sys.ir.frames().is_empty());
        // Started over it (the question when a computer is connected).
        s.sys.set_setting(id::NOTICE_READ, 1);
        s.sys.sound_card_request(Request::Start);
        run(&mut s, "set:irclear=1 wait:300");
        assert!(info(&s).phase.is_on());
        assert!(!s.sys.jack.on());
        assert_eq!(s.sys.ir_lease(), Lease::Lost);
        assert!(s.sys.ir.frames().is_empty(), "nothing goes out over the computer's sound");
        // Not before a key asks for it; then the card ends.
        run(&mut s, "ok wait:100");
        assert_eq!(s.sys.ir_lease(), Lease::Here);
        ended(&s);
        run(&mut s, "back*2 wait:50");
        assert!(!s.sys.jack.on());
    }

    /// Regression (2026-12-25, merge of UAC-4 and BOOK-3, built apart): a
    /// book was read over the computer's sound. Started, it ends the card;
    /// the card, started, holds the reading until it ends.
    #[test]
    fn regress_a_book_and_the_card() {
        let words = |s: &AppSim| s.a11y.as_ref().unwrap().speech.read_words.len();
        let mut s = card();
        run(&mut s, &format!("{BOOK} wait:1000"));
        assert_eq!(s.sys.reading().state(), State::Reading);
        assert!(words(&s) > 0);
        ended(&s);
        // Started over the book (the question when a computer is
        // connected; Home would end the reading).
        s.sys.set_setting(id::NOTICE_READ, 1);
        s.sys.sound_card_request(Request::Start);
        run(&mut s, "wait:200");
        let at = words(&s);
        run(&mut s, "wait:3000");
        assert_eq!(words(&s), at, "words over the computer's sound");
        s.sys.sound_card_request(Request::Stop);
        run(&mut s, "wait:3000");
        assert!(words(&s) > at, "the reading goes on");
    }

    #[test]
    fn sequencer() {
        let mut s = card();
        run(
            &mut s,
            "set:seq=on set:seqdemo=1 goto:Sequencer wait:50 ok wait:50 expect-screen:SeqGrid menu ok",
        );
        run(&mut s, "wait:100");
        assert!(s.sys.seq().seq.playing());
        ended(&s);
        s.sys.sound_card_request(Request::Start);
        run(&mut s, "wait:100");
        assert!(!s.sys.seq().seq.playing() && info(&s).phase.is_on());
    }

    /// An alarm: the card and its streams stay, the alarm sounds instead of
    /// the computer (`orpheus-usb`'s `an_alarm_takes_the_place_of_the_sound`).
    /// Started while one rings, the card does not end it.
    #[test]
    fn alarm() {
        let mut s = card();
        run(&mut s, ALARM);
        assert_eq!(info(&s).phase, Phase::Active);
        assert!(s.sys.tools().ringing().is_some());
        run(&mut s, "ok wait:100");
        assert_eq!(info(&s).phase, Phase::Active);
        let mut s = sim(&format!("set:0x1405=1 set:uachost=both set:usb=host wait:50 {ALARM}"));
        s.sys.sound_card_request(Request::Start);
        run(&mut s, "wait:100");
        assert!(s.sys.tools().ringing().is_some() && info(&s).phase.is_on());
    }

    /// After something ended the card, OK on its screen starts it again.
    #[test]
    fn started_again_from_its_screen() {
        let mut s = sim(OPEN);
        s.sys.radio_request(RadioRequest::Start);
        run(&mut s, "wait:200 expect-screen:SoundCard");
        assert_eq!(info(&s).phase, Phase::Off);
        run(&mut s, "ok wait:200");
        assert_eq!(info(&s).phase, Phase::Active);
        assert!(s.sys.sound_card.keys.is_empty());
    }
}

/// The microphone goes to a computer only while the player shows it, and
/// can be refused.
mod microphone {
    use super::*;
    use orpheus_ui::widgets::bars::MIC_BADGE;

    /// A computer records, the microphone hears -20 dBFS.
    const REC: &str = "set:0x1405=1 set:uacmic=-20 set:uachost=record set:usb=host goto:SoundCard wait:200";

    /// What the computer gets, dBFS.
    fn sent(s: &AppSim) -> i8 {
        info(s).input.bar[0]
    }

    /// The pixels of the status bar's microphone, or of the badge.
    fn icon(s: &AppSim) -> Vec<u16> {
        let r = MIC_BADGE;
        (r.y..r.y + r.h)
            .flat_map(|y| (90..128).map(move |x| usize::from(y as u16) * 128 + x))
            .map(|i| s.fb[i])
            .collect()
    }

    /// On every screen, full ones too, the icon is there while the computer
    /// records and gone after.
    #[test]
    fn shown_on_every_screen() {
        for screen in ["SoundCard", "Home", "Settings", "Recorder", "Files", "Charging"] {
            let mut s = sim(&format!("{REC} goto:{screen} wait:100"));
            assert!(s.shell.mic_shown(), "{screen}");
            assert_eq!(sent(&s), -20, "{screen}");
            let with = icon(&s);
            run(&mut s, "set:uachost=ready wait:100");
            assert!(!s.shell.mic_shown(), "{screen}");
            let without = icon(&s);
            assert_ne!(with, without, "{screen}");
            // Nothing of it stays behind.
            s.shell.invalidate();
            run(&mut s, "wait:40");
            assert_eq!(icon(&s), without, "{screen}");
        }
    }

    /// The screen off by the Power key: silence, until it is on again.
    #[test]
    fn silence_while_the_screen_is_off() {
        let mut s = sim(&format!("{REC} power wait:100"));
        assert!(!s.shell.gate.screen_on);
        assert_eq!(sent(&s), -60);
        assert!(info(&s).capture.is_some(), "the stream goes on, without gaps");
        run(&mut s, "power wait:100");
        assert_eq!(sent(&s), -20);
    }

    /// It does not go off by itself meanwhile; a computer that begins to
    /// record lights it.
    #[test]
    fn the_screen_is_lit_for_it() {
        let mut s = sim(&format!("set:timers=run set:0x0302=0 {REC}"));
        run(&mut s, "set:uachost=ready wait:8000");
        assert!(!s.shell.gate.screen_on, "off after 5 s with nothing recorded");
        run(&mut s, "set:uachost=record wait:40");
        assert!(s.shell.gate.screen_on);
        run(&mut s, "wait:30000");
        assert!(s.shell.gate.screen_on);
        assert_eq!(sent(&s), -20);
        run(&mut s, "set:uachost=play wait:8000");
        assert!(!s.shell.gate.screen_on, "only for the microphone");
    }

    /// Source › No input: the computer sees no microphone at all; Mute
    /// input: silence, and no icon.
    #[test]
    fn refused() {
        let mut s = sim(REC);
        assert_eq!(s.sys.sound_card.card().capture, 1);
        run(&mut s, "menu down*4 ok wait:50 down*3 ok wait:200");
        assert_eq!(s.sys.settings.get(id::SOURCE), 3);
        assert_eq!((s.sys.sound_card.card().capture, s.sys.sound_card.enumerations), (0, 2));
        assert_eq!((info(&s).capture, sent(&s)), (None, -60));
        assert!(!s.shell.mic_shown());
        let mut s = sim(REC);
        run(&mut s, "menu down*2 ok back wait:50");
        assert!(info(&s).controls.capture.mute && !s.shell.mic_shown());
    }

    /// The radio and the computer's own sound are no microphone: no icon,
    /// and they go on with the screen off.
    #[test]
    fn other_sources_need_no_icon() {
        for source in [1, 2] {
            let s =
                sim(&format!("set:0x1401={source} set:uaclevel=-20 {REC} set:uachost=both power wait:100"));
            assert!(!s.shell.mic_shown() && !s.shell.gate.screen_on);
            assert_eq!(sent(&s), -20, "source {source}");
        }
    }
}
