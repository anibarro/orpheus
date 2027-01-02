# orpheus-mp4

The MP4/M4A container (ISO 14496-12, QuickTime's variants of it) for
Orpheus (04-audio §4.5, WP AU-10), written from the specification's
behaviour.

`Head` walks the boxes once, before `inspect`, and answers with an
`Mp4Track` (`orpheus-audio::mp4`): the codec and its configuration, where
the sample tables are, what to trim (`iTunSMPB`, else the edit list, else
the samples' own playing time). `moov` may come before or after the media.
The first AAC or ALAC track is taken; fragmented files (`moof`) are refused.

`Track` is the cursor the decoders read through. It keeps two windows of
the tables in the arena (256 chunks, 256 sample sizes: about 3 KiB) and
asks for a `Goto` when a window runs out or the media goes on elsewhere.
In a file written in one piece the chunks follow each other, so once a
window of frames has ended where the table said, sizes are no longer read:
a song costs one visit to its tables. After a damaged frame the sizes are
used again, so that only that frame is lost.

No bytes are read here: `NeedData` and `Goto` go to the caller, which owns
the ring.
