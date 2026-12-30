//! UI-5b: the Recorder app over the firmware's recording session
//! (`orpheus_rec::session`) with a fake ADC, writing real files to the
//! simulated card: start, pause, marks, stop with its question, the files
//! decoded again, formats and sources, voice activation, a card stall that
//! drops blocks (counted, shown, marked in the file), card full, the
//! recordings list (play, delete), and leaving the app.

use orpheus_apps::services::{
    BrowseService, PlaybackService, PlayerService, RadioPhase, RadioService, RecEnd, RecPhase,
    RecorderService, SettingsService, ToolsService,
};
use orpheus_apps::settings::id;
use orpheus_audio::{ContainerInfo, Decoder, PcmBlock, SliceSource, Step};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_sim::AppSim;
use orpheus_ui::event::Source;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

/// Home grid: the Recorder is the fifth app.
const APP: &str = "next*4 ok wait:200 expect-screen:Recorder";

fn phase(s: &AppSim) -> RecPhase {
    s.sys.recorder().phase
}

/// The last file the recorder closed, read back from the card.
fn last_file(s: &mut AppSim) -> (String, Vec<u8>) {
    let (path, size) = s.sys.rec.last_file.clone().expect("a file was saved");
    let vol = s.sys.media.volume();
    let mut f = block_on(vol.open(&path, OpenMode::Read)).expect("open");
    let mut b = vec![0u8; usize::try_from(size).unwrap()];
    let n = block_on(vol.read_exact_or_eof(&mut f, &mut b)).unwrap();
    b.truncate(n);
    (path, b)
}

fn decode<'a, D: Decoder<'a>>(file: &[u8], arena: &'a mut Vec<u8>) -> (u32, u8, usize) {
    let mut src = SliceSource::new(file);
    let hint = ContainerInfo::default();
    let plan = D::inspect(&src, &hint).expect("inspect");
    arena.resize(plan.arena, 0);
    let (mut d, info) = D::open(&mut src, arena, &hint).expect("open");
    let mut n = 0;
    loop {
        match d.decode(&mut src).expect("decode") {
            Step::Pcm(PcmBlock::I16(x)) => n += x.len(),
            Step::Pcm(PcmBlock::I32(x)) => n += x.len(),
            Step::NeedData(_) | Step::Goto(_) => panic!("short file"),
            Step::EndOfStream => break,
        }
    }
    (info.rate, info.channels, n / usize::from(info.channels))
}

/// (rate, channels, frames) of a recording.
fn decode_file(path: &str, b: &[u8]) -> (u32, u8, usize) {
    let mut arena = Vec::new();
    if path.ends_with(".spx") {
        decode::<orpheus_codec_speex::SpeexDecoder<'_>>(b, &mut arena)
    } else if path.ends_with(".flac") {
        decode::<orpheus_codec_flac::FlacDecoder<'_>>(b, &mut arena)
    } else {
        decode::<orpheus_codec_wav::WavDecoder<'_>>(b, &mut arena)
    }
}

#[test]
fn opening_arms_the_meters_and_back_disarms() {
    let mut s = sim(&format!("{APP} wait:1000"));
    assert_eq!(phase(&s), RecPhase::Armed);
    let i = s.sys.recorder();
    assert!(i.bar[0] > -40, "the meters move: {i:?}");
    assert!(i.left_s.unwrap_or(0) > 60, "time left on the card");
    run(&mut s, "back wait:100 expect-screen:Home");
    assert_eq!(phase(&s), RecPhase::Off);
    assert!(s.sys.rec.log.contains(&"disarm".to_string()));
}

