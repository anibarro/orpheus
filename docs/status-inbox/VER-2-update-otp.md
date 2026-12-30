# VER-2, second part: update, otp, and three things left from the decoders (2026-12-26)

Branch `wp/cover`, on b28bacf9. Host work; **nothing here has run on a player**.

## Done

* The notices "Too fast, now ..." go through `player_changed` and wake the UI
  (965b5104); Speex fits its four lines again (b923ce6f).
* Vorbis with a page missing (6d2aa55c): a gap instead of a packet of noise.
  Done in `orpheus-ogg`, not in the decoder.
* MP3s joined with `cat` play to the end (73f8f1fe). Looked at only in files
  more than 16 KiB longer than the Info tag says, at the end of the count: four
  frames of the same kind in a row, tags stepped over. A normal file ends at its
  count without reading what lies behind it. Shown length: estimated from the
  first part's bytes if the file is at least twice as long; between that and
  16 KiB more, the first part's (the player cannot tell a second part from a
  tag with a cover before it gets there), so seeks stop there and the
  position runs past the length. The first part's end is trimmed as before; a
  seek behind it lands early by that trim (under 0.1 s at 44.1 kHz).
* The library's length of an MP3 (`orpheus-meta`): count of 0 frames (showed
  0:00), tag with frame checksums, joined files. Files already in the library
  keep their old length until it is built anew.
* `orpheus-update`: every refusal of a damaged, cut or foreign image; one fault
  in every flash access; the order "write, verify, then the old slot's word";
  an abort at every stage; the switch from every state with a cut everywhere.
* `orpheus-otp`: one fault (refused, done but reported as failed, lost without a
  word) in every flash access of every change, with and without the journal;
  damaged headers, records and payloads.

## Coverage

Percent of lines, tests counted in for "after" (region and branch figures for
"before" were not kept per crate).

| Crate | Lines | Regions after | Branches after |
|---|---|---|---|
| update (with `boot.rs` of proto) | 97.0 → 99.8 | 99.4 | 92.3 |
| otp | 96.7 → 98.8 | 98.5 | 93.0 |

Most of the branches left are the halves of `assert!(a && b)` in tests that are
never false.

## Bugs fixed (rows in `docs/regressions.md`)

Can lose data:

* Authenticator: the flash loses the vault's commit word without an error: the
  journal, the only whole copy, was erased, **all accounts gone**. The same when
  a start after a power cut copies the journal.

Can leave the player without a firmware it starts (USB recovery, no data lost):

* An update installed from the fallback (the superseded slot running because the
  new one kept crashing) and cut short: no slot was started. The fix is in
  stage 2, in the source with its tests; **it is not on the player**. Boot code
  is the owner's decision (on the lead's list), and an update does not replace
  stage 2. Until it is installed, an update made while the player runs from the
  fallback slot is not safe against a cut. The Update screen says "Do not switch
  off" while it writes and verifies, in every update; a text of its own for this
  case would need a new field from the firmware to the screen, and was left out.

Others:

* A half-cleared magic word: the switch back did not find the old firmware.
* Authenticator without a journal: after a failed write "unlocked", then "wrong
  PIN" for the right one. A failed rewrite of the attempt bitmap: "unlocked"
  with no readable code, no PIN taken until a restart. The service would have
  set up a vault over one it could not read (no screen offers it).
* Vorbis, MP3 and the library's lengths, as above.

None can hang or reset the player.

## Size and speed

Resident RAM 59,464 B as before, stack margin 12,916 B. mp3-frame 9,350 →
9,462 B (10 lines as before), vorbis-frame 14,136 → 14,104 B, speex-dsp 4,106 →
about 3,574 B of 4,096. Stage 2: 964 → 952 B of 1,024.
Cycles a frame on the emulated M4: MP3 128 kbit/s 364.1 → 363.6 k, 32 kbit/s
281.3 → 281.2 k; Vorbis as before to the digit.

`tests/per-block/rules.toml`: `parse_heads_behind` named as rare (once per file).

## Not covered, and why

No new exclusion. Single arms that nothing reaches (proof in brackets):

* update: `guard(..)?` in `program` (the plan was checked by the same guard);
  `restored(b)?` (superseded implies restorable); the `?` of `h.get(..)` and
  `rd32` on whole headers; `try_into` of slices of fixed length in `wire.rs`.
* otp: `return 0` where HMAC refuses a key (it takes every length); `nonce_for`
  and `try_from` on slices of fixed length; `unreachable!` in `kdf`; the `?` of
  `rec_range` behind a check of the same index; `Storage::erase_journal`'s
  default (only for a storage without a journal).

Could be reached and is not tested: the `?` on a flash error in
`Vault::unlock` and `create` of the plain vault API, which the firmware does
not use (it goes through `service`, which is swept).

## Fuzz runs

2026-12-26, 60 s each on copies of the corpora in `tests/fuzz-corpus`, no finding: otp_uri
(1,600,071 runs), otp_vault (8,706), otp_journal (2,223), proto_records
(2,335,195), mp3 (9,352), vorbis (12,237), ogg (120,294), meta (714,029). The
vault, journal and decoder targets get few runs in a minute; a night would say
more. All of them run as 64-bit programs and miss sums that only wrap in 32 bits
(see VER-2-meta-library.md).

## Not run

`cargo xtask gate`, anything on a player, the documentation site
(no change in `docs/user`).

## The end of an MP3 track, for gapless albums

The decoder used to read and decode one more frame before it saw that the count
was reached; now it stops without. The sound is the same: the corpus's album in
three MP3 parts through the firmware's hand-over model (`decode_gapless`) gives
441,000 samples before and after, with the same checksum (1d4ee6784f889e17), as
long as the source it was cut from. New test
`ring_join.rs::mp3_parts_with_tags_behind_them_join_exactly`: parts with an
ID3v1 tag or an APEv2 tag of 3, 20 and 100 KB behind the sound join without a
sample more or less.

## For the release notes

MP3s whose encoder did not know their length showed 0:00 in the library.
Existing entries keep it until the library is built anew.

## For the lead

1. Stage 2: the owner decides; nobody runs `install-stage2` for this now.
2. With the next image: a joined MP3 (`cat a.mp3 b.mp3 > c.mp3`) and a gapless
   album in MP3.
3. Authenticator: open, add, delete, next code, change of PIN, a restart: in the
   simulator, with a test vault. On the player that is for the owner; the
   owner's vault is not used for tests.
