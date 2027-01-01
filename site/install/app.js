// The Install page (WEB-3, 09 §5): update, first install, restore and
// recovery from a Chromium browser over WebUSB. The protocols and flows
// are the WebAssembly module's (`orpheus-install-web` = orpheus-host);
// this file is the page: device choice, release files and their SHA-256
// against the release manifest, the backup (download + IndexedDB), the
// confirmations, progress, resuming an interrupted job.
//
// install.html?demo runs everything against a simulated player
// (mockusb.js) and keeps nothing. install.html?hil exposes
// `window.orpheusInstall` for tests/web/install.mjs; with ?demo it also uses
// the browser's real storage and locks.

import init, * as w from './pkg/orpheus_install_web.js';
import { FILTERS, WebUsbTransport, kindOf, waitFor, waitRestart } from './usb.js';
import { MockUsb } from './mockusb.js';
import { advice } from './advice.js';
import { backupName, notABackup, samePlayer, sumInName, undamaged } from './backup.js';

const $ = (id) => document.getElementById(id);
const params = new URLSearchParams(location.search);
const DEMO = params.has('demo');
const HIL = params.has('hil');
const PLAY = DEMO && !HIL;
const TOOLS = { 'orpheus-recovery-linux-x86_64': 'for a PC', 'orpheus-recovery-linux-aarch64': 'for a Raspberry Pi (64-bit)' };

let usb = null;
let dev = null;
let mock = null;
let backupCache = null;
let canSwitch = false;

// ------------------------------------------------------------- storage

const store = await (async () => {
  const mem = new Map();
  const fallback = {
    get: async (k) => mem.get(k),
    all: async (from) => [...mem].filter(([k]) => k.startsWith(from)).map(([, v]) => v),
    put: async (k, v) => mem.set(k, v),
    del: async (k) => mem.delete(k),
  };
  if (PLAY || typeof indexedDB === 'undefined') return fallback;
  try {
    const db = await new Promise((ok, bad) => {
      const r = indexedDB.open('orpheus-install', 1);
      r.onupgradeneeded = () => r.result.createObjectStore('kv');
      r.onsuccess = () => ok(r.result);
      r.onerror = () => bad(r.error);
    });
    const tx = (mode, f) =>
      new Promise((ok, bad) => {
        const t = db.transaction('kv', mode);
        const r = f(t.objectStore('kv'));
        t.oncomplete = () => ok(r?.result);
        t.onerror = () => bad(t.error);
      });
    return {
      get: (k) => tx('readonly', (s) => s.get(k)),
      all: (from) => tx('readonly', (s) => s.getAll(IDBKeyRange.bound(from, `${from}\uffff`))),
      put: (k, v) => tx('readwrite', (s) => s.put(v, k)),
      del: (k) => tx('readwrite', (s) => s.delete(k)),
    };
  } catch {
    return fallback;
  }
})();

// The backups this browser keeps, each under its own checksum: two players,
// or two states of one, are two entries, and none ever takes the place of
// another.

const kept = async () => (await store.all('kept:')).sort((a, b) => a.date - b.date);
const keep = (b) => store.put(`kept:${b.sha}`, b);

/// The backup to work with when none was chosen: that of an unfinished job,
/// or the only one there is.
async function ownBackup() {
  const job = await store.get('job');
  const all = await kept();
  return job?.backup || (all.length === 1 ? all[0] : null);
}

/// A page of 0.1.0 kept one backup, under another name.
async function takeOver() {
  const old = await store.get('backup');
  if (!old) return;
  await keep(old);
  const job = await store.get('job');
  if (job && !job.backup) await store.put('job', { ...job, backup: old });
  await store.del('backup');
}