#[test]
fn record_pause_mark_stop_and_the_file_plays() {
    let mut s = sim(&format!("set:queue=takk wait:200 {APP} ok wait:3000"));
    assert_eq!(phase(&s), RecPhase::Recording);
    assert_ne!(s.sys.player().source, Source::Playing, "no playback while recording");
    assert_eq!(s.sys.playing().map(|p| p.source), Some(Source::Recording), "status bar: recording");
    run(&mut s, "next wait:100 ok wait:2000");
    assert_eq!(phase(&s), RecPhase::Paused);
    let at_pause = s.sys.recorder().elapsed_ms;
    assert!((3_000..=3_500).contains(&at_pause), "{at_pause}");
    run(&mut s, "ok wait:1000");
    assert_eq!(phase(&s), RecPhase::Recording);
    assert_eq!(s.sys.recorder().marks, 1);
    // Back asks; Cancel keeps recording; Stop saves.
    run(&mut s, "back wait:100 prev ok wait:100");
    assert_eq!(phase(&s), RecPhase::Recording, "Cancel");
    run(&mut s, "back wait:100 next ok wait:200");
    assert_eq!(phase(&s), RecPhase::Armed, "stopped, back to the meters");
    assert_eq!(s.sys.recorder().ended, Some(RecEnd::Saved));
    let (path, b) = last_file(&mut s);
    assert!(path.starts_with("/Recordings/REC-20261124-1241"), "{path}");
    let (rate, ch, frames) = decode_file(&path, &b);
    assert_eq!((rate, ch), (44_100, 1));
    let secs = frames as f64 / 44_100.0;
    // 3.3 s, then 1 s and the dialogs' moments, but not the 2-s pause.
    assert!((4.3..5.5).contains(&secs), "{secs} s");
    // The mark is in the file.
    assert!(b.windows(4).any(|w| w == b"cue "));
}

/// REC-FIX (2026-12-26): the alarm rings over a recording; Next (snooze), OK
/// and the minute that ends it are the alarm's keys, not the Recorder's.
#[test]
fn an_alarm_over_a_recording_leaves_it_running() {
    let mut s = sim(&format!(
        "set:0x0802=1 set:0x0803=0 {APP} ok wait:1000 set:0x0d32=1 set:clock=06:59:59 set:clockrun=1"
    ));
    run(&mut s, "wait:2000 expect-screen:Alert next wait:100 expect-screen:Recorder");
    assert!(s.sys.tools().snoozed());
    assert_eq!((phase(&s), s.sys.recorder().marks), (RecPhase::Recording, 0), "snoozed, no mark");
    run(&mut s, "wait:541000 expect-screen:Alert ok wait:100 expect-screen:Recorder");
    assert!(s.sys.tools().ringing().is_none() && !s.sys.tools().snoozed());
    let r = s.sys.recorder();
    assert_eq!(r.phase, RecPhase::Recording, "stopped the alarm, not paused: {:?} {}", r.ended, r.elapsed_ms);
    let ms = s.sys.recorder().elapsed_ms;
    assert!((543_000..546_000).contains(&ms), "all of it recorded: {ms}");
    run(&mut s, "back wait:100 next ok wait:200");
    assert_eq!(s.sys.recorder().ended, Some(RecEnd::Saved));
}

#[test]
fn formats_quality_and_flac() {
    for (fmt, q, ext, rate) in [(2, 0, ".flac", 16_000), (1, 2, ".wav", 48_000), (0, 0, ".wav", 16_000)] {
        let mut s = sim(&format!(
            "set:0x0802={fmt} set:0x0803={q} set:recsignal=tone {APP} ok wait:2000 ok hold:ok next ok wait:200"
        ));
        let (path, b) = last_file(&mut s);
        assert!(path.ends_with(ext), "{path}");
        let (r, ch, frames) = decode_file(&path, &b);
        assert_eq!((r, ch), (rate, 1), "{path}");
        assert!(frames as u32 >= rate * 19 / 10, "{path}: {frames}");
    }
}

/// UI-5e: the Recorder records the microphone only (Source retired: the
/// radio is the Radio app's tape); it does not start the radio, and its
/// files are named REC-….
#[test]
fn the_recorder_records_the_microphone() {
    let mut s = sim(&format!("{APP} wait:1500"));
    assert_eq!(s.sys.radio().phase, RadioPhase::Off, "the Recorder does not start the radio");
    run(&mut s, "ok wait:1500 hold:ok next ok wait:200");
    let (path, b) = last_file(&mut s);
    assert!(path.starts_with("/Recordings/REC-"), "{path}");
    let (_, ch, _) = decode_file(&path, &b);
    assert_eq!(ch, 1, "the microphone is mono");
}

#[test]
fn a_card_stall_drops_blocks_and_says_so() {
    let mut s =
        sim(&format!("set:0x0803=2 set:recsignal=noise {APP} ok wait:500 set:recstall=3000 wait:4000"));
    let i = s.sys.recorder();
    assert!(i.drops >= 1, "{i:?}");
    run(&mut s, "hold:ok next ok wait:200");
    let e = s.sys.recorder();
    assert!(e.ended == Some(RecEnd::Saved) && e.drops >= i.drops, "the note at the end tells them: {e:?}");
    let (path, b) = last_file(&mut s);
    assert!(b.windows(7).any(|w| w == b"dropout"), "the file says where");
    let (_, _, frames) = decode_file(&path, &b);
    assert!(frames < 48_000 * 4, "the stalled part is missing, not silence: {frames}");
}

