//! GAME-SND: the games' sound effects over the simulator's output
//! (`sim/src/game_sound.rs`): what sounds in each game, the three
//! settings, and where nothing may sound.

use orpheus_dsp::effects::Effect;
use orpheus_sim::AppSim;

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn bits(all: &[Effect]) -> u32 {
    all.iter().fold(0, |a, e| a | e.bit())
}

/// A journey in each game and what must sound in it.
const GAMES: &[(&str, &[Effect])] = &[
    ("goto:Blocks wait:100 ok wait:100 hold:down wait:200", &[Effect::Drop]),
    ("set:blocksrows=16 goto:Blocks ok wait:20000", &[Effect::Land, Effect::Over]),
    ("goto:Game4096 wait:100 right down left up right", &[Effect::Slide]),
    ("set:tiles=11.11 goto:Game4096 wait:100 left wait:200", &[Effect::Join, Effect::Won]),
    ("goto:Solitaire wait:100 up ok wait:100", &[Effect::Card]),
    ("set:solnear=4 goto:Solitaire wait:1500", &[Effect::Card, Effect::Won]),
    (
        "goto:Salvo wait:100 set:salvoaim=0.50.450 press:ok release:ok wait:4000",
        &[Effect::Fire, Effect::Boom],
    ),
    ("goto:Bricks wait:100 ok wait:4000", &[Effect::Brick]),
    ("set:0x0ea4=0 goto:Bricks wait:100 ok set:bricksball=0.2.100.0.0 wait:600", &[Effect::Over]),
];

/// Sound effects (0x0EC1): each game's events sound; off, nothing does and
/// the game is the same.
#[test]
fn every_game_sounds_unless_switched_off() {
    for (script, want) in GAMES {
        let on = sim(&format!("set:gameseed=7 {script}"));
        let heard = on.sys.game_sound.bits();
        assert_eq!(heard & bits(want), bits(want), "{script}: {:?}", on.sys.game_sound.heard);
        assert_eq!(on.sys.game_sound.dropped, 0);
        let off = sim(&format!("set:0x0ec1=0 set:gameseed=7 {script}"));
        assert!(off.sys.game_sound.heard.is_empty() && off.sys.game_sound.dropped == 0, "{script}: off");
        assert_eq!(on.fb, off.fb, "{script}: the same picture");
    }
}

/// Playing a menu, a list or a paused game makes no sound.
#[test]
fn nothing_outside_a_game() {
    let s = sim("set:gameseed=7 prev*3 ok wait:100 ok wait:100 back up down ok wait:100 back wait:2000");
    assert!(s.sys.game_sound.heard.is_empty(), "{:?}", s.sys.game_sound.heard);
    let mut s = sim("set:gameseed=7 goto:Bricks wait:100 ok wait:300 back expect-screen:GamePause");
    let n = s.sys.game_sound.heard.len();
    run(&mut s, "wait:5000");
    assert_eq!(s.sys.game_sound.heard.len(), n, "a paused game is quiet");
}

/// Sounds › Volume (0x0EC2): 6 dB a step on the effects, the music's level
/// between them the same.
#[test]
fn the_volume_scales_the_effects_only() {
    let peak = |v: u8, music: i16| {
        let s = sim(&format!(
            "set:0x0ec2={v} set:gameseed=7 goto:Blocks wait:100 ok wait:100 hold:down wait:200"
        ));
        let out = s.sys.game_sound.render(music, false);
        assert_eq!(out.last(), Some(&music), "the music as it was");
        out.iter().map(|&x| (i32::from(x) - i32::from(music)).abs()).max().unwrap()
    };
    let p = [0, 1, 2].map(|v| peak(v, 0));
    for k in 0..2 {
        let r = f64::from(p[k + 1]) / f64::from(p[k]);
        assert!((1.85..2.15).contains(&r), "{p:?}");
    }
    assert_eq!(p, [0, 1, 2].map(|v| peak(v, 5000)), "the same over music");
}

/// Lower the music (0x0EC3): while a game is played; back at once on
/// pause, a second after a game that runs is covered or the screen goes
/// off, ten after the last key of 4096; the effects setting has no say.
#[test]
fn the_music_is_lowered_while_playing_only() {
    let lowered = |s: &AppSim| s.sys.music_lowered();
    let play = "set:queue=takk set:playing=1 set:gameseed=7";
    let s = sim(&format!("{play} goto:Bricks wait:100 ok wait:3000"));
    assert_eq!((lowered(&s), s.sys.game_sound.lowered_ms), (false, 0), "off by default");
    for fx in [0, 1] {
        let mut s = sim(&format!("set:0x0ec1={fx} set:0x0ec3=1 {play} goto:Bricks wait:100 ok wait:3000"));
        assert!(lowered(&s) && s.sys.game_sound.lowered_ms > 2500);
        run(&mut s, "back expect-screen:GamePause");
        assert!(!lowered(&s), "the pause menu");
        run(&mut s, "ok wait:200");
        assert!(lowered(&s), "resumed");
        run(&mut s, "power wait:1200");
        assert!(!lowered(&s), "the screen off");
    }
    let mut s = sim(&format!("set:0x0ec3=1 {play} goto:Game4096 wait:100"));
    assert!(!lowered(&s), "not touched yet");
    run(&mut s, "right wait:9000");
    assert!(lowered(&s), "4096 between two slides");
    run(&mut s, "wait:1500");
    assert!(!lowered(&s), "put aside");
    // The output: 12 dB lower, the effect on top not.
    let out = s.sys.game_sound.render(8000, true);
    assert_eq!(out.last(), Some(&2009));
}

/// Nothing sounds where a key click does not (the microphone live, the
/// jack tools, the sound card), over the radio, or while speech sounds.
#[test]
fn dropped_where_a_key_click_is_and_under_speech() {
    use orpheus_apps::games::GamesService;
    let ask = |script: &str| {
        let mut s = sim(script);
        s.sys.game_effects(Effect::Brick.bit(), 1);
        (s.sys.game_sound.heard.len(), s.sys.game_sound.dropped)
    };
    assert_eq!(ask("wait:100"), (1, 0));
    assert_eq!(ask("next*4 ok wait:200 expect-screen:Recorder"), (0, 1), "the microphone is live");
    assert_eq!(ask("next*2 ok wait:1100 expect-screen:Radio"), (0, 1), "the radio");
    assert_eq!(ask("set:0x1004=1 wait:100 next wait:30"), (0, 1), "the screen reader speaks");
    assert_eq!(ask("set:0x1004=1 wait:100 next wait:8000"), (1, 0), "and is quiet again");
}
