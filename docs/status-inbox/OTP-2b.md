# OTP-2b: `TextEntry`, accounts by hand, rename, passphrase (2026-12-25, host only)

Feature `otp-entry`: **off in the firmware** (it fits, below), in the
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
  left something to finish. It is written only when blank, beginning with
  our magic, or proven ours; otherwise changes work as before and the log
  says `vault: 0x7D9000 is not ours`. It is blank in both factory dumps, and
  `install-full` erases it.
* **The proof** (lead's decision, 2026-12-25) is for a cut in the journal's
  own erase or first word, which can leave any bytes: a mark in reserved
  bytes of the vault sector (`0x060`, `7D9000=J`), programmed by a change
  while `0x7D9000` is blank or has our magic, before that sector is written
  or erased. With it, unreadable bytes there are erased at the next start.
  An older image reads a marked vault as any other (its own `vault.rs` of
  2f375752 runs in the tests), and its writes drop the mark.
* The **wipe question** says "Every account is gone for good." It does not
  ask for the PIN (lead: a forgotten PIN needs it).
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

**Firmware, measured** (`xtask build`, default features, tree merged with
a5eacb9e, the code banks):

| | `otp-entry` off | on | budget |
|---|---|---|---|
| resident | 59,304 B | 59,384 B (2,056 B free) | 61,440 B |
| `.bss` | 139,712 B | 140,080 B | 147,456 B |
| stack margin | 13,596 B | 13,012 B | ≥ 4,096 B |
| room for code | 56,922 B | 55,670 B | ≥ 16,384 B |
| common code pages free | 6 | 6 | ≥ 4 |
| bank "system" free | 34,398 B | 21,838 B | |
| room in the slot | 282,624 B | 249,856 B | ≥ 65,536 B |

`size --check`, `check-resident`, `stack --check` and `bank-run --static`
pass for both. With `otp-entry` on the image keeps what the lead asked for (4
common pages, 500 B of resident memory, 32 KB of room for code). It stays
**off**; the lead switches it on after the room plan. The build with it found
a recursion in the app's screen (`typing_ready` and `begin`), which `stack
--check` refuses: fixed.

Before the banks, on 97f0756c, the journal and the mark made the image one
group of 16 KiB too large. The vault's storage calls are plain functions
since then, not futures: 4.2 KB less code.

**Where the journal's code is.** In the authenticator's bank, which is called
"system" (`resident.toml`; there is none called "authenticator"): all of
`Vault<NorVault>`'s journal functions, the recovery inside
`Authenticator::load`, and `NorVault`'s `Storage` functions. None of it runs
with interrupts masked. What does is the NOR driver, resident as before:
`nor::erase_sector` and `nor::program_page` for the whole operation, with
`command`, `send`, `cs_low_continue`, `wait`, `wait_ready` and `status`;
`nor::read` per read of the bus. `program_page` copies its data to the stack
first, so that may lie in a bank or in paged read-only data.

**Tests.**

* Vault: `orpheus-otp/tests/powercut.rs`, 15 tests as the firmware has it
  and 18 with `otp-entry`: import, Next code, PIN change, add, delete, move,
  compaction, set-up and wipe, passphrase changes and rename, each cut at
  every NOR write in five ways, the recovery cut again, from a vault with
  the mark and from one without (so the first claim is cut too). After every
  cut and a start the journal sector is blank. After each cut also the older
  image's own code, which reads, changes or replaces the vault. The model
  of the NOR refuses a first write or an erase of the journal sector before
  the mark is there. Six deliberate faults are caught: a foreign sector
  without a mark erased; one claimed; a newer firmware's vault taken for
  proof; the mark ignored; no claim before the first write; none before the
  erase. (Earlier: always replay the journal.) The older-image test found
  that a half-erased vault sector could pass there for a vault with a wrong
  PIN: the magic is cleared first now.
* The present secret: a service test (once per proof, not after a lock, the
  counter kept over a restart) and journeys for PIN and passphrase.
* Fuzz, 240 s each on a busy machine, no crash: `otp_journal` 22,325 runs
  (with and without the mark; three new seeds), `otp_vault` 76,186,
  `otp_uri` 9,303,227.
* `TextEntry`: unit tests and the property `any_keys`; simulator journeys
  (`auth_entry.rs` 13, `auth.rs` 11), one with the display turned by 180°;
  the screen reader's lint over 12 more screens; 122 new goldens; six
  existing ones changed (`auth_change_pin_*`: "Current PIN").
* Gate steps, run singly on that tree: fmt and clippy (both, and the
  firmware's with `otp-entry`), `test host`, `test golden`, `settings-matrix
  --check`, `brand --check`, `site --check`, `build`, `size --check`,
  `check-resident`, `stack --check`, `bank-run --static`: pass.
* Not run: anything on a player; the gate as a whole; coverage, ASan, Miri; `bank-run`'s emulator part (no Unicorn here);
  `ui_keys` (it cannot reach the typed screens).
* `cargo test -p orpheus-apps` alone passes since the merge of 97f0756c.

**Questions for the owner or the lead.** (The conservative answer is what is
built.)

1. 6,000 PBKDF2 iterations stay until measured on the player.

**Limits.** No journal in the dual-boot layout, so no PIN ↔ passphrase
there. Firmware from before this package does not finish a journal. If a
cut leaves unreadable bytes at `0x7D9000` and an older image then changes
the vault before this firmware has started once, the mark is lost with that
write: the sector stays as it is and changes are without the journal. No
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
  no `vault: 0x7D9000 is not ours`; the vault sector has `7D9000=J` at
  `0x7DE060` after the first change.
* Import, Next code, Change PIN, reboot: the vault opens. A reset during
  repeated Next code leaves a vault that opens.
* **Music playing during Next code**: a change now erases two sectors
  instead of one, and interrupts are masked during an erase.
* The time of a derivation; the stack's high-water mark after an import and
  a PIN change.
