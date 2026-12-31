# REL-1: everything for a first release except publishing it (2026-12-30)

Branch `wp/rel1`. The owner decided that the website offers first install,
update, backup and restore. **No player was touched, nothing is published,
tagged or uploaded.**

## Done

1. **Files on the site.** `site/release.toml` names one release (tag, version,
   size and SHA-256 of each file). The Pages workflow downloads it with the
   job's read token in one step, `xtask install-release --from DIR` checks
   every file, the `.ofw` as a whole, its version and both boot stages. *No
   entry* (now): the site is built without release files and the page says so.
   *Another file or none*: the job fails and the published site stays, because
   a site that silently lost its files would also lose the repair and the way
   back. Pull requests get no token and no files (a test reads the workflow).
2. **`cargo xtask release [--draft]`**: files, `manifest.json`, `SHA256SUMS`,
   notes from the changelog, the new `release.toml`. Steps, publishing and
   taking a bad release back: docs/dev/how-to/release.md.
3. **Stage 1**: the comparison is in 02 §2.2. New: `boot-emu` test
   `cold_start` (40 starts with random RAM, core and peripheral registers,
   five damaged stage 2s each) and `boot-emu --compare FILE`.
4. **Install page**: Back up, First install, Update, Restore, always visible,
   with what each needs. First install and restore each have their own box.
   Every error ends with the next step (`site/install/advice.js`). "Continue"
   appears at once after a break. Chromium test: restore byte for byte, two
   tabs, a first install that breaks off and goes on, Continue after a new
   start of the page, the page without a release.
   Fixed on the way: *Start the other firmware* was switched on after every
   step, whatever the slots held (the write itself was refused).
5. **Volunteers**: docs/dev/test-install.md and an issue form.

## For the owner

* **Which stage 1 for other people**: recommended is the Rust one, unchanged,
  published only after it has started a player from power-off. It ran from the
  NOR once, after a watchdog restart. `ym03boot1` has the longer record but
  starts a damaged stage 2, and the key for recovery is in stage 2. If no
  power-off start can be had before the release, `ym03boot1` is the
  alternative; it needs a licence statement (next point).
* **Licence of `ym03boot1`**: no licence or author line, and the companion
  repository has no licence file. All its commits are the owner's. Nothing in
  it was found in the Rockbox tree except the same SPI read sequence in the
  owner's own port (`pager-atj2157.c`), which upstream Rockbox does not have.
* **Version**: 0.1.0, as the workspace says, marked as a pre-release on GitHub.
* The changelog's section for 0.1.0 is a draft (below).
* The musl targets for the Linux programs are not installed here.
* A first install from the original firmware needs a Linux computer once.

## Not run

Anything on a player; real WebUSB; `gh release download` and the workflow
itself; the Linux programs of a release; `xtask gate`; a release that is no
draft.

## Run

`boot-emu` 21 of 21 (Unicorn 2.1.4); `site --check`; `xtask wasm`; the
installer's Node suite 11 of 11 and its Chromium run, with and without release
files, eight times in a row on a busy machine (a screenshot of a tab in the
background had made it hang; fixed); xtask tests 294; fmt; clippy for xtask;
`release --draft`, its files on the site, and one spoiled file refused.
Nothing in `fw/` or `crates/` was changed.

## Release notes for 0.1.0: the draft (2026-12-31, branch `wp/notes`)

`CHANGELOG.md` has `[0.1.0]` for readers who do not know the project; its first
paragraph has 231 bytes. The list kept until now stands unchanged below it,
under "Before 0.1.0" (not part of a release's notes). The manual, the README,
Home and the Install page say the same as the notes.

**Places to fill in** (`[OPEN: …]` in the changelog, a comment on the two install
pages):

1. Tested players: first install, start from switched off, update, restore.
2. On which player and day the released files themselves were tried.
3. Joins per format: in "What it can do" and in the known issues.
4. The recorder's figures, and a tape of more than 20 minutes.
5. Battery saver between songs: the owner's decision.

**A remark was removed** where the player has shown it since (DEVICE-2026-12-25,
USER-CHECKS): stereo and RDS, the recorder with microphone and radio, recording
as FLAC (180 s without a restart), thumbnails, full size, rotation and Delete in
Pictures, playlists and `.cue`, WAV at 96 and 192 kHz and FLAC at 96, reading
aloud and radio tapes (they run; not judged by ear).
**It stays** for: rename and new folders, lyrics, wallpaper, pictures beside
music, alarms with music or radio, the month of steps, an update from the card,
playlists from a computer, ALAC, WavPack and Monkey's Audio at 96 kHz, a real
site with the Authenticator, starting a PC from USB Drive.
