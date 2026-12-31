# FLAC-BLK: the refill no longer follows the decoder's call (2026-12-31)

Not tried on the player.

## The bug

48b5ca9e, Automatic (clock not known, see the end), FLAC at 48 kHz: 0.1 to 4 ms of sound lost now
and then in mid-song. All the lines have `ub=fill:12..16ms`, `f=256`, `w` = `p`
and `dec=0ms`. Measured by the device agent, songs of 12 s, about 250 kbit/s:

| Blocks, rate | Losses | Least headroom | Longest decoder call |
|---|---|---|---|
| 4,608, 48 kHz | 14 in 184 s; 0 in another 150 s | 20 frames in the second | 11.0 ms |
| 4,096, 48 kHz | 1 in 150 s | -16 | 10.1 ms |
| 4,096, 44.1 kHz | 0 in 150 s | 428 | 7.8 ms |

An older image (0841bbb5) loses too (14 in 150 s), so it is not new.

## The cause

* `w` = `p` and `f=256`: the block before ended at a half's end. The writer had
  waited for that half, so 32 ms were ahead of the DAC, the least there is.
* FLAC and ALAC decode a whole block in one call and hand it out 256 frames at
  a time. The loop looks at the stream ring after every such step. After the
  first one it is below half, and the refill came there: decoder call, refill
  and the first 256 frames in 32 + 5 ms, with 17 steps of finished sound
  waiting behind the refill.
* **Not all of the time is accounted for.** Decoder call (10 to 11 ms), refill
  (13 to 16 ms) and two steps through the chain make 25 to 28 ms of the 37.
  About 10 ms more lie in the same window in the bad moments. A chore is
  possible: `chore::decide` lets it leave 22 ms, and in the lowest moments the
  last one was the read-ahead of the next file. But no log line ties a chore to
  a loss, and its record can be old. In the test a chore of 36 ms stands for
  it (**assumed**; 36 frames lost before, none after).

The cure does not depend on what the rest is: the decoder's call and the refill
no longer share one half. Each has 32 ms of its own.

## The cure

`Decoder::ready` tells how many decoded frames the decoder still holds. While
there are any, a refill waits until the DAC has a half ahead of it
(`orpheus_audio::refill::now`). The steps in between take no bytes, so the
refill comes some steps later in the same block, never after the next decoder
call. No state, no RAM, no change to the governor. All other decoders hold
nothing back; for them nothing changes.

In the model (`refill.rs`; the real `pcm::Book` and `chore::decide`), over 24
kinds of files, every start in the ring in steps of 64 frames, refills of 5 to
25 ms, one of 40 or 200 ms now and then, the ring full or just above half at the
start, from the first block to the file's last bytes: no loss where there was
none, no refill more that the decoder asks for, no call that finds fewer bytes.
Double speed is modelled as half the frames per step, not with the real
time stretch.

The longest decoder work per block (ms) that loses nothing at any place in the
ring, before → after, no chores:

| Kind (frames, DAC rate) | Refill 5 ms | 13 ms | 25 ms |
|---|---|---|---|
| FLAC 4,608, 48 kHz, 246 kbit/s | 30 → 31 | 22 → 31 | 9 → 31 |
| FLAC 4,608, 44.1 kHz | 32 → 34 | 22 → 34 | 6 → 34 |
| FLAC and ALAC 4,096, 48 kHz | 30 → 31 | 20 → 31 | 6 → 31 |
| FLAC and ALAC 4,096, 44.1 kHz | 33 → 34 | 23 → 34 | 9 → 34 |
| FLAC 4,096, 44.1 kHz, 1.1 Mbit/s | - | 19 → 34 | - |
| FLAC 4,096, 48 kHz, 24 bit, 1.9 Mbit/s | - | 3 → 15 | - |
| FLAC 1,152, 44.1 kHz | 22 → 22 | 19 → 19 | 13 → 15 |
| FLAC 4,608, 48 kHz, 24 bit | 24 → 25 | 6 → 16 | none → 2 |
| FLAC 4,096, 96 kHz, 3 Mbit/s | 23 → 23 | 7 → 8 | none |
| FLAC 4,608, 96 kHz, 5 Mbit/s | 15 → 18 | none | none |
| FLAC 4,608, 48 kHz, 2x | 24 → 24 | 18 → 21 | 5 → 15 |
| MP3 1,152, 48 kHz | 21 | 16 | 3 |
| AAC 1,024, 44.1 kHz | 21 | 18 | 5 |
| Vorbis 1,024, 48 kHz | 19 | 16 | 4 |
| Vorbis 4,096 (rare), 48 kHz | 17 | 6 | none |
| Opus 960 | 18 | 16 | 3 |
| WavPack, Monkey's Audio (512 a step), 48 kHz | 9 | 7 | 4 |

