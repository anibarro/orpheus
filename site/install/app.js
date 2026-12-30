// The Install page (WEB-3, 09 §5): update, first install, restore and
// recovery from a Chromium browser over WebUSB. The protocols and flows
// are the WebAssembly module's (`orpheus-install-web` = orpheus-host);
// this file is the page: device choice, release files and their SHA-256
// against the release manifest, the backup (download + IndexedDB), the
// confirmations, progress, resuming an interrupted job.
//
// install.html?demo runs everything against a simulated player
// (mockusb.js). install.html?hil exposes `window.orpheusInstall` for
// tests/web/install.mjs --device.

import init, * as w from './pkg/orpheus_install_web.js';
import { FILTERS, WebUsbTransport, kindOf, waitFor } from './usb.js';
import { MockUsb } from './mockusb.js';
import { backupName, sumInName, undamaged } from './backup.js';

const $ = (id) => document.getElementById(id);
const params = new URLSearchParams(location.search);
const DEMO = params.has('demo');
const HIL = params.has('hil');

let usb = null;
let dev = null;
let mock = null;
let backupCache = null;

// ------------------------------------------------------------- storage

const store = await (async () => {
  const mem = new Map();
  const fallback = {
    get: async (k) => mem.get(k),
    put: async (k, v) => mem.set(k, v),
    del: async (k) => mem.delete(k),
  };
  if (DEMO || typeof indexedDB === 'undefined') return fallback;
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
      put: (k, v) => tx('readwrite', (s) => s.put(v, k)),
      del: (k) => tx('readwrite', (s) => s.delete(k)),
    };
  } catch {
    return fallback;
  }
})();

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
  if (DEMO || !navigator.locks) return f();
  return navigator.locks.request('orpheus-install', { ifAvailable: true }, (lock) => {
    if (!lock) throw new Error('another tab of this page is working with a player: finish there, or close it');
    return f();
  });
}

/// Errors the page has shown already.
const shown = new WeakSet();

async function busy(label, f) {
  for (const b of document.querySelectorAll('#install button')) b.disabled = true;
  say(`${label}…`);
  try {
    return await alone(f);
  } catch (e) {
    say(`${label} failed: ${e.message || e}`, 'error');
    if (e instanceof Object) shown.add(e);
    throw e;
  } finally {
    done();
    for (const b of document.querySelectorAll('#install button')) b.disabled = false;
    refreshButtons();
  }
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
      'firmware.ofw': () => w.mockOfw(2, '0.2.0-demo'),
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
  dev = DEMO ? (await usb.getDevices())[0] : await usb.requestDevice({ filters: FILTERS });
  await describe();
}

async function reconnect(kind) {
  say(kind === 'adfu' ? 'Waiting for recovery mode…' : 'Waiting for Orpheus to start…');
  dev = await waitFor(usb, kind);
  await describe();
}

