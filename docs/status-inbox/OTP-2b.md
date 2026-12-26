# OTP-2b: `TextEntry`, accounts by hand, rename, passphrase (2026-12-25, host only)

Feature `otp-entry`: **off in the firmware** (no room, below), in the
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
* **The vault's journal, in every firmware** (06 §5.2 "as built"; lead's
  decision, 2026-12-25). Every change of the vault (an import, "Next code",
  a PIN change, delete, move) erased its only sector first, so a power cut
  in that moment lost all accounts. Now the new contents go to NOR
  `0x7D9000` first; a cut leaves the old vault or the new one. No migration:
  the sector is used when a change happens, and a start writes only if a cut
  left something to finish. It is written only when blank or beginning with
  our magic; otherwise changes work as before and the log says `vault:
  0x7D9000 is not ours`. It is blank in both factory dumps, and
  `install-full` erases it.
* **An older image in the other slot after a cut** finds the old vault or
  the new one, except when the cut fell between the vault sector's erase and
  its commit word: it says "Vault damaged" then, and a start of this
  firmware brings the accounts back. What the older image changes meanwhile
  stays. Only a wipe there without a new vault is undone.
* **Another PIN or passphrase needs the present one first**, also in the
  shipped firmware (Menu › Change PIN), refused by the service itself. It is
  an unlock attempt with its counter and delays; a wrong one locks the vault.

**What the screen reader says of a masked field**: the prompt, "5
characters", and the key under the cursor. Never the text nor the revealed
character. The cursor's key has to be spoken, as on the PIN pad.

**Secrets.** Buffers wiped on drop, clear and delete; what is typed is wiped
at lock, screen-off, 60 s without a key, and with the key before a reboot
into ADFU. No `defmt` or `Debug` output of any. A screenshot of a masked
field shows at most the one revealed character. Goldens and tests use RFC
4226/6238 secrets and made-up phrases.

**Firmware, measured** (`xtask build`; base: wp/au12b-device):

| | base 2f375752 | this, `otp-entry` off | budget |
|---|---|---|---|
| resident | 59,916 B | 59,916 B | 61,440 B |
| `.bss` | 139,448 B | 139,448 B | 147,456 B |
| stack margin | 13,316 B | 13,252 B | ≥ 4,096 B |
| paged code / rodata in sections | 1,035,702 / 331,462 B | 1,042,866 / 332,062 B | |
| room for code | 10,647 B | 2,669 B | ≥ 16,384 B |

7,978 B less room, nearly all of it the journal (7,648 B when measured alone
on acb1278d): 7.2 KB of code, more than the 5 KB estimated before, and
0.6 KB of read-only data. `size --check` fails on the base too, until PG-4.
With `otp-entry` on, the firmware compiles and passes clippy but **cannot be
packed** (33 groups of 16 KiB, the window holds 32), so it has no figures.

**Tests** (tree merged with wp/au12b-device 2f375752).

* Vault: `orpheus-otp/tests/powercut.rs`, 10 tests as the firmware has it
  and 13 with `otp-entry`: import, Next code, PIN change, add, delete, move,
  compaction, set-up and wipe, passphrase changes and rename, each cut at
  every NOR write in five ways, the recovery cut again; after each cut also
  an older image that reads, changes or replaces the vault; a foreign sector
  that must stay byte for byte; a start that must write nothing. Two
  mutations (always replay the journal; take a foreign sector for ours) are
  caught. The older-image test found that a half-erased vault sector could
  pass there for a vault with a wrong PIN: the magic is cleared first now.
* The present secret: a service test (once per proof, not after a lock, the
  counter kept over a restart) and journeys for PIN and passphrase.
* Fuzz, 240 s each on a busy machine, no crash: `otp_journal` 9,581 runs
  (now also: a sector without our magic is never written), `otp_vault`
  37,002, `otp_uri` 5,950,022.
* `TextEntry`: unit tests and the property `any_keys`; simulator journeys
  (`auth_entry.rs` 13, `auth.rs` 11), one with the display turned by 180°;
  the screen reader's lint over 12 more screens; 122 new goldens; six
  existing ones changed (`auth_change_pin_*`: "Current PIN").
* Gate steps, run singly: fmt, clippy (both, and the firmware's with
  `otp-entry`), `test host`, `test golden`, `settings-matrix --check`,
  `brand --check`, `site --check`, `build`, `check-resident`,
  `stack --check`: pass. `size --check`: fails, as the base.
* Not run: anything on a player; the gate as a whole; coverage, ASan, Miri;
  `ui_keys` (it cannot reach the typed screens).
* `cargo test -p orpheus-apps` alone fails in `id_tests` (it needs the
  feature `screen-reader`, which the workspace run has). Not from here.

**Questions for the owner or the lead.** (The conservative answer is what is
built.)

1. A power cut in the journal's own erase (about 50 ms of each change) can
   leave bytes that do not begin with our magic. By the rule above they are
   not erased, so that player then works without the journal, with one log
   line and nothing on screen. The vault itself is whole. A mark in the
   vault sector ("the journal is being erased") would prove such a sector to
   be ours. May it be erased then?
2. Wipe vault… does not ask for the PIN: it is offered on the locked pad
   too, for a forgotten PIN. Keep?
3. 6,000 PBKDF2 iterations stay until measured on the player.

**Limits.** No journal in the dual-boot layout, so no PIN ↔ passphrase
there. Firmware from before this package does not finish a journal. No
accented letters.

**User checks wanted** (a **test vault**: `Wipe vault…` first, never the
owner's accounts):

* Change PIN: does it ask for the present PIN, and does a wrong one lock?
* Only with a firmware that has `otp-entry`: Add by hand… with a test site's
  key; is the code the same as on another device, and is typing 32
  characters bearable? Set a passphrase, leave, unlock; turn the player off
  and unlock again.

**Lead's device checks** (test vault only; after `backup-verify`):

* `0x7D9000` is blank before the first change and after it, and the log has
  no `vault: 0x7D9000 is not ours`.
* Import, Next code, Change PIN, reboot: the vault opens. A reset during
  repeated Next code leaves a vault that opens.
* **Music playing during Next code**: a change now erases two sectors
  instead of one, and interrupts are masked during an erase.
* The time of a derivation; the stack's high-water mark after an import and
  a PIN change.
