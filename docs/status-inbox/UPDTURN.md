# UPD-TURN: an update written by the running image broke off (2026-12-31)

**Seen on the player, 3 of 3** (tape-test build of `38d2298c`, `dev update` into
slot B): the watchdog after 5 to 6 s, at chunk 598, 496 and 503 of 1,888, 6 s
and 139 s after a start, with and without a song. `last reset: watchdog,
pc=0x00260234 exc=0, waiting for thread mode`. All installs before had been
written by the old image `0841bbb5`.

**Cause.** A chunk's erase and programs run inside the control request, and the
USB loop goes back to the executor only when no SETUP is there yet. Since the
code banks (PG-4) `Installer::write` lies on the same lines of the code cache
as the head of that loop, and `compress256` and `ep0_dma` on those of what
follows: about four loads of 175 µs (693 µs at the slow flash clock) between
the acknowledge and the look for the next SETUP. The host is faster. So no
other task of thread mode ran, the watchdog's among them. From the address map
of the image and the pc (the first instruction on the line that must be loaded
there); not simulated.

**Host (this helps images that run already).** `Link::update` pauses 20 ms
before a chunk when 200 ms or 32 chunks have gone by. Longest stretch without
a pause in the test, by what a chunk takes:

| A chunk takes | Longest stretch | Chunks |
|---|---|---|
| 1 ms | 32 ms | 32 |
| 4 ms | 128 ms | 32 |
| 10 ms (about what the player showed) | 200 ms | 20 |
| 45 ms (a slow host; it leaves gaps of its own) | 225 ms | 5 |
| 400 ms (the flash chip's slowest erase, every chunk) | 400 ms | 1 |

About 2 s more per update. The page uses the same code and `setTimeout`; a tab
in the background makes the pauses longer, never shorter. `dev update
--no-pauses` leaves them out, to test the firmware; the page cannot.
After an update that broke off the page says that the version before still
runs, to try once more, and then to update from the card.
