# QUEUE: a queue item knows its file's name (2026-12-26, branch `wp/gamesnd`)

Host tests, the simulator and the firmware's build and static checks only:
**nothing was run on a player.**

* **The fault, shown by a test**: a queue item was the place of a directory
  entry and nothing else. The song deleted (in Files, or on a computer before
  a restart), the next new file takes the entry, on FAT32 and exFAT: the queue
  played it. The current track, bookmarks and the resume place had a name hash
  and were not affected.
* **The check**: `orpheus_player::queue::Item`, the locator and 16 bits of the
  name's hash; every open of an item is `card::open_item`. A wrong file gets
  through once in 65,536 taken entries. No card access is added when a song
  opens.
* **The item is passed over** as a file that cannot be opened was, now with a
  notice (`player_event::MISSING`, "Song not found"). There was none before. Up next
  shows "?" for it, and a playlist made from the queue leaves it out.
* **Card accesses added**: an item that comes without a name (Play next and
  Add to queue on a file; in a folder of more than 256 songs those that the
  first 256 on the card do not hold) needs its entry read. Counted on the
  host, 32 GiB cards, a listing order unlike the card's, sectors on FAT32 /
  exFAT: 300 songs, 83 items, 102 / 81; 2,000 songs, 236 items, 556 / 414.
  Nearly none are in the cache. At 0.5 to 1 ms a sector that is up to 0.6 s,
  for the first song and for one in the middle alike. **So they are not read
  before the start any more** (they were in 2bdba983) but in the next pause, 8
  items at a time until a request comes, and before the card goes to a
  computer or the power off. Until then such an item is checked only when its
  file was deleted on the player; a card changed after a power loss without a
  pause before is the case left.
* `queue.bin` is `YQU2` (2,580 bytes for 256 items); `YQU1` is read, its items
  play unchecked until the next save. Firmware from before does not read
  `YQU2` and starts with an empty queue.
* **Sizes** against e911270e: resident 59,472 -> 59,984 B (the queue is in
  `.data`), bss +8 B, room for code 74,264 -> 72,992 B, worst stack the same
  (13,468 B), margin 12,132 -> 11,620 B. With be5422cf merged: worst
  stack and margin the same, resident 60,032 B, room for code 72,040 B.
