// What to do after an error (REL-1): the message of the browser, the
// transport or orpheus-host, and for each kind the next step in plain
// words. tests/web/install.mjs has an example of every kind.

const NOTHING = 'Nothing was written.';

// An update writes next to the version that runs, which stays untouched.
const KEPT = 'The player still runs the version it had before.';

const KINDS = [
  [
    /^(\w*Error )?(chunk \d+:|commit:|update failed|update did not finish|no update status|update stopped)/,
    `${KEPT} Wait until it shows its screen, choose it again and press Update once more: the update starts from the beginning. If it breaks off again, switch the player off and on first, copy the update file (orpheus-….ofw) to the main folder of the card and use Settings › System › Update firmware on the player.`,
  ],
  [/another tab/, ''],
  [/not in recovery mode/, 'Press "Restart into recovery mode" under Update, choose the player again and continue.'],
  [/no player chosen/, 'Connect the cable, press "Choose the player" and pick it from the list.'],
  [
    /access denied|unable to claim|failed to open|securityerror|networkerror.*open/i,
    'Another program or tab may be using the player: close it. On Windows, recovery mode needs the WinUSB driver once; on Linux, the udev rule or orpheus-recovery (both under "Recovery mode" below). Then reload this page.',
  ],
  [/cannot be continued/, 'Use "Restore" with the same backup: it puts the original firmware back, and then First install can begin anew.'],
  [/another player|not with this backup/, 'Choose the backup file that was made from this very player. If you are sure that this is the one, use "Restore" with it: it looks again and writes nothing unless it fits.'],
  [/not installed on this player/, 'Use "First install" on this page.'],
  [/no Orpheus in the player to replace/, 'With a backup of this player, press Continue if it is offered, or use "Restore".'],
  [/not show the original firmware|not of the original firmware|backup of the original firmware first/, 'Choose the backup you made before the first install. If Orpheus runs already, use Update.'],
  [/choose the backup file you saved/, 'It is in your downloads folder, named ym03-backup-….bin.'],
  [/write-protected|unexpected flash chip/, 'This player differs from the ones Orpheus was made for. Unplug it; it keeps its firmware. Please report this text.'],
  [/SHA-256|download of .* failed|the release has no/, `${NOTHING} Check the internet connection, reload this page and try again. If it happens again, do not go on, and report it.`],
  [/too short|not an? (update|\.ofw)|bad magic/i, `${NOTHING} Choose an orpheus-….ofw file, downloaded again.`],
  [/did not start \(see Recovery\)/, 'The player works as before. Please report the version that did not start.'],
  [/did not enter recovery mode/, 'Unplug the player, hold Next, plug it in and choose it again.'],
  [/the player did not restart/, 'The new version is written. Switch the player off and on: it starts then.'],
  [/Orpheus did not start/, 'Wait a minute: the player goes back to the previous version by itself. If the screen stays dark, choose the player again and see Recovery.'],
  [/no other firmware/, 'Use "Reinstall Orpheus" instead.'],
];

/// The next step after the error `text`. `writing`: a first install or a
/// restore was under way, which "Continue" takes up again.
export function advice(text, writing = false) {
  const hit = KINDS.find(([re]) => re.test(text));
  if (hit) return hit[1];
  if (writing) {
    return 'Leave the player charged and do not try to start it. Unplug the cable, plug it in again, choose the player and press Continue: the work goes on where it stopped. If the player is not in the list, hold Next while plugging it in. If the original firmware starts, hardly anything was written: bring it into recovery mode once more, as before.';
  }
  return 'Unplug the player, plug it in again, choose it and try once more.';
}
