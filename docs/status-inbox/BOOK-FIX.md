# BOOK-FIX: Books and the card (2026-12-30)

On the host only; nothing here has run on the player.

## What was done

* **A paused song no longer blocks a new EPUB.** A song that came back paused
  (at start-up, or by a pause) held the memory the preparation needs, so the
  book stayed at "Stop the music to prepare this book." The decoder now goes,
  and Play opens the file at the same place. The speed setting stays.
* **A conversion makes its files in steps of their own** (the text's file, its
  empty head, the contents file, the converter), then converts.
* **A card that fails for a moment** no longer cuts a TXT, Markdown or FB2
  book short, or leaves a hole in it, for good. A read is tried four times; if
  a read or write still fails, the screen says "The book could not be read."
  and the next opening prepares the book anew.
* **The place in a book is saved whole or not at all**
  (`Volume::save_step`), and a page left open while the player saves 12 other
  files can still be turned (`Volume::keep`).
* **Every book is prepared once more** at its next opening
  (`files::NORM_VERSION` 2), because the texts made before may have these
  faults or those of VER-2 (`VER-2-books.md`). The place and the bookmarks
  stay. The position file now says how long its text is; if the new text has
  another length, they go to the same share of the book, at the start of a
  paragraph or word. An older firmware still reads the file.

## Numbers

* Code lines loaded in the worst step (`xtask per-step`): preparing 94 (was
  103; exception 110 → 100), index 61 (exception 70 → 66), search 83
  (exception 88, unchanged), writes 60 (budget 60).
* Resident 60,092 B, bss 141,064 B, slot 1,859,584 B, stack margin 11,356 B.
  `Books` 12,800 B, as before.
* `stack.toml` names the drop code of `Server::serve` and `chores` under
  `bank_jobs`. The check then stops there too; the reason is beside it.

## Known limits

* A book cut short by a failed read had its place in the short text. In the
  whole text the same share is a later passage than the one last read.
* If a preparation or a layout waits while 12 other files are saved, it
  starts again, and the clusters it had written may stay marked as used.
* The index step costs 61 loads and the EPUB and FB2 steps 94 and 85, over the
  budget of 60: functions that share cache lines (`hot.toml` could place
  them).

## User checks

* Play a song, pause it, open an EPUB that was never open: it is prepared.
  Play: the song goes on where it was.
* Open a book you were reading: it is prepared once more, then shows your
  place. Its bookmarks lead to the same passages.
* With a book open, use other apps for a while (a game, favourites, the
  queue), come back and turn the page.