#[test]
fn voice_activation_waits_for_sound() {
    let mut s = sim(&format!("set:0x0806=3 set:recsignal=quiet {APP} ok wait:3000"));
    assert_eq!(phase(&s), RecPhase::Waiting);
    assert!(s.sys.recorder().elapsed_ms < 100, "the timer does not run");
    run(&mut s, "set:recsignal=tone");
    // The input changes at the next arming; stop and start again.
    run(&mut s, "hold:ok next ok wait:200 ok wait:1000");
    assert_eq!(phase(&s), RecPhase::Recording);
}

#[test]
fn automatic_gain_brings_quiet_input_up() {
    let mut s = sim(&format!("set:0x0804=1 set:recsignal=quiet {APP} ok wait:15000"));
    let i = s.sys.recorder();
    assert!(i.auto_gain && i.gain_db >= 20, "{i:?}");
    // Up/Down change the manual gain only.
    run(&mut s, "up wait:100");
    assert_eq!(s.sys.setting(id::REC_GAIN), 0);
    run(&mut s, "set:0x0804=0 up up wait:100");
    assert_eq!(s.sys.setting(id::REC_GAIN), 2);
}

#[test]
fn recordings_list_plays_and_deletes() {
    let mut s = sim(&format!(
        "{APP} ok wait:1500 hold:ok next ok wait:200 set:clock=12:45:10 ok wait:1500 hold:ok next ok wait:200"
    ));
    // Menu › Recordings… (last row).
    run(&mut s, "menu down*8 ok wait:200 expect-screen:Recordings");
    assert_eq!(phase(&s), RecPhase::Off, "the list disarms");
    assert_eq!(s.sys.listing().count, 2);
    // Newest first.
    assert!(s.sys.entry(0).unwrap().name.contains("1245"), "{:?}", s.sys.entry(0).map(|e| e.name));
    // It gets a name (playlists may have the old one: a question).
    run(
        &mut s,
        &format!(
            "menu down*2 ok wait:100 expect-screen:Names {} hold:ok wait:100 down ok wait:200 \
             expect-screen:Recordings",
            orpheus_sim::keyboard::type_text("x")
        ),
    );
    assert!(s.sys.entry(0).unwrap().name.ends_with("x.wav"), "{:?}", s.sys.entry(0).map(|e| e.name));
    // Delete the focused one, with its question.
    run(&mut s, "menu down*3 ok wait:100 next ok wait:200");
    assert_eq!(s.sys.listing().count, 1);
    // OK plays it; Back returns to the recorder, armed again.
    run(&mut s, "ok wait:300 expect-screen:NowPlaying");
    assert_eq!(s.sys.player().source, Source::Playing);
    run(&mut s, "back back wait:100 expect-screen:Recorder");
    assert_eq!(phase(&s), RecPhase::Armed);
}

#[test]
fn no_recordings_yet_and_no_card() {
    // The simulated card has an empty /Recordings.
    let s = sim(&format!("{APP} menu down*8 ok wait:100 expect-screen:Recordings"));
    assert_eq!(s.sys.listing().count, 0);
    let s = sim("set:card=absent next*4 ok wait:100");
    assert_eq!(s.screen(), "Notice");
}

#[test]
fn the_card_fills_up_and_the_recording_is_saved() {
    // WAV 48 kHz mono: the simulated card's free space lasts a few
    // minutes.
    let mut s = sim(&format!("set:0x0803=2 {APP} ok"));
    let mut ended = None;
    for _ in 0..40 {
        run(&mut s, "wait:10000");
        ended = s.sys.recorder().ended;
        if ended.is_some() {
            break;
        }
    }
    assert_eq!(ended, Some(RecEnd::CardFull));
    let free = block_on(s.sys.media.volume().free_bytes()).unwrap();
    assert!(free >= 1 << 20, "1 MiB is left: {free}");
    let (path, b) = last_file(&mut s);
    let (_, ch, frames) = decode_file(&path, &b);
    assert_eq!(ch, 1);
    assert!(frames > 48_000 * 10, "{frames}");
}

