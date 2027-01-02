# Install on your YM03

This page updates, installs and restores Orpheus from Chrome, Edge, Opera,
Brave or another Chromium-based browser, over USB. It uses the same code
as the project's command-line tools. Before it writes anything in recovery
mode it reads the player's whole flash chip twice, keeps the copy in this
browser and gives it to you as a file; it checks every file against the
release's checksums; and it never writes the chip's boot record except in
the steps you confirm, nor the data the original firmware keeps at its
end. Not sure? [Try the installer on a simulated player](install.html?demo=stock)
first.

**Four ways**, and the backup comes before every one that touches the
original firmware:

| You want to | You need |
|---|---|
| [Back up](#inst-h-backup) the whole flash chip | recovery mode |
| [Install Orpheus for the first time](#inst-h-first) | recovery mode, the backup, and a look at [the risk](#is-it-safe) |
| [Update](#inst-h-update) Orpheus | Orpheus running, the cable |
| [Restore](#inst-h-restore) the original firmware | recovery mode, the backup |

<link rel="stylesheet" href="install/install.css">
<div class="inst-note" id="inst-unsupported" hidden>
<p><b>This browser cannot talk to USB devices.</b> Firefox and Safari do
not support WebUSB. Use Chrome, Edge, Opera, Brave or another
Chromium-based browser on a computer, or the command line below.</p>
</div>
<div class="inst" id="install" data-mode="none" hidden>
<p class="inst-note" id="inst-demo" hidden><b>Demo:</b> a simulated player,
nothing real is written. <a href="install.html?demo=stock">Start from the
original firmware</a> · <a href="install.html?demo">start from Orpheus</a>.</p>
<p id="inst-release"></p>
<div class="inst-note" id="inst-resume" hidden><p id="inst-resume-text"></p><p><button type="button" id="inst-resume-go">Continue</button></p></div>
<div class="inst-bar" id="inst-bar">
<p><button type="button" id="inst-connect">Choose the player</button> <span id="inst-device">No player chosen.</span></p>
<p class="inst-status" id="inst-status" role="status" aria-live="polite"></p>
<p><progress id="inst-progress" hidden></progress> <span id="inst-progress-text"></span></p>
</div>
<section id="inst-backup-way" aria-labelledby="inst-h-backup">
<h2 id="inst-h-backup">Back up</h2>
<p class="inst-when" data-needs="adfu">Needs the player in <a href="#recovery-mode">recovery mode</a>.</p>
<p>Reads the whole flash chip twice and compares. The file holds your
player's own data: keep it, and never post or send it. <b>The downloaded file
is the one that counts.</b> It fits this player only; with two players, make
and keep one for each. Put a second copy on another disk.</p>
<p><button type="button" id="inst-backup" disabled>Back up the whole flash</button></p>
<p><label>Then choose the saved file (or an older one of this player): <input type="file" id="inst-backup-file" accept=".bin"></label></p>
<p id="inst-backup-info"></p>
<p id="inst-download"></p>
<p id="inst-saved"></p>
<div id="inst-kept" hidden><p>This browser keeps a copy of these too. Do not rely
on it: it is gone when you clear the browser's data, and the browser may
delete it by itself. Lost a file? Download it here again.</p>
<div id="inst-kept-list"></div></div>
</section>
<section id="inst-first-way" aria-labelledby="inst-h-first">
<h2 id="inst-h-first">First install</h2>
<p class="inst-when" data-needs="adfu">Needs the player in <a href="#recovery-mode">recovery mode</a>, and the backup above.</p>
<p>Replaces the original firmware with Orpheus. Your music on the card stays.
The way back is <i>Restore</i> below, with your backup. <b>Read this first:</b></p>
<ul>
<li><b>Orpheus is experimental</b>, and there is no warranty: you use it at
your own risk. State on 2026-12-31: it runs every day
on one player, the project's own, installed with other tools; this page updated
it, and the boot record that this page writes starts it, also from switched off. On a second player the
backup worked, and the other steps of this page were tried one by one and
undone again. A complete first install or restore from this page has not been
done on a real player.</li>
<li><b>In the worst case the player stays dark until its case is opened</b>
and it is repaired inside (<a href="#is-it-safe">why</a>).</li>
<li><b>Not every part has been tried on a player.</b> The
<a href="changelog.html">release notes</a> say which, and list the known issues.</li>
<li><b>Charge the battery fully</b>, use a cable that sits firmly, and keep
the computer from sleeping.</li>
<li><b>Do not unplug</b> before the page says that it is done. If it
happens, do not worry: plug in again and press <i>Continue</i>.</li>
</ul>
<p><label><input type="checkbox" id="inst-confirm-first"> I have read this. I accept that the player's boot record is rewritten, and that my player might have to be opened to be repaired.</label></p>
<p><button type="button" id="inst-first" disabled>Install Orpheus</button></p>
</section>
<section id="inst-update-way" aria-labelledby="inst-h-update">
<h2 id="inst-h-update">Update</h2>
<p class="inst-when" data-needs="orpheus">Needs Orpheus running on the player, and the cable.</p>
<p>Writes the new version beside the running one, checks it, and restarts
into it. If it does not start, the player goes back to the previous one.
Never touches the boot record.</p>
<p><label>Update file (without one: the release above): <input type="file" id="inst-file" accept=".ofw"></label></p>
<p><button type="button" id="inst-update" disabled>Update Orpheus</button> <button type="button" id="inst-recovery" disabled>Restart into recovery mode</button></p>
</section>
<section id="inst-restore-way" aria-labelledby="inst-h-restore">
<h2 id="inst-h-restore">Restore</h2>
<p class="inst-when" data-needs="adfu">Needs the player in <a href="#recovery-mode">recovery mode</a>, and the backup you made before the first install (choose its file above).</p>
<p>Puts the original firmware back. It also rewrites the boot record: charge
the battery and do not unplug, as for the first install.</p>
<p><label><input type="checkbox" id="inst-confirm-restore"> I accept that the boot record is rewritten, with the original one from my backup.</label></p>
<p><button type="button" id="inst-restore" disabled>Restore the original firmware</button></p>
</section>
<section id="inst-repair-way" aria-labelledby="inst-h-repair">
<h2 id="inst-h-repair">If Orpheus does not start</h2>
<p class="inst-when" data-needs="adfu">Needs the player in <a href="#recovery-mode">recovery mode</a>.</p>
<p>After an update that does not start, the player first starts the
previous version by itself; when that fails too, it ends up in recovery
mode. Start the other firmware, or install the release again. Neither
touches the boot record.</p>
<p><button type="button" id="inst-slots-read" disabled>Show the firmware slots</button> <button type="button" id="inst-switch" disabled>Start the other firmware</button> <button type="button" id="inst-reinstall" disabled>Reinstall Orpheus</button> <button type="button" id="inst-reset" disabled>Restart the player</button></p>
<p id="inst-slots"></p>
</section>
</div>
<noscript><p>This page needs JavaScript and WebAssembly.</p></noscript>
<script type="module" src="install/app.js"></script>

## Recovery mode

Updates of a running Orpheus need nothing special. Everything else happens
in the player's **recovery mode**, which is built into its chip:

* From Orpheus: the button under Update, or *Settings › System › Recovery mode*.
* From the original firmware there is no button, and a web page cannot do
  it. The first time you need a Linux computer (a Raspberry Pi will do) and
  the small program `orpheus-recovery`: <span id="inst-tools">it comes with
  a release; `cargo xtask backup-tool` builds it</span>. Make it executable,
  run it with `sudo` with the player plugged in, then continue here.
* With Orpheus installed, if nothing starts: hold *Next* while plugging the cable in.

**Windows:** recovery mode has no driver. Install the WinUSB driver for the
device `10D6:10D6` once (for example with Zadig), then reload this page.
Orpheus itself needs no driver.

## The command line

Installing also works from a Linux terminal with the project's tools: the
manual has the whole procedure, including the backup and the way back.

* [Install, update and restore](manual/install.html)
* [Troubleshooting and recovery](manual/troubleshooting.html)

```sh
cargo xtask build        # writes target/orpheus/orpheus-<version>.ofw
cargo xtask dev update target/orpheus/orpheus-*.ofw
```

## Is it safe?

Mostly. The YM03's USB recovery mode is in read-only memory and cannot be
overwritten, and the chip enters it by itself when it finds no valid boot
record: an install that is interrupted ends there and can be continued or
undone from the backup. But no key of its own forces the chip into it. The key for
recovery mode, *Next*, is read by Orpheus' own start code, which the first
install writes. If that code hung, the chip's watchdog would restart the
player after 11 seconds, and the second start would go to recovery mode by
itself. This was tried on a real player with a hang made on purpose, and the
code has started that player 30 times after a restart and twice from switched
off. A fault in its first few instructions would still mean opening the case.
The risk is small, not zero. The first install takes it; a restore writes the
boot record too, but the original one.

Updates never touch the boot record. An update is written next to the
running firmware and only takes over once it is complete and checked; a
power cut at any moment leaves a player that starts one of the two. See
the [FAQ](manual/faq.html).
