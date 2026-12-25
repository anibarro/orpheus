## JACK-2 — IR remote (2026-12-25, branch wp/ir)

Simulator and host only. Nothing was run on the player, with an IR adapter
or against a real device; the firmware build does not contain it
(`orpheus-apps/ir` is off there).

**Done**
* `crates/orpheus-ir`: encoders for NEC, extended NEC, Samsung, SIRC
  12/15/20, RC5, RC6 mode 0, Panasonic/Kaseikyo, JVC, Sharp, raw timings and
  Pronto hex with their repeats; files (own format, Pronto, LIRC, CSV);
  eight built-in remotes; macros; the search. Output through
  `orpheus_jack::keyed` (cherry-pick of d95e97c8, unchanged).
* The app (`orpheus_apps::{ir, screens::ir}`), `IrService`, favourites in
  `/.orpheus/ir/Favourites.txt`, settings 0x1301–0x1303 in the word 0x1380.
* Simulator: `set:irdemo=1 goto:Ir`; its receiver demodulates and decodes
  the samples meant for the jack. 42 goldens.
* Found by the fuzzer and fixed: a favourite named like a CSV or LIRC line
  was read back as that format
  (`regress_favourite_named_like_another_format`).

**Protocol sources.** Encoders: sbprojects.net. Decoder in the tests:
written separately from the IRP notations of the JP1 wiki. Samsung and
Kaseikyo have only the second source, so published captures (Tasmota
documentation) check them. Encoder and decoder have one author: a
misreading shared by both is possible; the captures are the outside check.

**Measured (host, computed samples, not the jack)**
* Carrier: error under 0.0001 Hz at 48 kHz; the DAC clock (−15 ppm, 01 §9)
  makes 0.6 Hz at 38 kHz of it. Highest 43,200 Hz at 48 kHz, 39,690 Hz at
  44.1 kHz.
* Spectrum of a mark: highest spur −97.2/−103.6/−99.1 dB at 36/38/40 kHz.
* LED duty with a peak of 1.15/1.5/2/3 × the LED's forward voltage:
  0.329/0.535/0.668/0.782 (ideal LED; theory 0.329/0.535/0.667/0.784).
* Edges within one sample (10.4 µs), no drift over a code.
* Fuzzing `ir_file`: 391,519 runs in 421 s after the fix, no crash.

**What the player needs** (thumbv7em, opt-level z, fat LTO, linked alone)
* RAM: `IrState` 23,712 B, only from `Focus::Here` to `Focus::Away`; the
  firmware has 512 B of .bss left, so it needs a shared arena.
* Stack: a press moves a `Code<640>` and a `Keyed<640>` (about 2.6 KB each)
  by value, because `orpheus_jack::keyed` has no way to build in place. The
  firmware has 16 B of margin left. An in-place constructor there would
  solve it.
* Flash: about 53 KB more (orpheus-ir 19 KB, the app 17 KB, the rest
  strings, layouts and the keyed engine), without orpheus-fs, which the
  firmware has. `AppScreen` stays 848 B.

**To connect at the merge** (read against wp/jack 031825b5; not built
together)
* The row: in `screens/jack.rs`, `TOOLS`, add
  `(Str::IrTitle, crate::screens::IR)` (with the feature `ir`). Its
  `Nav::Push(*s, Arg(0))` opens the app.
* The output: `Deck` renders its own `Keyed` (`Deck::render`). Either the
  owner of the jack takes frames from it while `Deck::sending()`, or the
  deck passes its `Code` to `JackService::jack_code` / `jack_release`. For
  the second, `CODE_SEGMENTS` is 256 there and `MAX_DURS` 640 here: every
  built-in protocol fits (at most 102 segments, tested); long raw codes (air
  conditioners) may not.
* `IrService` in the firmware: `ir_request` runs `ir::card::run` in the card
  task and sends the service event `other::IR` (20) when done;
  `IrState::poll` every ~20 ms while the state exists (event when it returns
  true); `ir_focus(Away)` gives the state up; the music waits while
  `Deck::active()`. `sim/src/ir.rs` is the model.
* Settings: `LISTS` byte 0x12 is an empty list here, wp/jack's there;
  `LIST_COUNT` is 19 with `ir`.
* Volume limit: `Deck::limits` takes `Limits`; with the volume limit applied
  the range drops.

**Open questions**
* 56 kHz (some set-top boxes) needs 96 kHz output (U-AUD-16); refused with a
  message now. The analogue pass band at 19–21.6 kHz is not measured.
* The search's NEC power functions (8 first, then others) are a guess at
  what is common.
* No air-conditioner codes are built in; Sony has no digits or standby-only
  key for want of an unambiguous source. LIRC's RC5/RC6
  remotes are left out and counted; with the old `toggle_bit` keyword codes
  are sent without toggling.
* `cargo clippy -p orpheus-ir` alone fails in `orpheus-synth/src/fx.rs`
  (`needless_return` without the `delay` feature; older than this package);
  the workspace run is clean.

**User checks wanted (for USER-CHECKS)**
* With the IR adapter in the jack and the feature in the firmware: open a
  built-in remote for a device you own, stand 1, 3 and 5 m away and press
  Power, Vol+ (tap, then hold: it must repeat) and Mute.
* Find a code: point at a TV whose code is unknown, start "Known codes",
  press OK when it reacts, step back with Up, keep it as a favourite.
* Put your own `/IR/*.txt` with a macro on the card and run it.

**Lead's device checks**
* Jack into the line input (USB disconnected), record a code of each
  protocol and run it through `orpheus_ir::receiver` (carrier, edges).
* Stack margin and RAM with the feature on; card throughput unchanged (no
  card work except listing `/IR`, opening a file and writing favourites).

**Gate** (host; the feature is off in the firmware build)
* Pass: `cargo fmt --check`, workspace clippy, `brand --check`,
  `site --check`, `build --release`, `size --check` (resident 61,340 B, bss
  146,944 B), `check-resident`, `stack --check` (margin 4,112 B of the
  4,096 B budget).
* `test all` was run as its parts, to save disk: host (2,508
  tests passed, 0 failed, 14 ignored), golden, pagelink, codecs and
  `settings-matrix --check` pass. Fuzz: `ir_file` 60 s (42,994 runs) and
  `ui_keys` without a crash; `ui_keys` only replayed its 810 stored inputs
  (647 s on the loaded machine), no new ones.
* Not run: the other targets of `fuzz-smoke` (their builds do not fit the
  disk space left; this package does not touch them), coverage, ASan, Miri
  and every step on the player.
