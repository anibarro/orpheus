# Test a first install on your player

For volunteers with a Yoton YM03 that still has its original firmware. About
an hour. **You can lose the player**: in the worst case it stays dark until
its case is opened. Take part only if you accept that, and stop wherever you
like: until step 4 nothing is written.

You need a computer with Chrome, Edge, Opera or Brave, a Linux computer (a
Raspberry Pi will do), the files of the
[release](https://github.com/timschmidt/orpheus/releases), a fully charged
player and a cable that sits firmly. Take the memory card out.

1. **Memory test.** On the Linux computer `sudo ./orpheus-ramtest-linux-…`,
   then the same with `--boot`: it starts the new boot code from memory.
   Neither writes to the flash. *Expected:* "All three steps passed" and, with
   `--boot`, a passed test 1 (test 2 may say no). If the player stays in
   recovery mode, do what the program says until the original firmware runs.
2. **Recovery mode.** `sudo ./orpheus-recovery-linux-…` *Expected:* it says
   that the browser may open the player.
3. **Backup.** On the
   [Install page](https://timschmidt.github.io/orpheus/install.html):
   *Back up the whole flash*, then choose the saved file. Copy it to a
   second place. *Expected:* "read again and is complete".
4. **First install.** Read the text, tick the box, *Install Orpheus*. Do not
   unplug. *Expected:* "Installed", and Orpheus starts.
5. **Start from power-off**, the point of this test: unplug the cable, switch
   the player off, wait a minute, switch it on. Three times; once with an
   hour's wait. *Expected:* Orpheus starts each time.
6. **Restore.** *Settings › System › Recovery mode*, choose the player, choose
   the backup, tick the box under *Restore*, *Restore the original firmware*.
   *Expected:* "Restored".
7. **The original firmware** starts, from power-off too, and plays a file.

If something else happens, do not try things out: note the step and the text,
leave the player charged, and ask in your report.

## What to send

Open a [first install test](https://github.com/timschmidt/orpheus/issues/new?template=install-test.yml).
It asks for each step's result, the release, the browser and the computer.

**Never send or post the backup file, or parts of it**: it holds your
player's own data. The page's first 16 digits of its SHA-256 are enough.
Look at photos and logs before you send them: no names, addresses, serial
numbers or file names of yours.
