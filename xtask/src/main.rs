//! `cargo xtask …` — build, size, test and device commands
//! (docs/plan/07-tooling-testing.md §2).
//!
//! Every command is non-interactive, exits non-zero on failure and prints a
//! one-line verdict last.

mod args;
mod bank_run;
mod banks;
mod brand;
mod bt_controller;
mod build;
mod buildstate;
mod cover;
mod demo;
mod dev;
mod drain;
mod gate;
mod hot;
mod jackmeas;
mod linkgraph;
mod linkmap;
mod loops;
mod meas;
mod metrics;
mod ofw;
mod overlay;
mod pagelink;
mod perblock;
mod perstep;
mod profile;
mod release;
mod resident;
mod rules;
mod samebytes;
mod sanitize;
mod savedlink;
mod screens;
mod selftest;
mod settings_matrix;
mod site;
mod size;
mod stack;
mod test;
mod thumb;
mod tts;
mod util;
mod verreport;
#[cfg(test)]
mod waits;
mod wasm;

use std::process::ExitCode;

use args::Args;

const USAGE: &str = "\
usage: cargo xtask <command> [options]

  build [--debug] [--bin NAME] [--layout dual|full] [--features F]
                                   build the firmware (fw/) and pagelink it:
                                   target/orpheus/firmware.yfw, resident.bin,
                                   pages.bin, layout.json
  pagelink [--bin NAME] [--no-build] [--paged PATTERN,..]
                                   the two-pass paged link alone
  check-resident [--bin NAME]      prove nothing reachable from the roots is paged
  bringup NAME [--debug]           build a RAM-only bring-up image (fw/bringup/NAME)
  bt-controller [--audio|--peer|--peer-mips|--peer-bluez|--check-runtime]
                                   verify ATS2851 UART, SBC replay or virtual Classic peer
  bt-controller --ram-image [--ram-probe NAME] --ram-base ADDRESS --ram-bytes BYTES
                                   build a fixed-address ATS2851 ELF and flat RAM image
  bt-controller --xip-image --flash-base ADDRESS --flash-bytes BYTES --ram-base ADDRESS --ram-bytes BYTES
                                   build an ATS2851 flash image with a writable SRAM segment
  backup-tool [--target TRIPLE]    the stand-alone Linux program that saves a
                                   player's flash through the boot ROM
                                   (crates/orpheus-backup; never writes the player),
                                   and orpheus-ramtest: two tests from RAM
  install-release [--from DIR]     the files the Install page loads, with their
                                   manifest, into target/orpheus/site/release/:
                                   this build's (after site, wasm and build), or
                                   the published ones in DIR if they are those
                                   that site/release.toml names
  release [--draft]                build a release's files, checksums and notes in
                                   target/orpheus/release/; publishes nothing
  install-files                    what an install needs besides the firmware
                                   (reader, two writers, stage 1, stage 2)
                                   in target/orpheus/install/; writes no player
  boot-emu [--compare FILE]        run those files on an emulated Cortex-M4 with
                                   a simulated flash (needs `pip install unicorn`);
                                   --compare: another stage 1 beside ours
  size [--check] [--per-app] [--json] [--bin NAME] [--elf PATH]
                                   size report; --per-app adds a per-app pager
                                   breakdown, --json emits JSON, --check enforces
                                   budgets.toml
  stack [--check] [--top N] [--root PATTERN] [--elf PATH]
                                   static worst-case MSP depth per task, handler and
                                   in total with interrupt nesting (stack.toml);
                                   --check enforces budgets.toml's margin and the
                                   line budgets of hot.toml clusters with `from`
  same-bytes [--features F]   HEAD built at another path gives the same image
  bank-run [--static] [--python PATH] [--unbanked DIR] [--rounds N] [--seed N]
                                   the code banks in the finished slot image (02 §3.7):
                                   every branch against the ELF, then the image run in
                                   an emulated Cortex-M4 (tools/bankrun, needs Python
                                   with `unicorn`); --unbanked: target/orpheus of a
                                   build without banks, for the change of slot
  per-block [--update]             every function that runs per block has its place in
                                   the code cache; --update counts them anew (valgrind)
  per-step [--update]              no step of card work and no gapless join loads lines of
                                   the code cache over its budget; --update traces them
                                   anew (valgrind, mkfs.fat)
  hot [--name NAME] [--from PATTERN]… [--stop PATTERN]… [--lines N] [--fits-with A,B]
      [--top N] [--write]          the paged code reachable from PATTERN (static call
                                   graph): size by crate and cluster, the largest
                                   functions, a cluster of it within N lines (default
                                   8); --write puts it in hot.toml (07 §5.6)
  test [host|golden|pagelink|codecs|fuzz-smoke|codec-size|all]
                                   host test suites (pagelink: the paged toy end to end)
  test fuzz-seeds                  rewrite the committed seed inputs of every fuzz
                                   target (tests/fuzz-corpus/<target>/seed-*)
  test asan [--fuzz-only] [--lean] host tests and every fuzz target's corpus under
                                   AddressSanitizer + LeakSanitizer (nightly)
  test miri [--crate NAME] [--target TRIPLE] [--limit S]
                                   every library's unit tests under Miri, each alone
                                   for at most S (60) seconds; i686-unknown-linux-gnu
                                   has the player's 32-bit usize
  test host32 [--crate NAME]       the host tests with a 32-bit usize as on the player
                                   (toolchain of its own in target/rustup32; it says
                                   how to fetch it)
  cover [--crate NAME] [--fuzz|--fuzz-only] [--html] [--clean] [--report-only] [--add]
                                   LLVM source-based coverage (line, region, branch)
                                   of crates/, sim/, xtask/: target/orpheus/coverage/
  metrics [--elf PATH]             append this commit's coverage and firmware
                                   size/stack rows to metrics/*.csv
  gate [--no-dev] [--coverage] [--m11]
                                   the milestone gate (07 §6); --coverage adds the
                                   coverage report, --m11 enforces 100 % + ASan + Miri
  dev <subcommand>                 talk to the player (see `cargo xtask dev help`)
  prof DIR [--update-hot NAME [--lines N] [--ro-lines N]] [--window-ms N] [--top N]
                                   report a capture of `dev prof` again (T-8, 07 §5.6;
                                   no player): against the current layout and hot.toml
  drain report FILE.csv [FILE…]    battery-logger files (PWR-5): duration, mV drop,
                                   mV/h (end points and fit), time per clock level
                                   and playing, a comparison table
  brand [--check]                  palette contrast (web and RGB565) and the generated
                                   brand assets in docs/brand/generated/ (BRAND-1);
                                   --check fails if they are not current
  site [--check]                   the website into target/orpheus/site/ from site/ and
                                   the Markdown in docs/user, docs/dev (WEB-1); --check:
                                   internal links, screenshots, page limits
  site shots [--check]             docs/shots/: the golden images the documentation
                                   references, scaled x2 (DOC-2)
  wasm [--demo] [--record] [--test [--browser chromium|firefox]]
                                   Orpheus in the browser (WEB-2) into
                                   target/orpheus/site/try/pkg/ (pinned wasm-bindgen
                                   and wasm-opt), size budgets, the demo bundle
                                   try/pkg/demo.bin; --demo downloads the sources of
                                   sim/web/demo/sources.toml (SHA-256 checked) and
                                   derives sim/web/demo/card/ (ffmpeg), --record adds the
                                   sizes to metrics/static.csv, --test runs the page's
                                   self-test
  demo-card                        the player's demo card tree in target/orpheus/demo-card/:
                                   the browser's files plus complete recordings and
                                   full-size pictures (downloads into the cache, ffmpeg);
                                   upload: `dev demo-card --outside-orpheus`
  jack-measure REC.wav [--fs-volts V]
                                   the output's swing, response, phase, crosstalk and
                                   droop from a line-input recording of
                                   tests/jack/output.txt (U-AUD-15, 07 §5.11; reads the
                                   file, talks to no player)
  meas run PLAN.toml [--input NAME [--rate HZ]] [--run N] [--rig FILE]
                                   a measurement run with the cable out (07
                                   §5.11, docs/dev/how-to/measure.md): arms the player,
                                   says when to swap which cable, records the
                                   named input after a typed yes, fetches the
                                   log and analyses it
  meas pull N                      fetch the log of run N (after a run that
                                   was cut off) and analyse what there is
  meas analyse DIR [--rig FILE]    a run's files once more
  meas report DIR [--record [--accept]]
                                   its HTML page; --record: into
                                   metrics/meas/history.csv, --accept: what
                                   later runs are compared with
  meas plan PLAN.toml              check a plan, say what it does
  meas signals DIR                 the signals as WAV files
  meas signal NAME REC.wav [--rig FILE]
                                   the figures of one signal in any recording
                                   (the reference player's, played by hand)
  meas rig-check --signal OUT.wav | REC.wav --input NAME [--out FILE] |
             --input NAME --output NAME [--rate HZ]
                                   what the recording chain itself does, as a
                                   correction file (local/meas/rig.json); the
                                   last form plays and records, after a typed
                                   yes
  screens [--check]                docs/screens/: every screen by app, pages that point
                                   to the golden images (UI-7); --check fails if a
                                   golden image was added or removed since
  settings-matrix [--check] [--strict] [--manifest PATH]
                                   setting -> effect coverage (VER-13, 07 §5.12): every
                                   setting of the tree against tests/settings/effects.toml
                                   (entries, contexts, tests that exist and are not
                                   ignored, device checks); --check fails on an error,
                                   --strict also on a reviewed exclusion (alias:
                                   `settings coverage`)
  verify-report [FILE]             the inventory tables of the verification report
                                   (docs/verification/, VER-11) made anew from the
                                   files in the tree
  tts-lexicon [--check] [--budget BYTES]
                                   the speech engine's exception lexicon from CMUdict
                                   and Gutenberg word counts (TTS-1): src/lexicon.bin,
                                   data/eval.tsv, data/lexicon-report.txt in
                                   crates/orpheus-tts; --check fails if not current
";

fn main() -> ExitCode {
    if let Some(r) = samebytes::wrapper() {
        return match r {
            Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            Err(e) => {
                eprintln!("xtask as rustc's wrapper: {e:#}");
                ExitCode::FAILURE
            }
        };
    }
    let mut args = Args::from_env();
    let Some(cmd) = args.next_positional() else {
        eprint!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let r = match cmd.as_str() {
        "build" => build::cmd_build(&mut args),
        "bringup" => build::cmd_bringup(&mut args),
        "bt-controller" => bt_controller::cmd(&mut args),
        "install-files" => build::cmd_install_files(&mut args),
        "install-release" => release::cmd_install(&mut args),
        "release" => release::cmd_release(&mut args),
        "boot-emu" => build::cmd_boot_emu(&mut args),
        "backup-tool" => build::cmd_backup_tool(&mut args),
        "pagelink" => pagelink::cmd(&mut args),
        "check-resident" => resident::cmd(&mut args),
        "size" => size::cmd(&mut args),
        "stack" => stack::cmd(&mut args),
        "bank-run" => bank_run::cmd(&mut args),
        "same-bytes" => samebytes::cmd(&mut args),
        "hot" => hot::cmd(&mut args),
        "per-block" => perblock::cmd(&mut args),
        "per-step" => perstep::cmd(&mut args),
        "test" => test::cmd(&mut args),
        "gate" => gate::cmd(&mut args),
        "cover" => cover::cmd(&mut args),
        "metrics" => metrics::cmd(&mut args),
        "dev" => dev::cmd(&mut args),
        "prof" => dev::prof::report_cmd(&mut args),
        "drain" => drain::cmd(&mut args),
        "brand" => brand::cmd(&mut args),
        "site" => site::cmd(&mut args),
        "screens" => screens::cmd(&mut args),
        "wasm" => wasm::cmd(&mut args),
        "demo-card" => demo::cmd(&mut args),
        "tts-lexicon" => tts::cmd(&mut args),
        "jack-measure" => jackmeas::cmd(&mut args),
        "meas" => meas::cmd(&mut args),
        "settings-matrix" => settings_matrix::cmd(&mut args),
        "verify-report" => verreport::cmd(&mut args),
        // `settings coverage` is the same report (VER-13).
        "settings" if args.next_positional().as_deref() == Some("coverage") => {
            settings_matrix::cmd(&mut args)
        }
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        other => Err(anyhow::anyhow!("unknown command `{other}`\n{USAGE}")),
    };
    match r {
        Ok(verdict) => {
            if !verdict.is_empty() {
                println!("xtask {cmd}: {verdict}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xtask {cmd}: FAILED: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod manifest_tests {
    /// 2026-11-25: `tests/settings/effects.toml` held unescaped quotes in
    /// three Salvo oracles and was not TOML (only searched as text then);
    /// the VER-13 gate parses it, so it must parse.
    #[test]
    fn regress_settings_manifest_is_valid_toml() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/settings/effects.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        let v: toml::Value = toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(v.as_table().is_some_and(|t| !t.is_empty()));
    }
}