/// A first install or a restore, with the backup it works from: "Continue"
/// goes on with that one. A backup that the player refuses (nothing is
/// written then) leaves the unfinished job as it was, this very one too;
/// one that is done ends the jobs of its player, not those of another.
async function asJob(flow, backup, f) {
  const job = await store.get('job');
  for (let j = job; j; j = j.before) if (j.backup) await keep(j.backup);
  const same = job?.flow === flow && job.backup?.sha === backup.sha;
  const before = same ? job.before : job;
  const back = (j) => (j ? store.put('job', j) : store.del('job'));
  await store.put('job', { flow, date: Date.now(), backup, before });
  try {
    await f();
  } catch (e) {
    if (/another player|not with this backup|cannot be continued/.test(e?.message || e)) {
      await back(job);
      backupCache = await ownBackup();
    }
    throw e;
  }
  await keep(backup); // the player has taken it
  let rest = before;
  while (rest && (!rest.backup || samePlayer(rest.backup.bytes, backup.bytes))) rest = rest.before;
  await back(rest);
}

/// The kept backups, each with its download.
async function listKept() {
  const all = await kept();
  const row = (b) => {
    const p = document.createElement('p');
    const use = document.createElement('button');
    use.type = 'button';
    use.textContent = 'Use this one';
    use.addEventListener('click', () => {
      backupCache = b;
      refreshButtons();
      say('Backup chosen.', 'ok');
    });
    const get = document.createElement('button');
    get.type = 'button';
    get.textContent = 'Download';
    get.addEventListener('click', () => download(b.bytes, backupName(b.date, b.sha)));
    p.append(`${new Date(b.date).toLocaleString()}, SHA-256 ${b.sha.slice(0, 16)}… `, use, ' ', get);
    return p;
  };
  show('inst-kept', all.length > 0);
  $('inst-kept-list').replaceChildren(...all.map(row));
}

// ------------------------------------------------------------- page

function say(text, kind = '') {
  const s = $('inst-status');
  s.textContent = text;
  s.dataset.kind = kind;
}

function progress(label) {
  const bar = $('inst-progress');
  bar.hidden = false;
  return (what, done, total) => {
    bar.max = Math.max(1, total);
    bar.value = done;
    $('inst-progress-text').textContent = `${label}: ${what} ${Math.floor((100 * done) / Math.max(1, total))} %`;
  };
}

function done() {
  $('inst-progress').hidden = true;
  $('inst-progress-text').textContent = '';
}

function show(id, on = true) {
  $(id).hidden = !on;
}

/// One tab at a time works with the player. (The browser also gives its USB
/// interface to one tab only; this says so before anything starts.)
async function alone(f) {
  if (PLAY || !navigator.locks) return f();
  return navigator.locks.request('orpheus-install', { ifAvailable: true }, (lock) => {
    if (!lock) throw new Error('another tab of this page is working with a player: finish there, or close it');
    return f();
  });
}

/// Errors the page has shown already.
const shown = new WeakSet();

/// `e` in words, and what to do next.
const explain = (e, writing) => `${e?.message || e}. ${advice(`${e?.name || ''} ${e?.message || e}`, writing)}`.replace(/\.\. /, '. ');

/// Runs a step with all buttons off. `writing`: "Continue" can take it up.
async function busy(label, f, writing = false) {
  for (const b of document.querySelectorAll('#install button')) b.disabled = true;
  say(`${label}…`);
  try {
    return await alone(f);
  } catch (e) {
    say(`${label} failed: ${explain(e, writing)}`, 'error');
    if (e instanceof Object) shown.add(e);
    throw e;
  } finally {
    done();
    for (const b of document.querySelectorAll('#install button')) b.disabled = false;
    refreshButtons();
    if (writing) await offerContinue();
    await listKept();
  }
}

/// "Continue" is there as long as a first install or a restore is unfinished.
async function offerContinue() {
  const job = await store.get('job');
  show('inst-resume', !!job);
  if (!job) return;
  const what = job.flow === 'first' ? 'first install' : 'restore';
  $('inst-resume-text').textContent = `A ${what} was interrupted (${new Date(job.date).toLocaleString()}). Put the player in recovery mode, choose it, tick the box of the ${what} and continue: it carries on where it stopped.`;
}

// ------------------------------------------------------------- release files

let manifest = null;
const files = new Map();

