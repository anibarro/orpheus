# PREPSPLIT: the way through the FAT and the look are two chores (2026-12-31)

On ebefbdad. Not tried on the player.

**Seen** (ALAC 48/16 into ALAC 48/16, a song of 31 MB). 50c96709: the first step logged
took 46, 33, 32, 45 and 52 ms at budgets of 26 to 29; the last two lost 76 and 588
frames. ebefbdad, without the rests of the card: 35 ms at 27, `u20`, four times of four;
least headroom 464, 532, -20 and 528 frames. The one that lost had a decoder call of
12 ms behind the step. All 78 s before the join, at 144 MHz.

**Which look.** `u` below the time taken means two asks or more. Counted on the host
with that file, only look 3, the first into the boxes at the file's end, has more than
one: 14 single FAT steps, then FAT, sector, 15 sectors, sector and the boxes in one. So
about 15 ms of FAT steps, then 20 ms. It was let in on what look 2 had cost, 11 ms or
less: with more, the last ask would have been refused.

**What fills the last ask** (reckoned, not timed): four commands 3 to 6 ms and 36 line
loads for code run once (24 different lines), 6 ms. With one or two rests, 5 to 10 ms,
that is up to 22 of the 42 seen before ebefbdad. The rest is not explained: 8 boxes
taken apart, and lines loaded again after each wait for the card.

**Change**:

* `Volume::read_near` that had to look for the place reads no data, and the chore ends
  there: the look has a budget of its own. `Volume::far` says before which is next.
* The way is a kind of its own (`prep:way`), so its short steps do not set a look's need.
* The need of a look (`prep`) is never taken below 20 ms (`Costs::at_least`): a cheap one
  does not let in one that was not measured. A look of 20 ms begins with 42 ms of sound or
  more, 45 where decoder calls take 20 ms, and leaves 22 to 25 for the call after it.

**Not built**:

* A pause between reading and taking apart: the window lies in memory lent for one
  chore, so it would have to be read again.
* A first step that only loads the code: 6 ms at most, and the music between two chores
  uses most of those lines.
* A higher clock for the step, or waiting for it: not needed by these figures.

**By a model** (scratch; 1.5 ms a command, the song above, 240 s of music before it, 200
time lines each; the lengths of looks are assumptions, 12 to 15 ms gives the 20 seen):

| Taking a window apart | Longest chore | Least left in the DAC | Ready before the join |
|---|---|---|---|
| 12 to 15 ms, ebefbdad | 31 ms | 18 ms | 38.6 s |
| 12 to 15 ms, this | 24 ms | 21 ms | 38.6 s |
| 20 to 32 ms, ebefbdad | 48 ms | 1 ms | 24.5 s |
| 20 to 32 ms, this | 39 ms | 4 ms | 24.3 s |

With the song of 51 MB: 40 to 25 ms and 15 to 21, 57 to 39 ms and -2 to 4. The longest
chore is then the way, which stops where its budget ends; no stretch of it is longer
than a command. One chore more in all. Before a song of 12 s only the long looks are
late, in 180 of 200 (173).

**Image**: resident 60,664 B, bss 142,164 B (8 more), stack margin 8,468 B. 622 of
3,177 functions lie on another cache line, 9 of them among the 646 that `hot.toml` names
(one of Opus, `sqrt_bitwise`; one of the join into an MP3, `parse_heads_behind`; card
steps of lists, games and folders; one of speech). `look` went from line 7, where the
card's wait lies, to 24.

**Found, not in this change** (branch `wp/prepsplit-more`):

* Why 78 s before the join, where the rule is 40. Whether the song plays at another
  speed is asked as `tempo::is_some`, which says that the track has the memory for it, as
  nearly every track has. So it is 80 s always, not because of the seek.
* A window began in the middle of a sector: see PREPSECT.md. The counts of card commands
  above are too low for that reason.

**To test on the player:** five joins of the 31 MB ALAC as before: the `prep` and
`prep:way` lines, losses, `prep_us` (130 to 132 ms).