async function describe() {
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
  show('inst-orpheus', mode === 'orpheus');
  show('inst-adfu', mode === 'adfu');
  const b = backupCache;
  $('inst-backup-info').textContent = b
    ? `Backup of ${new Date(b.date).toLocaleString()}: ${b.kind === 'stock' ? 'original firmware' : b.kind}, SHA-256 ${b.sha.slice(0, 16)}…`
    : 'No backup yet.';
  $('inst-saved').textContent = !b
    ? ''
    : b.saved
      ? 'The saved file was read again and is complete.'
      : 'Now choose the file you saved: the page reads it again before anything can be written.';
  $('inst-first').disabled = $('inst-restore').disabled = !(b && b.kind === 'stock' && b.saved);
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
    await w.reboot(t, 0);
    await t.close();
    await reconnect('orpheus');
    t = await open();
    const info = JSON.parse(await w.devInfo(t));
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
    // The first backup of the original firmware is never replaced by a
    // later one of a half-installed chip.
    download(bytes, backupName(rec.date, rec.sha));
    const old = await store.get('backup');
    if (!(old && old.kind === 'stock' && rec.kind !== 'stock')) {
      // The same flash as before: its file has been checked already.
      rec.saved = old?.sha === rec.sha && old.saved === true;
      backupCache = rec;
      await store.put('backup', rec);
    }
    say(`Backup read twice and identical (${rec.kind}). It is downloaded and kept in this browser too. Keep the file, and choose it below to have it checked.`, 'ok');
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
  const same = backupCache?.sha === sha;
  backupCache = { bytes, sha, kind: w.classifyChip(bytes), date: same ? backupCache.date : f.lastModified, saved: true };
  if (same) await store.put('backup', backupCache);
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

async function confirmSector0(what) {
  if (HIL || DEMO) return $('inst-confirm0').checked;
  return (
    $('inst-confirm0').checked &&
    window.confirm(`${what}\n\nThis rewrites the player's boot record (flash sector 0). The backup is saved. Continue?`)
  );
}

async function doFirstInstall() {
  const b = savedBackup();
  if (!(await confirmSector0('First install'))) return say('Not started: the boot-record step was not confirmed.');
  return busy('Installing Orpheus', async () => {
    const p = await payloads(true, true);
    const ofw = await releaseFile('firmware.ofw');
    const s2 = await releaseFile('stage2.bin');
    const s1 = await releaseFile('stage1.bin');
    await store.put('backup', b); // what "Continue" goes on with
    await store.put('job', { flow: 'first', date: Date.now() });
    const t = await open();
    await w.firstInstall(t, p.monitor, p.norread, p.norwrite, p.norwrite0, b.bytes, ofw, s2, s1, true, progress('Install'));
    await store.del('job');
    await w.resetPlayer(t);
    await t.close();
    say('Installed. The player restarts into Orpheus.', 'ok');
    if (DEMO) mock.restart();
  });
}

async function doRestore() {
  const b = savedBackup();
  if (!(await confirmSector0('Restore the original firmware'))) return say('Not started: not confirmed.');
  return busy('Restoring the original firmware', async () => {
    const p = await payloads(true, true);
    await store.put('backup', b);
    await store.put('job', { flow: 'restore', date: Date.now() });
    const t = await open();
    const n = await w.restore(t, p.monitor, p.norread, p.norwrite, p.norwrite0, b.bytes, true, progress('Restore'));
    await store.del('job');
    await w.resetPlayer(t);
    await t.close();
    say(`Restored (${n} sectors written). The player starts the original firmware.`, 'ok');
    if (DEMO) mock.restart();
  });
}

async function doSlots() {
  return busy('Reading the firmware slots', async () => {
    const p = await payloads(false);
    const t = await open();
    const s = JSON.parse(await w.slots(t, p.monitor, p.norread));
    const d = (x) => (x.state === 'empty' ? 'empty' : `${x.state}, build ${x.build.slice(0, 12)}`);
    $('inst-slots').textContent = `Slot A: ${d(s.a)}. Slot B: ${d(s.b)}.`;
    $('inst-switch').disabled = !s.can_switch;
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
    const ofw = await releaseFile('firmware.ofw');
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
    say('The player restarted into recovery mode. Press "Choose the player" and pick the device without a name.');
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
    mock = params.get('demo') === 'stock' ? w.MockDevice.stock(7) : w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0-demo')));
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
    : 'No release is published here yet: the Update can use an .ofw file you choose; first install and recovery need a release.';
  show('install');
  backupCache = (await store.get('backup')) || null;
  const job = await store.get('job');
  if (job) {
    show('inst-resume');
    $('inst-resume-text').textContent = `A ${job.flow === 'first' ? 'first install' : 'restore'} was interrupted on ${new Date(job.date).toLocaleString()}. Put the player in recovery mode, choose it and continue: it carries on where it stopped.`;
  }
  const on = (id, f) =>
    $(id).addEventListener('click', () =>
      f().catch((e) => {
        // Closing the browser's device dialogue is no error.
        if (e?.name !== 'NotFoundError' && !(e instanceof Object && shown.has(e))) say(`${e.message || e}`, 'error');
      }),
    );
  on('inst-connect', connect);
  on('inst-update', async () => doUpdate($('inst-file').files[0] ? new Uint8Array(await $('inst-file').files[0].arrayBuffer()) : await releaseFile('firmware.ofw')));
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
    if (f) await chooseBackup(f).catch((e) => say(`The file could not be read: ${e.message || e}`, 'error'));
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
    };
    window.orpheusInstallReady = true;
  }
}

main().catch((e) => say(`The installer could not start: ${e.message || e}`, 'error'));