/// A recording as long as a file may get goes on in a new file, without a
/// gap and without a word; a file made ahead and not needed is gone again.
#[test]
fn a_recording_goes_on_in_a_new_file_at_the_limit() {
    for (fmt, pre) in [(0, 0), (0, 1), (2, 0), (3, 1)] {
        // The samples in all files, and how many files.
        let record = |most: u64| {
            let mut s = sim(&format!("set:0x0802={fmt} set:0x080B={pre} set:recsignal=noise {APP} wait:100"));
            s.sys.rec.file_max = most;
            let before = s.sys.rec.log.len();
            run(&mut s, "ok wait:30000");
            assert_eq!(
                (phase(&s), s.sys.recorder().ended, s.sys.recorder().drops),
                (RecPhase::Recording, None, 0)
            );
            run(&mut s, "hold:ok next ok wait:200");
            let log = s.sys.rec.log[before..].to_vec();
            let saved: Vec<&str> =
                log.iter().filter_map(|l| l.strip_prefix("saved ")?.split(' ').next()).collect();
            let mut frames = 0;
            for p in &saved {
                let b = s.sys.media.read_file(p);
                assert!((b.len() as u64) < most);
                frames += decode_file(p, &b).2;
            }
            let vol = s.sys.media.volume();
            let mut dir = block_on(vol.open_dir("/Recordings")).unwrap();
            let (mut e, mut n) = (orpheus_fs::DirEntry::new(), 0);
            while block_on(vol.read_dir(&mut dir, &mut e)).unwrap() {
                n += usize::from(!e.is_dir());
            }
            assert_eq!(n, saved.len(), "{log:?}");
            (frames, n)
        };
        let (whole, one) = record(1 << 31);
        let (parts, many) = record(if fmt == 3 { 80_000 } else { 1_000_000 });
        assert!(one == 1 && many >= 3, "{fmt}: {one}, {many} files");
        // (Speex ends each file on a whole packet.)
        let slack = if fmt == 3 { 640 * many } else { 0 };
        assert!(parts >= whole && parts - whole <= slack, "{fmt} {pre}: {parts} samples, not {whole}");
    }
}

/// AU-13c: Speex files are 16 kHz mono at each Quality, of the bit rate it
/// picks; the time left follows it.
#[test]
fn speex_recordings_by_quality() {
    let mut left = Vec::new();
    for (q, bytes) in [(0, 1_700), (1, 2_700), (2, 3_600)] {
        let mut s =
            sim(&format!("set:0x0802=3 set:0x0803={q} {APP} ok wait:10000 ok hold:ok next ok wait:200"));
        let (path, b) = last_file(&mut s);
        assert!(path.ends_with(".spx"), "{path}");
        let (rate, ch, frames) = decode_file(&path, &b);
        assert_eq!((rate, ch), (16_000, 1));
        let secs = frames as f64 / 16_000.0;
        assert!((10.0..10.6).contains(&secs), "{secs} s");
        let bps = b.len() as f64 / secs;
        assert!((bps - f64::from(bytes)).abs() < 150.0, "{bps} B/s at {q}");
        left.push(s.sys.recorder().left_s.unwrap());
    }
    assert!(left[0] > left[1] && left[1] > left[2], "{left:?}");
}

/// AU-13c: with Pre-record on, a recording starts with the two seconds
/// before OK, in every format, and voice activation with those before the
/// voice; off, with OK.
#[test]
fn pre_record_keeps_the_two_seconds_before() {
    for fmt in 0..4 {
        for (pre, want) in [(0, 0), (1, 2_000)] {
            let s = sim(&format!("set:0x0802={fmt} set:0x080B={pre} {APP} wait:5000 ok wait:1000"));
            let i = s.sys.recorder();
            assert!((want + 990..want + 1_080).contains(&i.elapsed_ms), "{fmt} {pre}: {}", i.elapsed_ms);
            assert_eq!((i.pre, i.drops), (pre == 1, 0));
        }
    }
    // Armed for half a second only: half a second.
    let s = sim("set:0x080B=1 next*4 ok wait:500 ok wait:1000");
    assert!((1_500..1_800).contains(&s.sys.recorder().elapsed_ms), "{}", s.sys.recorder().elapsed_ms);
    for (pre, want) in [(0, 0), (1, 2_000)] {
        let mut s = sim(&format!("set:0x080B={pre} set:0x0806=3 set:recsignal=quiet {APP} ok wait:4000"));
        assert_eq!(phase(&s), RecPhase::Waiting);
        assert_eq!(s.sys.recorder().elapsed_ms, 0);
        s.sys.rec.set_signal(orpheus_rec::fake::Signal::Tone { hz: 440, amp: 9_000 });
        run(&mut s, "wait:1000");
        assert_eq!(phase(&s), RecPhase::Recording);
        let ms = s.sys.recorder().elapsed_ms;
        assert!((want + 980..want + 1_080).contains(&ms), "{pre}: {ms}");
        // The file: quiet for as long, then the tone.
        run(&mut s, "hold:ok next ok wait:200");
        let (_, b) = last_file(&mut s);
        let pcm: Vec<i16> = b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let at = pcm.iter().position(|x| x.unsigned_abs() > 4_000).unwrap() as u32 * 1000 / 44_100;
        assert!((want..want + 60).contains(&at), "{pre}: the tone starts at {at} ms");
    }
}

