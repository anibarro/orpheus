# OTP-2b: `TextEntry`, accounts by hand, rename, passphrase (2026-12-25, host only)

Feature `otp-entry`: **off in the firmware** (no room, table below), in the
simulator behind `set:otpentry=on` (as the Jack tools: by default the
simulator shows what the shipped firmware does, which the device suite
compares). Nothing was run on a player.

**Done.**

* `orpheus_ui::widgets::text_entry` (05 §5.2 "as built"): 4 × 10 on-screen
  keyboard, letters / numbers / symbols / base32, caret, shift and lock,
  masked mode with a 1 s reveal, byte and character limits, file-name mode.
  No authenticator types: ready for playlist names (AU-12b) and Files ›
  Rename. The rule for file names is compared with `orpheus-fs`
  (`name_ok`, new and public) in `orpheus-apps/tests/file_names.rs`.
* Authenticator (05 §7.9 "as built"): Add by hand… (site, name, secret,
  form, check of the code before saving), Rename…, "PIN or passphrase?" at
  set-up, Use passphrase… / New passphrase… / Use a PIN…. The typed text
  is in the service (`orpheus_apps::auth_draft`), one implementation for
  simulator and firmware.
* Vault (06 §5.2 "as built"): a journal sector. **Found on the way: every
  change of the vault (an import, "Next code", a PIN change) erased its
  only sector first, so a power cut in that moment lost all accounts.** With
  the journal no cut does. This is part of the feature: the shipped firmware
  still has the old behaviour (question 1). The vault sector's format is
  unchanged; a vault written by the code of 2026-11-24 is a test fixture.

**What the screen reader says of a masked field**: the prompt, "5
characters", and the key under the cursor. Never the text nor the revealed
character. The cursor's key has to be spoken, as on the PIN pad.

**Secrets.** Buffers wiped on drop, clear and delete; what is typed is wiped
at lock, screen-off, 60 s without a key, and with the key before a reboot
into ADFU. No `defmt` or `Debug` output of any. A screenshot of a masked
field shows at most the one revealed character. Goldens and tests use RFC
4226/6238 secrets and made-up phrases.

**Firmware, measured** (merged with integration 028e134e, `xtask build`):

| | base 028e134e | this, feature off | this, feature on | budget |
|---|---|---|---|---|
| resident | 61,428 B | 61,428 B | 61,524 B (**84 over**) | 61,440 B |
| `.bss` | 146,576 B | 146,576 B | 146,944 B | 147,456 B |
| stack margin | 4,360 B | 4,304 B | 3,304 B (**792 short**) | ≥ 4,096 B |
| room for code | 23,400 B | 23,121 B | 2,423 B (**13,961 short**) | ≥ 16,384 B |

With the feature on `check-resident` passes; `size --check` and
`stack --check` fail as the table says. The deepest path is saving a typed
account. The first version had the journal compiled in without the feature:
5,365 B less room for code and a stack margin of 3,856 B, so it is behind
the feature too.

**Tests** (merged tree, integration 028e134e).

* Vault: 10 power-cut tests (`orpheus-otp/tests/powercut.rs`: a cut at each
  step of set-up, edits, compaction, wipe, PIN ↔ passphrase and changes of
  either; the old vault's fixture; a newer journal left alone), run with the
  feature; `xtask test host` also runs the crate without it, as the
  firmware has it.
* Fuzz, 240 s each on a busy machine, no crash: `otp_journal` (new) 16,456
  runs, `otp_vault` 58,742, `otp_uri` 19,736,771.
* `TextEntry`: unit tests and the property `any_keys` (4,000 cases). It
  found a bug in the merged run: holding OK on the delete key of an empty
  field reported an edit. Fixed, with
  `regress_text_entry_clear_of_nothing_is_no_edit`.
* Simulator: 12 journeys (`sim/tests/auth_entry.rs`), one of them with the
  display turned by 180°; 10 more screens in the screen reader's lint; 115
  new goldens `auth_type_*`; no existing golden changed.
* Gate steps, run singly: fmt, clippy (both, and the firmware's with
  `otp-entry`), `test host`, `test golden`, `settings-matrix --check`, `brand --check`, `build`,
  `size --check`, `check-resident`, `stack --check` (feature off): pass.
  `site --check`: **fails** on `docs/user/music.md` (617 words of 600), which
  comes from the merge of AU-10, not from here.
* Not run: anything on a player; `cargo xtask gate` as a whole; coverage,
  ASan, Miri; the `ui_keys` fuzzer (it cannot reach these
  screens: they need `set:otpentry=on`).

**Questions for the owner.** (The conservative answer is what is built.)

1. The journal sector is planned at NOR `0x7D9000`, unused in the full
   layout. Nothing has been written there. May it be used, and should the
   journal alone go into the shipped firmware before the rest, since it
   closes the power-cut hole for PIN vaults too? (It needs about 5 KB of room
   for code and about 250 B of stack saved elsewhere.)
2. Passphrase rule: 12–64 printable ASCII characters, 5 different, not only
   digits. Stricter or looser?
3. 6,000 PBKDF2 iterations, not calibrated to one second as 06 §5.2 asks
   (`set_iterations` is there; it needs the player and the 6 s watchdog).
   A higher count would help every PIN and passphrase.
4. Changing or replacing the PIN or passphrase does not ask for the current
   one (as Change PIN does today; the vault is open at that point).
5. The secret is masked while typed; a mistake shows only in the check. Offer
   "show"?
6. After a wrong passphrase the text is wiped and must be typed again.
7. Counter-based accounts typed by hand start at 0 (1 after the check).
8. The device id in the key derivation is still a fixed label (06 §5.4).

**Limits.** No PIN ↔ passphrase in the dual-boot layout (no journal there).
A firmware without the feature, or an older one, does not finish a journal
left by a power cut: it reads the vault sector only. No accented letters.

**User checks wanted** (only with a firmware that has `otp-entry`, and a
**test vault**: `Wipe vault…` first, never the owner's accounts):

* Add by hand… with a test site's key: is the code the same as on another
  device? How long does typing 32 characters take, and is it bearable?
* Set a passphrase, leave, unlock; turn the player off and unlock again.

**Lead's device checks** (test vault only; after a NOR backup check):
vault read, change, reboot in the full layout; that `0x7D9000` is blank before
and after; a reset (`dev reboot`) during repeated renames leaves the vault
readable; time of a derivation; stack high-water mark after rename, add and
the change to a passphrase.
