// The backup file's name carries the start of its SHA-256 (WEB-3): a copy
// that was damaged on the disk or on the way is noticed when it is chosen
// again. The original firmware is scrambled in the chip, so nothing in the
// data itself would show it.

/// The name a backup is downloaded under.
export function backupName(date, sha) {
  return `ym03-backup-${new Date(date).toISOString().slice(0, 10)}-${sha.slice(0, 8)}.bin`;
}

/// The checksum in such a name, or null (another name); browsers add " (1)" and the like.
export function sumInName(name) {
  return name.match(/^ym03-backup-\d{4}-\d\d-\d\d-([0-9a-f]{8})(?:[^0-9a-f].*)?\.bin$/i)?.[1].toLowerCase() ?? null;
}

/// Whether a file of this name may be used with this SHA-256.
export function undamaged(name, sha) {
  const sum = sumInName(name);
  return sum === null || sha.startsWith(sum);
}

/// The whole flash chip.
const CHIP = 8 * 1024 * 1024;

/// Why a file of this length and kind (`classifyChip`) is no way back to
/// the original firmware; null if it may be one.
export function notABackup(length, kind) {
  if (length !== CHIP) return `is not a whole backup: it has ${length} bytes, a backup has ${CHIP}.`;
  if (kind === 'orpheus') return 'is not a backup of the original firmware: Orpheus was installed already when it was made.';
  if (kind !== 'stock') return 'is not a backup of the original firmware.';
  return null;
}

/// Whether two backups are of one player: what follows the boot record is
/// scrambled differently in each (the rule of orpheus-host's flows).
export function samePlayer(a, b) {
  for (let i = 512; i < 4096; i++) if (a[i] !== b[i]) return false;
  return true;
}