/// AU-13c: with Pre-record on a card stall costs quality, not audio.
#[test]
fn a_card_stall_with_pre_record_loses_nothing() {
    let mut s = sim(&format!(
        "set:0x080B=1 set:0x0803=2 set:recsignal=noise {APP} ok wait:3000 set:recstall=1500 wait:4000"
    ));
    assert_eq!(s.sys.recorder().drops, 0);
    let ms = s.sys.recorder().elapsed_ms;
    run(&mut s, "ok hold:ok next ok wait:200");
    let (path, b) = last_file(&mut s);
    let (_, _, frames) = decode_file(&path, &b);
    assert!(frames as u32 / 48 >= ms, "{frames} frames, {ms} ms");
}

/// AU-13c: the file's clusters are reserved ahead and the rest is given
/// back: the card holds what the file needs, no more.
#[test]
fn the_reserved_room_is_given_back() {
    let mut s = sim(&format!("{APP} wait:100"));
    let before = block_on(s.sys.media.volume().free_bytes()).unwrap();
    run(&mut s, "ok wait:3000");
    let during = block_on(s.sys.media.volume().free_bytes()).unwrap();
    assert!(before - during > 4 << 20, "a minute of WAV is reserved: {}", before - during);
    run(&mut s, "hold:ok next ok wait:200");
    let after = block_on(s.sys.media.volume().free_bytes()).unwrap();
    let (_, b) = last_file(&mut s);
    let cluster = u64::from(s.sys.media.volume().cluster_size());
    assert!(before - after <= (b.len() as u64).next_multiple_of(cluster) + 2 * cluster);
}

/// AU-13c: the monitor asks before it is switched on, plays 18 dB below the
/// input, says so with the headphones' sign, and cuts itself off when it
/// howls, until it is switched off and on.
#[test]
fn monitor_in_the_headphones() {
    use orpheus_rec::monitor::State;
    let mut s = sim(&format!("set:recsignal=tone {APP} wait:1000"));
    assert_eq!((s.sys.recorder().monitor, s.sys.rec.monitor_peak), (State::Off, 0), "off by default");
    // Cancel leaves it off; On switches it on.
    run(&mut s, "menu down*6 ok wait:100 prev ok wait:200");
    assert_eq!(s.sys.setting(id::REC_MONITOR), 0);
    run(&mut s, "menu down*6 ok wait:100 next ok wait:1000");
    assert_eq!((s.sys.setting(id::REC_MONITOR), s.sys.recorder().monitor), (1, State::On));
    let peak = s.sys.rec.monitor_peak;
    assert!((300..=4_096).contains(&peak), "{peak}");
    // While recording it goes on; leaving the app ends it.
    run(&mut s, "ok wait:500");
    assert_eq!(s.sys.recorder().monitor, State::On);
    run(&mut s, "hold:ok next ok wait:200 back wait:100");
    assert_eq!(s.sys.recorder().monitor, State::Off);

    let mut s = sim(&format!("set:0x0808=1 set:recsignal=loud {APP} wait:2000"));
    assert_eq!((s.sys.recorder().monitor, s.sys.rec.monitor_peak), (State::Cut, 0));
    // Another setting does not bring it back.
    run(&mut s, "menu down*7 ok wait:100");
    assert_eq!(s.sys.recorder().monitor, State::Cut);
}