async function loadManifest() {
  if (DEMO) return { version: 'demo', files: {} };
  try {
    const r = await fetch('release/manifest.json', { cache: 'no-store' });
    if (!r.ok) return null;
    return await r.json();
  } catch {
    return null;
  }
}

/// The release's update file: its name has the version in it.
function updateName() {
  if (DEMO) return 'orpheus-demo.ofw';
  return Object.keys(manifest?.files || {}).find((n) => n.endsWith('.ofw')) || 'update file';
}

/// A release file, checked against the manifest's SHA-256 and size.
async function releaseFile(name) {
  if (files.has(name)) return files.get(name);
  let data;
  if (DEMO) {
    const demo = {
      'monitor.bin': () => w.mockPayload('monitor'),
      'norread.bin': () => w.mockPayload('norread'),
      'norwrite.bin': () => w.mockPayload('norwrite'),
      'norwrite0.bin': () => w.mockPayload('norwrite0'),
      'orpheus-demo.ofw': () => w.mockOfw(2, '0.2.0-demo'),
      'stage1.bin': () => w.mockStage(1),
      'stage2.bin': () => w.mockStage(2),
    };
    data = demo[name]();
  } else {
    const entry = manifest?.files?.[name];
    if (!entry) throw new Error(`the release has no ${name}`);
    const r = await fetch(`release/${entry.path || name}`, { cache: 'no-store' });
    if (!r.ok) throw new Error(`download of ${name} failed (${r.status})`);
    data = new Uint8Array(await r.arrayBuffer());
    if (data.length !== entry.size || w.sha256Hex(data) !== entry.sha256) {
      throw new Error(`${name} does not match the release manifest (SHA-256): not used`);
    }
  }
  files.set(name, data);
  return data;
}

async function payloads(withProg = true, with0 = false) {
  return {
    monitor: await releaseFile('monitor.bin'),
    norread: await releaseFile('norread.bin'),
    norwrite: withProg ? await releaseFile('norwrite.bin') : new Uint8Array(0),
    norwrite0: with0 ? await releaseFile('norwrite0.bin') : new Uint8Array(0),
  };
}

// ------------------------------------------------------------- the player

async function open() {
  if (!dev) throw new Error('no player chosen');
  return WebUsbTransport.open(dev);
}

async function connect() {
  const d = DEMO
    ? (await usb.getDevices())[0]
    : await usb.requestDevice({ filters: FILTERS }).catch((e) => {
        // Closing the browser's device dialogue is no error.
        if (e?.name !== 'NotFoundError') throw e;
      });
  if (!d) return;
  dev = d;
  await describe();
}

/// "Continue" is there whatever the player does by now: one that has been
/// restarted may run Orpheus already, if that was whole.
function inRecovery() {
  if (dev && kindOf(dev) !== 'adfu') throw new Error('the player is not in recovery mode');
}

async function reconnect(kind) {
  say(kind === 'adfu' ? 'Waiting for recovery mode…' : 'Waiting for Orpheus to start…');
  dev = await waitFor(usb, kind);
  await describe();
}

async function describe() {
  canSwitch = false;
  const kind = dev ? kindOf(dev) : 'none';
  $('install').dataset.mode = kind;
  if (kind === 'orpheus') {
    const t = await open();
    const info = JSON.parse(await w.devInfo(t));
    $('inst-device').textContent = `Orpheus is running (build ${info.build.slice(0, 12)}, battery ${info.battery_mv} mV).`;
  } else if (kind === 'adfu') {
    $('inst-device').textContent = 'The player is in recovery mode (USB recovery of its boot ROM).';
  } else {
    $('inst-device').textContent = 'No player chosen.';
  }
  refreshButtons();
}

