# VER-2, third part: meta, library, index, midi, dsp (2026-12-26)

Books comes last: another package changes that crate now.

Branch `wp/cover`. Host work; **nothing here has run on a player**.

## orpheus-meta (tags, lengths, lyrics)

| | lines | regions | branches |
|---|---|---|---|
| before | 91.2 % | 90.5 % | 73.5 % |
| after | 98.7 % | 98.0 % | 91.4 % |

What is left are mostly `?` on reads whose length was checked before, and
branches of the tests themselves.

Faults found, each with its `regress_` test (`docs/regressions.md`):

* **Hang.** A WAV or AIFF chunk of 0xFFFFFFF8 bytes kept the library's scan and
  the opening of the track in an endless loop (94ae1654). Only where addresses
  have 32 bits, so no host test, sanitizer or fuzzer of ours could show it.
* **Possible reset.** Tags of a file shorter than its directory entry says.
* Wrong display: long lyric lines in another alphabet; APE totals and gains over
  those of ID3v2; the first release's year over the album's; an MP4 cover longer
  than its item. An ID3 data length of more than the frame has is capped.
* Lyrics with times (`SYLT`, not used by the firmware) at the end of a file.

Removed as dead: `MetaError` (nothing raised it; `TagReader::step` and
`read_all` answer directly now), the `fill` argument of the ID3 and Vorbis
comment readers, `Text::clear`.

The tests also ran as a 32-bit program (Miri, i686), except the random damage
and corpus tests, which are too slow there.

## orpheus-library (build, queries, journal)

| | lines | regions | branches |
|---|---|---|---|
| before | 93.1 % | 91.3 % | 78.2 % |
| after | 95.6 % | 95.6 % | 87.1 % |

(The table from the screens' lists to the library's counts as not run, 16
lines, though `the_screens_lists` runs it: the coverage tool's fault.)

Faults found, each with its `regress_` test:

* **The library could never be renewed.** One damaged or unreadable place in
  the old library ended every later scan with an error, "Rebuild library"
  too. It is read anew now.
* **No library at all** because of one unreadable music file, or of one folder
  with a broken cluster chain. Now the rest is listed.
* **A recording stayed unlisted.** Asked for during a scan, the next scan was
  forgotten when the running one ended (firmware, `library.rs`; the logic is
  `orpheus_library::Wanted` now). No data lost: any later scan lists it.
* **A repeat was taped again** after the song had been recorded and deleted
  four times since the last scan.
* Folders that contain each other (damaged card) let the scan write its queue
  without end: limited to 2 MiB.

* **Reset.** Wrong data read back from the scan's own sort files (a failing
  card, no error reported) gave lengths that were used unchecked: a panic.
  Every item is checked now, and the scan ends with an error or starts over.

None of them touches music. The builder is tested with a
storage error at every single access of a first build and an update, every
query with one at each of its accesses, with wrong data at every read, and a real FAT32 and exFAT image with
files and a folder deleted at 24 moments of a paused scan.

I/O of an unchanged update as before (1,000 files: 969,287 B read, 507,432 B
written; 5,000 files: 5,835,239 and 3,531,289).

Limits: a storage error while a *folder* is read still ends the scan, and the
old library stays in use. "Rebuilt anew" costs the time of a first scan.

Arms that only the compiler asks for (no exclusions entered; pending owner):
`build.rs` `return Err(Corrupt)` where `Work` has the wrong phase (3), and
`unreachable_init`; `query.rs` `queue` with a list that is not of tracks.

Not tested: `card.rs` opening a file that was not the last one read, which the
builder never does.

## orpheus-index (folder listings, the sort)

| | lines | regions | branches |
|---|---|---|---|
| before | 94.1 % | 92.4 % | 86.4 % |
| after | 96.0 % | 94.5 % | 90.3 % |

* **Hang**, in the listing's merge and in the sort that the library uses: a
  length read back wrong, larger than any item of this sort but smaller than
  the format's limit, does not fit its buffer; the merge read 0 bytes for
  ever. Now it is refused (`Corrupt`), and the listing is built again.

What is left in `card.rs` (a third open file closed for a fourth, files in a
folder of their own) runs in the library's tests on real images. The checks
of the sort's callers (wrong phase, scratch too small) have no caller that
could fail them.

An old library is read as before, no rebuild: one written by the code before
this package (a2dcce45; 1,500 tracks) is byte for byte what the new code
writes, opens, verifies, and its update reuses all 1,500 tracks.

## orpheus-midi

| | lines | regions | branches |
|---|---|---|---|
| before | 92.6 % | 93.0 % | 85.2 % |
| after | 95.8 % | 95.7 % | 89.7 % |

* **A track stayed silent.** One failed read of the card while a song played
  ended that track for good, also after going back in the song, and the empty
  block stayed in the cache. Now the track is whole again after a seek or a
  restart, and the next request reads the card again. No reset, no hang.
* The parser was read line by line for sums that wrap in 32 bits and for
  lengths taken from the file: none found.

Removed, no caller: the tempo map (`TempoMap`; `summary` gives the song's data
alone now), `Smf::track_range`, `SliceSource::reads`, `Sequencer::held`,
`MidiPlayer::options` and `bpm`. What is left in `gm.rs` are `const fn` that
run in the compiler.

## orpheus-dsp

| | lines | regions | branches |
|---|---|---|---|
| before | 93.3 % | 94.1 % | 88.3 % |
| after | 95.7 % | 96.3 % | 89.9 % |

No fault found. New tests: 24-bit output (no player uses it yet), a band that
changes its shape while it sounds, formats the chain refuses, filter values
nobody can mean. Removed, no caller: `Chain::process_i32`, `seed_dither`,
`equalizer`, `Equalizer::cascade`, `design_f32`, `Coeffs::from_f32`,
`cross_level`. No function that runs per block was changed.
