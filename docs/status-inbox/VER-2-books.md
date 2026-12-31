# VER-2, last part: books (2026-12-30)

orpheus-books without `shelf.rs`, `convert.rs` and `files.rs`: those three
are being changed in wp/ver5 (memory lent while paused, the first step
split, the position saved in steps) and their error paths come after it.

## Faults fixed (rows in `docs/regressions.md`)

None hangs or resets the player or touches the owner's files. The first six
left a wrong or shorter text in `/.orpheus`, which was then taken for the whole
book at every later opening.

* EPUB, a chapter with more than 16 contents entries: while further entries
  were read, the job did not say that it holds the lent memory. Music started
  just then, and the rest of the chapter was unpacked from what the music
  left.
* EPUB, one failed card read: a chapter missing or cut off, or the book
  refused. Now read again, up to three times.
* EPUB, a bad sector in the zip's directory: chapters left out without a
  word. Now each has its "[damaged]".
* EPUB, a card that is full or fails while the tables are written: chapters
  left out without a word. Now the book cannot be opened, and the next
  opening tries again.
* EPUB, a package document that breaks off: the book was shorter without a
  word. Now "[damaged]" at its end.
* EPUB, a chapter whose first piece was a few bytes long: its encoding
  guessed wrong.
* Markdown that begins with a rule (`---`) was an empty book, or lost its
  text up to the next rule. Front matter is now ended by the first line that
  cannot be front matter.
* Text: a form feed at the start of a line and U+2029 did not end the
  paragraph.
* A UTF-8 file that says `utf-16` (EPUB, FB2) was unreadable.

A book converted before this keeps its old text: the cache is only made anew
when the file changes. A book that shows one of these faults is repaired by
copying it to the card again (or deleting `/.orpheus/cache/books`).

Two like them in `shelf.rs` were reported to its owner (wp/ver5): a failed
read ends a TXT, Markdown or FB2 book there, and failed writes of the text are
ignored.

## Removed, no caller

`Epub::offset`, `Inflate::total`, `Xml::in_text`, `Name::folder`;
UTF-16 as a declared encoding.

## Not covered, and why (no exclusion entered; pending owner)

* `let Stage::Doc(d) = … else`, `let Stage::Text(c) = … else` in `epub.rs`:
  the stage is set where the state is (`local_step`, `start_text`).
* `inflate.rs`: a code-length symbol above 18 (the table has 19 symbols).
* `epub.rs` `data_step`, "more wanted, nothing left": `Inflate::run` answers
  `Truncated` itself when the input has ended.
* `? ` on slices that the check before them allows, `Default` of types that
  are made with `new`.
* `BOOK_CAP`, `MAX_ITEMS`, `MAX_TOC` reached: books of 64 MB of text, 8,192
  files, 4,096 entries; the comparisons are there, no test makes such a book.

## Coverage and checks

Lines / regions / branches of the 14 files: 95.5 / 95.8 / 84.7 % before,
96.9 / 97.3 / 89.6 % after; of the whole crate 94.8 / 95.1 / 82.0 → 95.8 /
96.3 / 85.5 %.

On ef0a0e8e (next-image 6a5384e1 merged): host, golden, settings-matrix,
site, codecs, xtask tests, both clippies, fmt, firmware build, size,
check-resident and stack pass (resident 60,320 B, margin 10,628 B, slot
1,875,968 B). Fuzzed for 60 s each on dfcfa1c2, no finding: books_convert,
books_epub, books_layout, books_say, books_zip.

Not run: anything on the player. There: an EPUB with a long contents list
opened anew, music started while it is prepared, then stopped; its text is
whole and without "[damaged]".