function refreshButtons() {
  const mode = $('install').dataset.mode;
  for (const p of document.querySelectorAll('.inst-when')) p.hidden = p.dataset.needs === mode;
  // What runs in recovery mode comes from the release.
  const adfu = mode === 'adfu' && !!manifest;
  for (const id of ['inst-backup', 'inst-slots-read', 'inst-reinstall', 'inst-reset']) $(id).disabled = !adfu;
  $('inst-switch').disabled = !(adfu && canSwitch);
  $('inst-update').disabled = $('inst-recovery').disabled = mode !== 'orpheus';
  const b = backupCache;
  $('inst-backup-info').textContent = b
    ? `Backup of ${new Date(b.date).toLocaleString()}: ${b.kind === 'stock' ? 'original firmware' : b.kind}, SHA-256 ${b.sha.slice(0, 16)}…`
    : 'No backup chosen.';
  $('inst-saved').textContent = !b
    ? ''
    : b.saved
      ? 'The saved file was read again and is complete.'
      : 'Now choose the file you saved: the page reads it again before anything can be written.';
  $('inst-first').disabled = $('inst-restore').disabled = !(adfu && b && b.kind === 'stock' && b.saved);
}

function download(bytes, name) {
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([bytes], { type: 'application/octet-stream' }));
  a.download = name;
  a.textContent = `Download ${name} again`;
  const p = $('inst-download');
  p.replaceChildren(a);
  a.click();
}

// ------------------------------------------------------------- flows

/// Update a running Orpheus through the developer channel (UPD-1).
async function doUpdate(file) {
  const meta = JSON.parse(w.checkOfw(file));
  return busy(`Updating to ${meta.version}`, async () => {
    let t = await open();
    const slot = await w.update(t, file, progress('Update'));
    say(`Written to slot ${slot === 0 ? 'A' : 'B'} and verified. Restarting…`);
    const infoOf = async (t) => JSON.parse(await w.devInfo(t));
    const { uptime_ms: uptime } = await infoOf(t);
    await w.reboot(t, 0);
    await t.close();
    say('Waiting for Orpheus to start…');
    dev = await waitRestart(usb, async (d) => infoOf(await WebUsbTransport.open(d)), uptime);
    await describe();
    t = await open();
    const info = await infoOf(t);
    if (info.build !== meta.build) {
      throw new Error('the player restarted with the previous firmware: the new one did not start (see Recovery)');
    }
    say(`Done: Orpheus ${meta.version} is running.`, 'ok');
    return meta.version;
  });
}

async function doBackup() {
  return busy('Reading the whole flash twice', async () => {
    const p = await payloads(false);
    const t = await open();
    const bytes = await w.backup(t, p.monitor, p.norread, progress('Backup'));
    const rec = { bytes, sha: w.sha256Hex(bytes), kind: w.classifyChip(bytes), date: Date.now() };
    download(bytes, backupName(rec.date, rec.sha));
    // Only the original firmware is a way back.
    let too = '';
    if (rec.kind === 'stock') {
      // The same flash as before: its file has been checked already.
      rec.saved = (await store.get(`kept:${rec.sha}`))?.saved === true;
      backupCache = rec;
      too = await keep(rec).then(() => ' This browser keeps a copy, for a while.', () => ' This browser could not keep a copy.');
    }
    say(`Backup read twice and identical (${rec.kind}). It is downloaded.${too} The file is the one that counts: keep it, and choose it below to have it checked.`, 'ok');
    return rec;
  });
}

/// A backup file from the disk: the one just saved, or an older one.
async function chooseBackup(f) {
  const bytes = new Uint8Array(await f.arrayBuffer());
  const sha = w.sha256Hex(bytes);
  if (!undamaged(f.name, sha)) {
    say(`${f.name} is damaged: its content does not fit the checksum in its name. It is not used.`, 'error');
    return;
  }
  const wrong = notABackup(bytes.length, w.classifyChip(bytes));
  if (wrong) {
    say(`${f.name} ${wrong} It is not used.`, 'error');
    return;
  }
  const own = await store.get(`kept:${sha}`);
  const same = !!own || backupCache?.sha === sha;
  backupCache = { bytes, sha, kind: w.classifyChip(bytes), date: own?.date || f.lastModified, saved: true };
  if (own) await keep(backupCache);
  await listKept();
  refreshButtons();
  say(
    same
      ? 'The saved backup is complete: it is what was read from the player.'
      : sumInName(f.name)
        ? 'Backup file read; it fits the checksum in its name.'
        : 'Backup file read. Its name has no checksum, so damage to it cannot be noticed here.',
    'ok',
  );
}

