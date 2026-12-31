# RINGALIGN: ALAC of 48 kHz has more sound in reserve (2026-12-31)

Nothing here was tried on the player.

## A song after a join was read sector by sector

**Seen** (50c96709, device agent, ALAC 48 kHz/24 bit of 1.9 Mbit/s into the same): 84 and
80 frames left at the join, 88 and 72 in the 12 s after it, at 288 MHz. Before the join, at
144 MHz, 350 to 550. The counted refills took 12 ms of every 0.5 s before the join and 30
to 40 after it.

**Cause** (by reading). The next song's bytes lay in the stream ring right behind the last
one of the song before it. The card's DMA writes to multiples of 4 only
(`yoton_bsp::card`, `dma_ok`); anywhere else every sector is a command of its own and is
copied. After the join the longest decoder call was 9.5 ms at 288 MHz, so it is not that. The
media data of that first song ends at 3 past a multiple of 4. So does a song of
any format after three of four lengths. It lasts to the song's end, a seek does not cure
it, and more joins add up. A block of this ALAC is 41 sectors: 41 commands for about 6.

**Cure.** Up to 511 bytes stay free before the next song (`StreamRing::pad`), so that a
sector of its file lies at a multiple of 512, as in a song started afresh. They are free
again after the hand-over.

## The clock by the decoder's longest call

ALAC takes a block of 4,096 frames in one call: 20 ms (24 bit) and 22.8 ms (16 bit, the
longest) at 144 MHz, of 64 ms in the PCM ring. Half the time is idle, so the governor
stayed there. Now, if the longest recent call takes more than 15 ms in three looks in a
row, a second apart, the song's floor is Turbo (192 MHz) for its rest
(`Losses::long_calls`). It never goes to Max and never back, so it does not swing; Battery
saver stays pinned. A FLAC of 44.1 kHz had 12.0 ms at 96 MHz: no change. Dense ALAC of 16
bit rises too. By the governor's power model, an estimate, that is 10.0 mW for the core
and not 8.2.

Measured for 5 s each in the same runs, before the clock came down: least 664 frames at 192
MHz, 732 at 288, against 216 to 350 at 144.

## By a model of the loop

Scratch, not in the tree. Its times are fitted to the player's before the join; what it gives
for sector by sector (115 least, 371 usual, refills of 30 ms in 0.5 s) was not fitted and
is close to the measured 72 to 92, 250 to 400, 30 to 40. Least and usual frames left:

| | 144 MHz | 192 | 288 | 288, sector by sector |
|---|---|---|---|---|
| 48/24, 1.95 Mbit/s | 77, 318 | 355, 601 | 634, 884 | 115, 371 |
| 48/16, 1.18 Mbit/s | 585, 814 | 777, 1,014 | 969, 1,214 | 969, 1,214 |
| 44.1/16, 1 Mbit/s | 709, 939 | 875, 1,114 | 1,043, 1,288 | 1,043, 1,288 |

For 16 bit it is too kind (measured at 144 MHz: 396 least, 488 usual).

**To test on the player:** the same joins (a24, a16): least headroom and refill time after the
join as before it; `clock level` 4 a few seconds after the first second of an ALAC; a FLAC's
level as before.