The refill's time is that of half the ring (8 KiB); a denser file reads more at
a time. The chain's time per step is assumed (0.5 ms for 256 frames).

**Dense 24-bit files stay tight.** A frame above 14 KiB is taken a channel at a
time, and the second channel asks for a refill while nothing decoded is left.
That refill cannot be moved; at 1.9 Mbit/s 15 ms are left for the decoder and
everything else (11 ms with refills of 16 ms).

Which blocks end at the bad place: all. A block ends at a half's end again after
1,536 / gcd(block, 1,536) blocks: 4,608 every time, 4,096 and 1,024 every third,
1,152 every fourth, 960 every eighth. What made 4,608 and 4,096 worse is the
one long call for all of it, not where they end.

## The clock (96 MHz)

No change to the floors. The 57 ms per block at 48 MHz in `governor.rs` are of
2026-11-28. If the 11 ms were at 144 MHz, a call takes about 17 ms at 96 MHz
(calculated), and up to 31 ms fit. The clock of those runs is not known.

## Second commit: a card that stops

Measured on 8a4c4e5b, 48 kHz/24 bit at 1.9 Mbit/s: two losses in 150 s,
both at the same place, in one refill of 36 ms (`head -800 ub=fill:36ms f=128`).
Its cause is the walk of the file's FAT chain, cured elsewhere. A card that stops
for as long would do the same, and with 32 ms ahead such a refill still breaks
the sound. So while 42 ms or more are left of a block, the refill waits for
48 ms ahead.

In the model, one refill in 5 to 10 being long: blocks of 4,096 and 4,608 at
44.1 and 48 kHz carry 45 ms at every place in the ring (before, 36 ms broke 21 to
72 % of them); frames that do not fit the stream ring are helped, not cured.
Shorter blocks and 96 kHz: as before. No loss anywhere that the first
rule of all (at once) did not have.

Two more songs lost sound only at such a break (device agent, same image): FLAC
44.1/16 at 1,072 kbit/s (refill 23 ms, longest decoder call 12.2 ms) and ALAC
48/16 at 1,178 kbit/s (25 ms, 22.8 ms).

The same song needs only about 7 ms of decoding a block (mean call 196 us, 36
calls), so no higher clock floor for dense files: a draft stays on wp/flacdense,
not merged. The 9 to 13 ms that other work takes in the same window are mostly
loads of code lines (1,576 a second, 2,016 with fast polling, about 175 us each:
reckoned, not measured directly). What pushes the lines out is open.

## Image (budgets unchanged)

| | |
|---|---|
| `play-block` | 11,260 of 11,264 B with both commits on e97c8dfe (11,200 after the first on its base) |
| resident / bss | 60,888 B / 142,132 B |
| common code pages | 108 of 112, 4 free |
| stack margin | 8,212 B |

`play-block` had no room for the new condition; the two refills that a decoder
asks for (`NeedData`, `Goto`) are one piece of code now. After a `Goto` a waiting
request is looked at as after any other refill; before, it was not.

## Device checks

1. The same runs as before (`target/lead/loss.py`: 4,608 and 4,096 frames at
   48 kHz, the two dense songs): the lost halves and the least headroom,
   against the image before.
2. The same held at 96 MHz (`gov off`, `clock 96`): the longest decoder call.
3. A 96 kHz/24-bit FLAC and an ALAC of 48 kHz: no more losses than before.

## Not done

What a song taught the governor (`Losses`) is still forgotten at the next one.

## The loss at the start of a block was the measurement (2026-12-31)

