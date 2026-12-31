# PREPSECT: a look into the next song begins with a sector (2026-12-31)

On 4a418d32. Not tried on the player.

**Seen** (4a418d32, ALAC 48/16 into ALAC 48/16, a song of 31 MB, five joins, nothing
lost): one look of 26, 26, 34 and 34 ms in one stretch, least headroom 108 to 564 frames
in the seconds of preparing; `prep_us` 169 to 203 ms, 806 to 815 line loads.

**What fills it: 17 card commands.** A window was read from the byte a box starts at. Its
first and last sector go through the cache. The 15 between them went to a place in
memory that is no multiple of 4, which the card's DMA does not take
(`yoton_bsp::card::dma_ok`), so they were read one by one. Five of the ten looks into
that song are such ones. PREP-REST and PREPSPLIT counted three commands for them: the
host's disk did not know this rule.

Reckoned from the player's figures: a step through the FAT is one command and takes 1.1
to 1.4 ms, so 17 are 19 to 24 ms. The looks of two commands take 6 to 7 ms in all. Taking
the boxes apart, and the code for it, is in those 6 to 7: 4 boxes a window instead of 8
would gain little.

**Change**: `Ahead::next_read` gives the start of the sector, `Ahead::window` goes on from
the byte that was asked for. The memory is a multiple of 4 (`pool::Spare`).

| Card commands, the song above | Before | Now |
|---|---|---|
| Looks 1 and 2 | 1 each | 1 each |
| Looks 3, 4, 5, 8, 10 | 17 each | 1 each |
| Looks 6, 7, 9 (the last 590 bytes) | 2 each | 2 each |
| Steps through the FAT | 15 | 15 |
| Together | 108 | 28 |

So such a look should take 6 to 10 ms; reckoned. By the model of PREPSPLIT with 1.4 ms a
command the longest of these looks goes from 30 to 10 ms or less; the longest chore is then the way
through the FAT, up to 24 ms, which stops where its budget ends.

**The host's disk** (`orpheus_fs::host::TimedDisk`) counts now as the player's card does: a
command for each sector if the memory is no multiple of 4.

**To test on the player:** joins of that song: `prep` lines (none expected), least headroom,
`prep_us` (169 to 203 ms before).
