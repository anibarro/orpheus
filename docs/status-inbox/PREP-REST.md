# PREP-REST: no rests of the card while the next song is prepared (2026-12-31)

Not tried on the player.

**Seen** (7ef9f22d): `chore: prep 44/27 ms u33`, then 556 frames lost, an ALAC of
48 kHz/24 bit and 12 s repeating into itself, once in about seven joins.

**What such a step is.** One look: one window of 8 KiB, or less at the file's end, into
the next file. Counted on the host with the device agent's files:

| | Card commands |
|---|---|
| Looks 1 and 2 (the file's start) | 1 |
| Look 3 (to the tables at the end) | 4: FAT 1, data 3; one more if its clusters go on in another FAT sector |
| Later ones | 2 to 3 |
| Look 3 of the 40 MB ALAC | 22, of them 18 single FAT steps the budget may part |

A window at an odd place takes three commands: its first and last sector go through the
cache. Opening, folder and name are another chore (`pf`). `u33` says that this step had
two parts, so it was very likely look 3: a FAT step, let in, then 33 ms of FAT, data and
taking apart.

**The rests.** `card::pace` rests 5 ms before a command once 8 ms are owed to thread
mode. The ring's refill is exempt since 2025-11-25; the chores were not. A step may so
hold one to three. Found by reading; not timed.

**Change.** `Urgent` is held while the next song is opened and prepared. Thread mode
still gets the waits for the PCM ring, and its turn at 1 s owed.

**By a model** (scratch, not in the tree; the loop of the `refill` tests with one long
step, 384 places; stops of the card and lengths of looks are assumptions): ALAC 48/24
hides 33 ms; 44 ms loses in 214 of 384, 490 frames at most. A need of 45 ms, or the need
and the longest decoder call, loses as often there: the step begins at the same headroom
(with 45 ms, 2 s later).

**Not cured.** A card that stops for 20 ms in a look. FAT step and data still share a
chore. The first look (30 to 42 ms) is one piece.

**Image**: resident 60,664 B, bss 142,156 B, stack margin 8,468 B, as before.

**To test on the player:** ALAC 48/24 of 12 s into itself, 20 joins or more: losses, the
`chore: prep` lines, `prep_us` and `open_us` against 7ef9f22d.
