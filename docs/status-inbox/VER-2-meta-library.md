# VER-2, third part: meta, then library, index, books, midi, dsp (2026-12-26)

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