/// The backup an install or a restore works from: of the original firmware,
/// and in a file that was read again.
function savedBackup() {
  const b = backupCache;
  if (!b || b.kind !== 'stock') throw new Error('make or choose a backup of the original firmware first');
  if (!b.saved) throw new Error('choose the backup file you saved first, so that it can be checked');
  return b;
}

/// The box beside the button, then a question of the browser.
function confirmed(id, what) {
  if (!$(id).checked) {
    say(`Not started: ${what} was not confirmed. Read the text beside its button and tick the box first.`);
    return false;
  }
  return HIL || DEMO || window.confirm(`${what}\n\nThis rewrites the player's boot record. Is the battery charged and the cable firm? Do not unplug until the page says that it is done.`);
}

async function doFirstInstall() {
  const b = savedBackup();
  if (!confirmed('inst-confirm-first', 'First install')) return undefined;
  return busy('Installing Orpheus', async () => {
    const p = await payloads(true, true);
    const ofw = await releaseFile(updateName());
    const s2 = await releaseFile('stage2.bin');
    const s1 = await releaseFile('stage1.bin');
    inRecovery();
    const t = await open();
    await asJob('first', b, () => w.firstInstall(t, p.monitor, p.norread, p.norwrite, p.norwrite0, b.bytes, ofw, s2, s1, true, progress('Install')));
    await w.resetPlayer(t);
    await t.close();
    say('Installed. The player restarts into Orpheus. Then switch it off and on once, and keep the backup file.', 'ok');
    if (DEMO) mock.restart();
  }, true);
}

async function doRestore() {
  const b = savedBackup();
  if (!confirmed('inst-confirm-restore', 'Restore the original firmware')) return undefined;
  return busy('Restoring the original firmware', async () => {
    const p = await payloads(true, true);
    inRecovery();
    const t = await open();
    let n = 0;
    await asJob('restore', b, async () => {
      n = await w.restore(t, p.monitor, p.norread, p.norwrite, p.norwrite0, b.bytes, true, progress('Restore'));
    });
    await w.resetPlayer(t);
    await t.close();
    say(`Restored (${n} sectors written). The player starts the original firmware.`, 'ok');
    if (DEMO) mock.restart();
  }, true);
}

async function doSlots() {
  return busy('Reading the firmware slots', async () => {
    const p = await payloads(false);
    const t = await open();
    const s = JSON.parse(await w.slots(t, p.monitor, p.norread));
    const d = (x) => (x.state === 'empty' ? 'empty' : `${x.state}, build ${x.build.slice(0, 12)}`);
    $('inst-slots').textContent = `Slot A: ${d(s.a)}. Slot B: ${d(s.b)}.`;
    canSwitch = s.can_switch;
    say('Slots read.', 'ok');
    return s;
  });
}

async function doSwitch() {
  return busy('Switching to the other firmware', async () => {
    const p = await payloads(true);
    const t = await open();
    await w.switchSlot(t, p.monitor, p.norread, p.norwrite);
    await w.resetPlayer(t);
    await t.close();
    say('Switched. The player restarts into the other firmware.', 'ok');
    if (DEMO) mock.restart();
  });
}

async function doReinstall() {
  return busy('Reinstalling Orpheus', async () => {
    const p = await payloads(true);
    const ofw = await releaseFile(updateName());
    const t = await open();
    await w.reinstall(t, p.monitor, p.norread, p.norwrite, ofw, progress('Reinstall'));
    await w.resetPlayer(t);
    await t.close();
    say('Reinstalled. The player restarts into Orpheus.', 'ok');
    if (DEMO) mock.restart();
  });
}

