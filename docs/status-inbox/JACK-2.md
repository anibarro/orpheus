## JACK-2 — IR remote (2026-12-25, branch wp/ir)

Simulator and host only. Nothing was run on the player, with an IR adapter
or against a real device. The firmware has the code behind the feature
`ir`, which is off.

**Done**
* `crates/orpheus-ir`: encoders for NEC, extended NEC, Samsung, SIRC
  12/15/20, RC5, RC6 mode 0, Panasonic/Kaseikyo, JVC, Sharp, raw timings and
  Pronto hex with their repeats; files (own format, Pronto, LIRC, CSV);
  eight built-in remotes; macros; the search.
* Codes go out through `JackService::jack_code` / `jack_release` only; the
  deck's own output path is gone. `JackRequest::Keep` keeps the output for
  the app from its opening to its end.
* `orpheus_jack::keyed`: codes are built and started in place
  (`Code::reset`, `copy_from`, `Keyed::start`, `Engine::key` by reference),
  tested against the old way. Both lists of a `Code` share one array;
  `CODE_SEGMENTS` is 640 (was 256 for each list), so no code a file can
  hold is refused for its length.
* The app: a row in Jack tools, Back returns there. Favourites in
  `/.orpheus/ir/Favourites.txt`, settings 0x1301–0x1303 in the word 0x1380.
* Simulator: `set:irdemo=1 goto:JackTools down*2 ok`; the receiver
  decodes what the jack's engine gives. 44 goldens.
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

**What the player needs** (built with `--features jack,ir`, thumbv7em)
* Arena, while the app is open: `IrState` 22,424 B, behind the jack mode's
  engine and file buffer; a constant assertion checks that it all fits
  the 64 KB. The longer codes add 512 B to the jack mode's `Shared`.
* RAM: 24 B of .bss over `jack` alone.
* Stack: the state is built field by field, largest frame 2,304 B (3,964 B
  is the jack mode's own `place_engine`). Built whole it took 23.5 KB. The
  margin with the features on is not known: `xtask stack` needs the paged
  image.
* Code: 38,744 B and 5,568 B of constants over `jack` alone. The paged code
  needs 135 of 128 pages (54,230 B too much); with `jack` alone 130 pages
  (16,302 B too much). That is why it does not build to an image yet.
* Features off: unchanged (resident 61,356 B, .bss 146,944 B, stack margin
  4,112 B of 4,096 B).

**Behaviour to know**
* Opening the app stops the music, also a paused track: they share the
  arena. The simulator does the same.
* The screen reader is silent in the app, as in the other Jack tools: their
  mode has the DAC. To speak there, the mode would have to mix speech
  between codes.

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
* `jack status` while the app is open (`kept=1`), after music starts
  (`jack off`) and after Back; no underrun when a favourite is written.
* Stack margin and RAM with the feature on; card throughput unchanged (no
  card work except listing `/IR`, opening a file and writing favourites).

**Checks**: see the last commit of the package.
