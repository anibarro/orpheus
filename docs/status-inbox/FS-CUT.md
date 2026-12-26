# FS-CUT: power cuts in orpheus-fs (2026-12-26, branch `wp/uifix`)

Host only, on image files; nothing was run on a player.

**Every operation that changes the card** (create, append, gap, overwrite,
truncate, `set_len`, `reserve`, delete, `create_dir`, folder growth, flush and
the dirty mark; `rename` since the merge with `wp/gamesnd`, below) now keeps three rules after a cut between any
two sector writes: no file loses data it had, no cluster is both free and in
a chain, no cluster is in two chains. The order of the writes and what a cut
leaves is in `crates/orpheus-fs/README.md`, "Write ordering and power cuts".

**Found, reproduced and fixed** (each with a test that fails on `7de794a6`):

| Fault | Effect of a cut |
|---|---|
| exFAT: a FAT link reached the card before the bitmap (the observation from AU-13c) | the cluster is free and in a file; the next file is given it: two files share it |
| all formats: a growing folder was linked to a cluster still free | folder and next file share it |
| exFAT: an entry set whose first two entries lie in two sectors (1 of 16) | wrong checksum: the file is gone, and `fsck.exfat` offers to delete it |
| all formats: a folder that goes on in a lower cluster, or a folder's sector evicted early: the later sector was written first | entries behind the folder's end mark; the next new file brings them back |
| FAT12: an entry in two sectors | a link into another file or out of range |

**Firmware** (default features, against `561f5d89`): room for code 46,498 B
(was 48,678), 5 common pages free (5), resident 59,400 B (59,400), `.bss`
139,808 B (139,752), stack margin 13,020 B (13,380). The commits `be910bde`
and `28b5b864` alone are no firmware: they cost 37 KB of the code window and
fail the size, resident and stack checks; `835bc668` puts that right.

**Tests**: `tests/powercut_every.rs`, about 56,000 cuts of a fixed script and
44,000 of random ones (656,000 once, before `835bc668`) on FAT12/16/32 and exFAT with 2 to 8 cache slots, files
in one piece and in many. A reader without any code of the crate checks the
card; cut cards are also mounted and used further, and some go to `fsck -n`.

**Cost**, sector writes beside the data for 512 MB in 64 KB blocks, 8 slots
(host count, no timing):

| | before AU-13c (`fefabd3d`) | `7de794a6` | now | extra writes over `fefabd3d` |
|---|---|---|---|---|
| FAT32 32 KB, one piece | 264 | 520 | 300 | 1 per 14 MB |
| FAT32 32 KB, many pieces | 520 | 1,030 | 592 | 1 per 7 MB |
| FAT32 64 KB, one piece | 136 | 264 | 154 | 1 per 28 MB |
| FAT32 64 KB, many pieces | 264 | 518 | 300 | 1 per 14 MB |
| exFAT 32 KB, one piece | 8 | 8 | 8 | none |
| exFAT 32 KB, many pieces | 269 | 525 | 355 | 1 per 6 MB |
| exFAT 128 KB, one piece | 5 | 5 | 5 | none |
| exFAT 128 KB, many pieces | 71 | 135 | 93 | 1 per 23 MB |

(FAT32 has no 128 KB clusters with 512-byte sectors.) `tests/write_cost.rs`
holds the limits.

**Found besides**: writing a file into gaps walked its chain from the start
for each block at 32 KB clusters: about a million sector reads for 512 MB,
now 259 (FAT32) and 268 (exFAT).

**`rename`** (merged from `wp/gamesnd`, 2026-12-26): the file is whole under one
of its names or both at every cut, and a file it replaces is whole until then.
`tests/powercut_every.rs` has its own script for it (plain, over a file, case
only, folders, across folders, into a folder that grows; FAT12/16/32 and exFAT
with 2 to 8 slots: 60,155 cuts), it is in the random scripts, and the checker
knows the two marked names. An exFAT set that another computer placed across
two sectors is replaced safely too, which `wp/gamesnd` alone did not do.
Broken on purpose, three ways, the tests fail each time. Fuzzing `mount_walk`,
the crate's only fuzz target, now with renames over files and folders and a
folder that grows: 10 minutes, 51,739 runs, no finding.
Random scripts with renames, 60 seeds on five formats: 613,805 cuts, no fault.

Firmware after that merge (default features): resident 59,440 B, `.bss`
139,840 B, stack margin 12,996 B; `games-io` takes 15 of its 15 lines.

**Open**: a FAT12 chain that another computer ended on
an entry in two sectors, when it is truncated there. For a device session:
write speed on the player before and after (`docs/plan/06` §2.4).