async function toRecovery() {
  return busy('Restarting into recovery mode', async () => {
    const t = await open();
    await w.reboot(t, 1);
    await t.close();
    if (DEMO) mock.toRecovery();
    if (DEMO) return reconnect('adfu');
    // Recovery mode is another USB device: the browser asks again.
    say('The player restarted into recovery mode. Press "Choose the player" and pick the device without a name. If it cannot be opened, see "Recovery mode" below.');
    dev = null;
    $('install').dataset.mode = 'none';
  });
}

// ------------------------------------------------------------- wiring

async function main() {
  if (!DEMO && !('usb' in navigator)) {
    show('inst-unsupported');
    return;
  }
  await init();
  manifest = await loadManifest();
  if (DEMO) {
    mock = params.get('demo') === 'stock' ? w.MockDevice.stock(Number(params.get('seed')) || 7) : w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0-demo')));
    usb = new MockUsb(mock);
    $('inst-demo').hidden = false;
  } else {
    usb = navigator.usb;
    usb.addEventListener('disconnect', (e) => {
      if (e.device === dev) {
        dev = null;
        $('install').dataset.mode = 'none';
        refreshButtons();
      }
    });
  }
  $('inst-release').textContent = manifest
    ? `Release ${manifest.version}.`
    : 'No release is published here yet. An update works with an .ofw file you choose; backup, first install, restore and repair need the files of a release, so their buttons stay off.';
  for (const [name, who] of Object.entries(TOOLS)) {
    if (!manifest?.files?.[name]) continue;
    const a = document.createElement('a');
    a.href = `release/${name}`;
    a.download = name;
    a.textContent = `${name} (${who})`;
    if (!$('inst-tools').querySelector('a')) $('inst-tools').textContent = '';
    $('inst-tools').append(a, ' ');
  }
  show('install');
  await takeOver();
  backupCache = await ownBackup();
  await listKept();
  await offerContinue();
  const on = (id, f) =>
    $(id).addEventListener('click', () =>
      f().catch((e) => {
        if (!(e instanceof Object && shown.has(e))) say(explain(e), 'error');
      }),
    );
  on('inst-connect', connect);
  on('inst-update', async () => doUpdate($('inst-file').files[0] ? new Uint8Array(await $('inst-file').files[0].arrayBuffer()) : await releaseFile(updateName())));
  on('inst-recovery', toRecovery);
  on('inst-backup', doBackup);
  on('inst-first', doFirstInstall);
  on('inst-restore', doRestore);
  on('inst-slots-read', doSlots);
  on('inst-switch', doSwitch);
  on('inst-reinstall', doReinstall);
  on('inst-reset', async () => {
    const t = await open();
    await w.resetPlayer(t);
    if (DEMO) mock.restart();
  });
  on('inst-resume-go', async () => ((await store.get('job'))?.flow === 'first' ? doFirstInstall() : doRestore()));
  $('inst-backup-file').addEventListener('change', async () => {
    const f = $('inst-backup-file').files[0];
    if (f) await chooseBackup(f).catch((e) => say(`The file could not be read: ${e.message || e}. Choose it again.`, 'error'));
  });
  if (DEMO) await connect();
  refreshButtons();
  say(DEMO ? 'Demo: a simulated player is connected.' : 'Choose the player to begin.');
  if (HIL) {
    window.orpheusInstall = {
      connect: async () => {
        const d = await usb.getDevices();
        dev = d.find((x) => kindOf(x) !== 'other') || null;
        await describe();
        return $('install').dataset.mode;
      },
      info: async () => JSON.parse(await w.devInfo(await open())),
      update: async (url) => doUpdate(new Uint8Array(await (await fetch(url)).arrayBuffer())),
      backup: async () => (await doBackup()).sha,
      slots: doSlots,
      mock,
      sha: (bytes) => w.sha256Hex(bytes),
      files,
    };
    window.orpheusInstallReady = true;
  }
}

main().catch((e) => say(`The installer could not start: ${e.message || e}. Reload the page; if that does not help, use another Chromium-based browser.`, 'error'));
