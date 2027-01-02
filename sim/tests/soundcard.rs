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

/// The player cannot offer the card (no memory, damaged code): the screen
/// says so, no computer sees anything, and OK tries again.
#[test]
fn a_card_that_cannot_start_says_so() {
    let mut s = sim("set:uacbroken=1 set:0x1405=1 set:uachost=both goto:SoundCard wait:200");
    assert_eq!(info(&s).phase, Phase::Failed);
    assert!(!info(&s).phase.is_on() && info(&s).play.is_none() && info(&s).capture.is_none());
    run(&mut s, "ok wait:100 expect-screen:SoundCard");
    assert_eq!((info(&s).phase, s.sys.sound_card.enumerations), (Phase::Failed, 0));
    run(&mut s, "set:uacbroken=0 ok wait:200 expect-screen:SoundCard");
    assert_eq!((info(&s).phase, s.sys.sound_card.enumerations), (Phase::Waiting, 1));
    // Not offered, so the cable asks as it does anywhere.
    let mut s = sim("set:uacbroken=1 set:0x1405=1 goto:SoundCard wait:200 set:usb=host wait:200");
    run(&mut s, "expect-screen:UsbConnect");
    // Back leaves without a question while there is nothing to end.
    let mut s = sim("set:uacbroken=1 set:0x1405=1 goto:SoundCard wait:200 back wait:100");
    assert_eq!(info(&s).phase, Phase::Off);
    run(&mut s, "set:uacbroken=0 goto:SoundCard wait:200 expect-screen:SoundCard");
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

    /// The same over a tape or a recording: it asks first (UI-7).
    fn start_card_over_a_recording(s: &mut AppSim) {
        run(s, "set:0x1405=1 set:uachost=both goto:SoundCard wait:300");
        assert!(s.shell.dialog_open() && !info(s).phase.is_on(), "Stop recording?");
        run(s, "ok wait:300");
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
        start_card_over_a_recording(&mut s);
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
        start_card_over_a_recording(&mut s);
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
        // Its memory is the sound card's now: saved and closed.
        assert!(s.sys.studio().is_none() && info(&s).phase.is_on());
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

    fn texts(s: &AppSim) -> Vec<String> {
        s.a11y.as_ref().unwrap().speech.texts().into_iter().map(String::from).collect()
    }

    /// The screen reader speaks over the computer's sound (owner,
    /// 2026-12-25): the card and its streams stay, the computer is lowered,
    /// silenced or left as Music while speaking says, and nothing of the
    /// voice is in what the computer records. In the other order too: the
    /// card, started, does not silence the reader. The key click stays
    /// silent.
    #[test]
    fn screen_reader() {
        for (mode, low) in [(0, 16_462), (1, 0), (2, 65_536)] {
            let mut s = sim(&format!("set:0x0108=1 set:0x100D={mode} set:uacmic=-40 {CARD}"));
            let (clicks, recorded) = (s.sys.clicks, info(&s).input);
            run(&mut s, "set:0x1004=1 wait:9000 next wait:1500");
            assert_eq!(texts(&s).last().map(String::as_str), Some("Files, button, 2 of 13"));
            let sp = &s.a11y.as_ref().unwrap().speech;
            assert_eq!((sp.duck_min, sp.ducked > 16_000), (low, low < 65_536), "mode {mode}");
            assert_eq!(info(&s).phase, Phase::Active);
            assert_eq!((s.sys.clicks, info(&s).input), (clicks, recorded));
            assert_eq!(s.sys.speech_pauses, 0, "there is nothing to pause");
        }
        let mut s = sim("set:0x1004=1 wait:300");
        start_card(&mut s);
        run(&mut s, "wait:2000 set:usb=host wait:3000");
        let n = texts(&s).len();
        run(&mut s, "down wait:1000");
        assert_eq!(texts(&s)[n..], ["Output minus 2 dB, In use"]);
    }

    /// By ear alone, the screen dark: the card is found, used and stopped.
    /// Every step says where it led.
    #[test]
    fn stopped_by_ear_alone() {
        let mut s = sim(&format!("set:0x1004=1 set:timers=run set:0x0302=0 set:0x1401=3 {OPEN} wait:9000"));
        assert!(!s.shell.gate.screen_on);
        let mut step = |keys: &str, said: &str| {
            run(&mut s, &format!("{keys} wait:300"));
            assert_eq!(texts(&s).last().map(String::as_str), Some(said), "{keys}");
            assert!(!s.shell.gate.screen_on, "{keys}");
            info(&s).phase
        };
        const ASKED: &str = "Stop sound card?, dialog. The computer is using it. Stop, button, 2 of 2";
        step("back", ASKED);
        step("prev", "Cancel, button, 1 of 2");
        assert_eq!(step("ok", "Sound card. Output 0 dB, In use"), Phase::Active);
        step("back", ASKED);
        assert_eq!(step("ok", "Home. Music, button, 1 of 13"), Phase::Off);
        assert_eq!(s.sys.log.last(), Some(&Logged::Usb(UsbMode::ChargeOnly)));
    }

    /// An alarm over the computer: the reader says it.
    #[test]
    fn alarm_and_screen_reader() {
        let mut s = card();
        run(&mut s, &format!("set:0x1004=1 wait:1500 {ALARM} wait:500"));
        assert!(texts(&s).iter().any(|t| t.starts_with("Alarm. 07:00")), "{:?}", texts(&s));
        run(&mut s, "ok wait:500");
        assert_eq!(info(&s).phase, Phase::Active);
        assert!(s.sys.tools().ringing().is_none());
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
    use orpheus_ui::a11y::mic::{BEGAN, ENDED};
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

    /// The screen reader's settings; a card that waits for its computer.
    const READER: &str = "set:0x1004=1 set:0x1405=1 set:uacmic=-20 set:uachost=ready set:usb=host \
                          goto:SoundCard wait:12000";

    fn said(s: &AppSim) -> Vec<String> {
        s.a11y.as_ref().unwrap().speech.texts().into_iter().map(String::from).collect()
    }

    fn notices(s: &AppSim) -> Vec<String> {
        said(s).into_iter().filter(|t| t.contains("microphone")).collect()
    }

    /// The samples of speech since `from` that are not silence.
    fn sounded(s: &AppSim, from: usize) -> usize {
        s.a11y.as_ref().unwrap().speech.audio[from..].iter().filter(|&&x| x != 0).count()
    }

    /// With the screen reader on the icon is not enough (owner's rule: never
    /// recorded without the player plainly showing it): one sentence when it
    /// begins, on every screen, and one when it ends. The computer gets
    /// silence until the first has begun to sound.
    #[test]
    fn said_on_every_screen() {
        for screen in ["SoundCard", "Home", "Settings", "Recorder", "Files", "Charging"] {
            let mut s = sim(&format!("{READER} goto:{screen} wait:9000"));
            assert!(notices(&s).is_empty(), "{screen}");
            let from = s.a11y.as_ref().unwrap().speech.audio.len();
            run(&mut s, "set:uachost=record");
            let mut waited = 0;
            while sent(&s) == -60 {
                s.advance(10);
                waited += 10;
                assert!(waited < 500, "{screen}");
                assert!(sent(&s) == -60 || sounded(&s, from) > 0, "{screen}");
            }
            assert_eq!(notices(&s), [BEGAN], "{screen}");
            run(&mut s, "wait:20000");
            assert_eq!((notices(&s).len(), sent(&s)), (1, -20), "{screen}");
            run(&mut s, "set:uachost=ready wait:900");
            assert_eq!(notices(&s).len(), 1, "{screen}");
            run(&mut s, "wait:300");
            assert_eq!(notices(&s), [BEGAN, ENDED], "{screen}");
        }
    }

    /// Locked and dark, by the Power key or by the screen timers: said, and
    /// the screen lit as without the reader.
    #[test]
    fn said_with_the_screen_dark() {
        for dark in ["power wait:3000", "set:timers=run set:0x0302=0 set:0x1401=0 wait:12000"] {
            let mut s = sim(&format!("{READER} goto:Home wait:9000 {dark}"));
            assert!(!s.shell.gate.screen_on, "{dark}");
            run(&mut s, "set:uachost=record wait:600");
            assert_eq!((notices(&s), sent(&s)), (vec![BEGAN.to_string()], -20), "{dark}");
            // Dark again by hand: the computer gets silence, as without the
            // reader; the end is said all the same.
            s.shell.gate.screen_on = false;
            run(&mut s, "wait:3000");
            assert!(!s.shell.gate.screen_on && sent(&s) == -60, "{dark}");
            run(&mut s, "set:uachost=ready wait:1500");
            assert_eq!(notices(&s), [BEGAN, ENDED], "{dark}");
            assert!(!s.shell.gate.screen_on, "{dark}");
        }
    }

    /// A program that opens and closes the stream for ten minutes gets a
    /// dozen sentences at the most, and the last one is true.
    #[test]
    fn a_program_that_flaps_is_not_followed() {
        let mut s = sim(READER);
        for _ in 0..200 {
            run(&mut s, "set:uachost=record wait:1000 set:uachost=ready wait:2000");
        }
        assert!((2..=12).contains(&notices(&s).len()), "{}", notices(&s).len());
        assert!(said(&s).len() <= 14, "nor does the card's screen: {:?}", said(&s));
        run(&mut s, "wait:40000");
        assert_eq!(notices(&s).last().map(String::as_str), Some(ENDED));
    }

    /// A key cuts the sentence off: it comes again after what the key says.
    #[test]
    fn a_key_does_not_hide_it() {
        let mut s = sim(&format!("{READER} goto:Home wait:9000 set:uachost=record wait:300 next wait:5000"));
        assert_eq!(said(&s)[said(&s).len() - 3..], [BEGAN, "Files, button, 2 of 13", BEGAN]);
        run(&mut s, "wait:9000 next wait:5000");
        assert_eq!(notices(&s).len(), 2);
    }

    /// "Where am I" names it on every screen while it lasts, and only then.
    #[test]
    fn where_am_i_names_it() {
        for screen in ["SoundCard", "Home", "Settings", "Charging"] {
            let mut s = sim(&format!("{READER} set:uachost=record goto:{screen} wait:12000"));
            let n = said(&s).len();
            run(&mut s, "chord:back+ok:800 wait:9000");
            assert_eq!((said(&s)[n].as_str(), said(&s).len()), (BEGAN, n + 2), "{screen}: {:?}", said(&s));
            run(&mut s, "set:uachost=ready wait:9000");
            let n = said(&s).len();
            run(&mut s, "chord:back+ok:800 wait:1000");
            assert!(said(&s)[n..].iter().all(|t| t != BEGAN), "{screen}");
        }
    }

    /// The reader turned on in a recording says it after its own words, off
    /// it says nothing.
    #[test]
    fn the_reader_comes_on_in_a_recording() {
        let mut s = sim(&format!("{REC} wait:3000"));
        assert_eq!((said(&s).len(), sent(&s)), (0, -20));
        run(&mut s, "set:0x1004=1 wait:100");
        assert_eq!(sent(&s), -60);
        run(&mut s, "wait:9000");
        assert_eq!((notices(&s), sent(&s)), (vec![BEGAN.to_string()], -20));
        assert_eq!(said(&s)[0], "Screen reader on");
        run(&mut s, "set:0x1004=0 wait:100");
        assert_eq!(sent(&s), -20);
    }

    /// Muted, refused or not the microphone at all: nothing to say.
    #[test]
    fn nothing_said_without_the_microphone() {
        for source in [1, 2, 3] {
            let s = sim(&format!("set:0x1401={source} {READER} set:uachost=both wait:9000"));
            assert!(notices(&s).is_empty(), "source {source}");
        }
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

/// The reader's real speech over a real stream: the voice, the mixer, the
/// levels and the ring as the firmware joins them (`fw/firmware/src/
/// uac.rs`, `converters`), a computer whose clock is off, packets that come
/// up to 0.7 ms late and a card task that comes up to 1 ms late.
mod under_the_speech {
    use super::*;
    use orpheus_tts::mix::{Gains, Mixer, MusicMode, Q16_ONE, Source as Speech};
    use orpheus_usb::uac::Width;
    use orpheus_usb::uac::desk::{Desk, Voice};
    use orpheus_usb::uac::feedback::Feedback;
    use orpheus_usb::uac::ring::{FULL, Player};
    use std::cell::Cell;

    /// Samples at 16 kHz as the speech ring gives them.
    struct Said<'a>(&'a [i16]);
    impl Speech for Said<'_> {
        fn next(&mut self) -> Option<i16> {
            let (&x, rest) = self.0.split_first()?;
            self.0 = rest;
            Some(x)
        }
        fn sounding(&self) -> bool {
            !self.0.is_empty()
        }
        fn stopped(&mut self) -> bool {
            false
        }
        fn drop_stopped(&mut self) {}
    }

    struct Heard {
        /// Left, as the DAC converts it, before its volume.
        sound: Vec<i16>,
        /// The DAC's volume code by millisecond.
        dac: Vec<u8>,
        gaps: (u32, u32),
        lowest: i32,
    }

    /// Plays `said` from the first second on over a computer that sends
    /// `level`, the volumes' codes being `pc` and `own`.
    fn play(rate: u32, ppm: i64, pc: u8, own: u8, level: i16, mode: MusicMode, said: &[i16]) -> Heard {
        const LEN: usize = 1024;
        let mem: Vec<Cell<u32>> = (0..LEN).map(|_| Cell::new(0)).collect();
        let mut p = Player::new(&mem, 384);
        let (mut desk, mut fb) = (Desk::new(pc), Feedback::new(rate, 384));
        let (mut mixer, mut src) = (Mixer::new(rate), Said(said));
        let (mut under, mut dac) = (FULL, pc);
        let mut h = Heard { sound: Vec::new(), dac: Vec::new(), gaps: (0, 0), lowest: i32::MAX };
        let mut rng = 0x2545_F491u32;
        let mut late = |most: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            u64::from(rng) % most
        };
        let (mut at, mut acc) = (0u64, 0u64);
        let end = 1500 + said.len() as u64 / 16 + 1000;
        // (Time in µs, whether it is the card task's turn.)
        let mut turns: Vec<(u64, bool)> = (1..end).map(|ms| (ms * 1000 + late(700), false)).collect();
        turns.extend((1..end / 2).map(|k| (k * 2000 + 500 + late(1000), true)));
        turns.sort_unstable();
        let per_s = (i64::from(rate) + i64::from(rate) * ppm / 1_000_000) as u64;
        for (t, card) in turns {
            while at < t * per_s / 1_000_000 {
                h.sound.push(mem[at as usize % LEN].get() as u16 as i16);
                at += 1;
            }
            let pos = (at % LEN as u64) as u32;
            if !card {
                p.poll(pos);
                fb.update(((t / 1000) & 0x7FF) as u16, p.ring.played(), p.ring.fill());
                acc += u64::from(u32::from_le_bytes(fb.high_speed())) * 8;
                let n = (acc >> 16) as usize;
                acc &= 0xFFFF;
                p.packet(Version::Uac2, Width::S16, &level.to_le_bytes().repeat(2 * n));
                h.lowest = h.lowest.min(p.ring.fill());
                h.dac.push(dac);
                continue;
            }
            let speech = t > 1_000_000 && (src.sounding() || mixer.music_gain() != Q16_ONE);
            if let Some(more) = desk.wants()
                && speech
            {
                mixer.mix_i16(more, 1, Gains::over_computer(0, mode), &mut src);
                under = mixer.music_gain();
            }
            p.poll(pos);
            dac = desk.step(pc, own, if speech { Voice::Over(under) } else { Voice::Quiet }, &mut p);
            desk.lay(&mut p, None::<fn() -> i16>);
        }
        h.gaps = (p.dry, p.overfull);
        h
    }

    fn speech() -> Vec<i16> {
        let mut s = sim(&format!("set:0x1004=1 set:0x1005=6 {OPEN} wait:3000 back wait:6000"));
        s.a11y.as_mut().unwrap().speech.drain(20_000);
        s.a11y.unwrap().speech.audio
    }

    /// Not a packet is lost, whichever volume is the higher; the DAC is at
    /// the player's volume or above it while the reader speaks, and back at
    /// the computer's after.
    #[test]
    fn the_stream_has_no_gap() {
        let said = speech().repeat(4);
        assert!(said.len() > 20 * 16_000, "{}", said.len());
        for rate in [44_100, 48_000] {
            for ppm in [-500, 0, 500] {
                for (pc, own) in [(191, 131), (91, 171), (0, 171)] {
                    let h = play(rate, ppm, pc, own, 12_000, MusicMode::Lower, &said);
                    assert_eq!(h.gaps, (0, 0), "{rate} {ppm} {pc}/{own}");
                    assert!(h.lowest > 300, "{rate} {ppm} {pc}/{own}: {}", h.lowest);
                    let mid = h.dac.len() / 2;
                    assert_eq!((h.dac[900], h.dac[mid]), (pc, pc.max(own)));
                    assert_eq!(h.dac.last(), Some(&pc));
                }
            }
        }
    }

    /// Every sample of the speech is heard, once, in its place: over a
    /// computer that sends silence the DAC gets just what the mixer makes
    /// of it (but for the first 2 ms, faded in).
    #[test]
    fn the_speech_is_whole() {
        let said = speech();
        let (mut mixer, mut src) = (Mixer::new(48_000), Said(&said));
        let mut want = vec![0i16; said.len() * 3 + 4800];
        for b in want.chunks_mut(96) {
            mixer.mix_i16(b, 1, Gains::over_computer(0, MusicMode::Lower), &mut src);
        }
        let first = 200 + want.iter().position(|&x| x != 0).unwrap();
        let h = play(48_000, 0, 91, 171, 0, MusicMode::Lower, &said);
        let from = 48_000 + first;
        let shift = (from - 200..from + 2000)
            .find(|&o| h.sound[o..o + 4000] == want[first..first + 4000])
            .expect("the speech");
        let n = want.len() - first - 200;
        assert!(h.sound[shift..shift + n] == want[first..first + n]);
    }
}