On ed889c7c the dense songs lost 0.1 to 7 ms at most once in 150 s, always at the
first look of a block that began with a half of the PCM ring (`pcm: head -328 ub=-
blk .. f=0`). Cause, by reading and from the device agent's logs: `status`, which the
test asks for every 5 s.

* `audio::reply` made its text inside one critical section. The text's code and
  strings are paged, so the audio task could not wake while their lines were loaded.
* All four losses lie 87 to 117 ms before the counter read that follows a `status`
  (0.05 s wait, the reply, then the counters), with 5.1 s between polls.
* They needed 11 to 16 ms more than the same runs' usual low moments. `status` was
  measured at 12 to 13 ms on 8a4c4e5b.
* 8a4c4e5b had 60 frames left at worst with `status` every 0.3 s. The slower decoding
  of the 48/24 song (4.8 ms a block, about 230 frames) explains -152 now; it was the
  clock alone, 96 MHz against 144.
* The masked stretch itself was not timed. Without `status` ed889c7c lost nothing in
  three runs of 150 s each of the 48/24 and an ALAC song; with the cure (7ef9f22d) nothing
  was lost with a `status` every 0.3 s either, least headroom 548 frames (device agent).

**Cure.** The text goes into the buffer piece by piece (`orpheus_proto::reply`) and
only each piece is masked. If the card task answers while thread mode is still at a
text, the later text wins and the rest of the older one is dropped: the outcome was
the same before. A reader gets whole texts only. No more static RAM, no buffer on the
stack. `drain status` called `reply` masked and now takes its values out first.

A line load can still fall into one piece (its string, its code): up to about 0.5 ms,
reckoned, not measured.

| Image, against ed889c7c | |
|---|---|
| resident | 60,664 B (232 less) |
| bss | 142,156 B (same) |
| common code pages | 108 of 112, 4 free (same) |
| stack margin | 8,468 B (8,212 before) |
| the USB task's command function | 24.2 KB (32.7 before) |
| clustered code of the block path | none moved |
| start of the pool | 0x10ECF8 (0x10EDE0 before) |

Cold code moved, and `per-block` then found two loops with a called function on their
own cache line: `tts::fold::fold` with `decode` (each character of a spoken text) and
`rec::Path::push_num` with `push` (a recording's name). Both do without the call now.

**On images before this commit, no `status` during a sound measurement:** read the
counters (`stats`) and the log's `pcm: head` lines at the end.

### Other masked work in the firmware (read, not measured)

No other text is made in a critical section, and no card work is done in one. What is
left, with a line load at about 175 us:

| Where | When | Size |
|---|---|---|
| `nor::erase_raw` | the settings store is full and is compacted | tens of ms |
| `nor::program_raw` | each changed setting, 3 writes | one page program each |
| `sensor::batch` | once a second while steps are counted | 25 samples and the history, 3 to 5 lines: under 1 ms |
| `bt::publish_lists` | the Bluetooth task's state to the screen | up to 16 devices compared, 2 or 3 lines: about 0.5 ms |
| `clock::set_level` | the clock changes | 0.1 to 0.25 ms of set waits |
| `services::sync`, `sync_player` | the screen takes a window or the player's state | a copy of at most a few KB and 1 or 2 lines: under 0.4 ms |
| `nor::read` | thread mode reads the NOR | 256 B at a time |
| `log::line`, `prof::parcel_put`, `reply_read` | a log line, a text window, a reply | up to 1.5 KB copied |

### After the release

1. **The settings store's sector erase beside music.** A setting changed during a song
   can compact the store. The erase masks everything for tens of ms, more than the 16
   to 32 ms of a dense song's reserve. Old and rare (once in many changes).
   `beside_a_capture` protects a recording from it; nothing protects playback.
2. **The ledger forgets at a clean half boundary.** Where a block ends with a half, the
   last push clears what ran just before, so `ub=-` with `f=0` does not say that
   nothing ran. To name masked stretches as well: how late the writer went on after
   the DMA's interrupt.

## The clock in the figures above (corrected 2026-12-31)

`clk=` in `status` is the synthesiser's step, not the clock. Automatic runs a FLAC at 96
or 144 MHz as it finds fit, so "144 MHz" is gone from the figures above where it was read
from there. The longest calls (11.0 and 10.1 ms) are of an unknown clock.
