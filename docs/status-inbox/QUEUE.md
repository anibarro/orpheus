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
* **Card accesses added**: one entry read per item that comes without a name,
  when the queue is saved: Play next and Add to queue on a file, and in a
  folder with more than 256 songs those the first 256 on the card do not hold
  (up to 256 reads before the first song plays; **not measured**).
* `queue.bin` is `YQU2` (2,580 bytes for 256 items); `YQU1` is read, its items
  play unchecked until the next save. Firmware from before does not read
  `YQU2` and starts with an empty queue.
* **Sizes** against e911270e: resident 59,472 -> 59,984 B (the queue is in
  `.data`), bss +8 B, room for code 74,264 -> 72,992 B, worst stack the same
  (13,468 B), margin 12,132 -> 11,620 B. With be5422cf merged: worst
  stack and margin the same, resident 60,032 B, room for code 72,040 B.
