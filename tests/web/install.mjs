#!/usr/bin/env node
// The browser installer's tests (WEB-3, 09 §5). Node 22 or later; no
// packages.
//
//   node tests/web/install.mjs                 mock-device suite (Node)
//   node tests/web/install.mjs --page          the page in demo mode, headless Chromium
//   node tests/web/install.mjs --device [--ofw FILE.ofw] [--backup]
//                                              the real player, Chromium (HIL; the lead runs it)
//
// Needs `cargo xtask site` and `cargo xtask wasm` (target/orpheus/site).
//
// * Default: the WebAssembly module's real flows (orpheus-host) through
//   the page's WebUSB transport (site/install/usb.js) against the
//   simulated player in WebUSB's shape (site/install/mockusb.js): update
//   through the developer channel, a damaged file refused, the backup read
//   twice (a damaged piece again), first install (refused without
//   the confirmation; interrupted and resumed), restore, recovery slot
//   switch; no forbidden write at any point.
// * --page: install.html?demo&hil in headless Chromium: the page's own
//   update and recovery buttons' code paths against the simulated player.
// * --device: install.html?hil with the real player in a visible Chromium
//   with its own persistent profile (target/orpheus/install-hil-profile).
//   WebUSB permission: granted once in that profile (the first run asks:
//   press "Choose the player" and pick the YM03; later runs find it). Only
//   safe steps: INFO; with --ofw an update of the running Orpheus and a
//   check that the new build starts; with --backup (player in recovery
//   mode) a read-only backup. Never a first install or restore.

import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { existsSync, readFileSync, statSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve, dirname, extname, normalize } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import assert from 'node:assert/strict';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : def;
};
const has = (name) => args.includes(`--${name}`);
const site = resolve(opt('site', join(ROOT, 'target/orpheus/site')));
const pkg = join(site, 'install/pkg');
if (!existsSync(join(pkg, 'orpheus_install_web_bg.wasm'))) {
  console.error(`${pkg} is missing: run \`cargo xtask site\` and \`cargo xtask wasm\` first`);
  process.exit(2);
}

// ------------------------------------------------------------- Node suite

async function suite() {
  const w = await import(pathToFileURL(join(pkg, 'orpheus_install_web.js')));
  await w.default({ module_or_path: readFileSync(join(pkg, 'orpheus_install_web_bg.wasm')) });
  const { WebUsbTransport } = await import(pathToFileURL(join(ROOT, 'site/install/usb.js')));
  const { MockUsb } = await import(pathToFileURL(join(ROOT, 'site/install/mockusb.js')));
  const P = { monitor: w.mockPayload('monitor'), norread: w.mockPayload('norread'), norwrite: w.mockPayload('norwrite'), norwrite0: w.mockPayload('norwrite0') };
  const quiet = () => {};
  const open = async (mock) => WebUsbTransport.open((await new MockUsb(mock).getDevices())[0]);
  const TOP = 0x7e0000;
  let n = 0;
  const test = async (name, f) => {
    await f();
    n++;
    console.log(`  ok  ${name}`);
  };

  await test('update through the developer channel, then recovery switches back', async () => {
    const mock = w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0')));
    let t = await open(mock);
    assert.ok(JSON.parse(await w.devInfo(t)).build.startsWith('01'));
    const file = w.mockOfw(2, '0.2.0');
    assert.equal(JSON.parse(w.checkOfw(file)).version, '0.2.0');
    let last = 0;
    const slot = await w.update(t, file, (_what, done) => { last = done; });
    assert.equal(slot, 1);
    assert.ok(last > 0, 'progress reported');
    await w.reboot(t, 0);
    t = await open(mock);
    assert.ok(JSON.parse(await w.devInfo(t)).build.startsWith('02'));
    assert.equal(mock.booted(), 1);
    // The new firmware keeps failing to start: recovery.
    mock.toRecovery();
    t = await open(mock);
    const s = JSON.parse(await w.slots(t, P.monitor, P.norread));
    assert.equal(s.a.state, 'superseded');
    assert.equal(s.b.state, 'valid');
    await w.switchSlot(t, P.monitor, P.norread, P.norwrite);
    assert.equal(mock.booted(), 0);
    assert.equal(mock.violations(), 0);
  });

  await test('regress_update_sent_its_chunks_without_a_pause: the page pauses too', async () => {
    const mock = w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0')));
    const t = await open(mock);
    const file = w.mockOfw(2, '0.2.0');
    let run = 0;
    let most = 0;
    let pauses = 0;
    // A player that takes 45 ms a chunk (the simulated one takes none).
    let took = 0;
    const now = t.now.bind(t);
    t.now = () => now() + took;
    const out = t.controlOut.bind(t);
    t.controlOut = (request, value, ...rest) => {
      if (value === 1) {
        most = Math.max(most, ++run);
        took += 45;
      }
      return out(request, value, ...rest);
    };
    const sleep = t.sleep.bind(t);
    t.sleep = async (ms) => {
      const t0 = performance.now();
      await sleep(ms);
      // (A timer may be early by a fraction of a millisecond.)
      if (performance.now() - t0 > 18) {
        if (run) pauses++;
        run = 0;
      }
    };
    assert.equal(await w.update(t, file, quiet), 1);
    assert.ok(most > 0 && most <= 5 && pauses >= 6, `${most} chunks without a pause, ${pauses} pauses`);
  });

  await test('regress_page_took_the_firmware_before_for_the_restarted_one', async () => {
    // The player of 2026-12-31: 0.1 s after the restart's command the
    // firmware from before still answered, and the page said that it was done
    // (or, from another version, that the new one had not started).
    const { waitRestart } = await import(pathToFileURL(join(ROOT, 'site/install/usb.js')));
    const player = (answers) => {
      let n = 0;
      return {
        getDevices: async () => (answers[Math.min(n, answers.length - 1)] === 'off' ? (n++, []) : [{ vendorId: 0x1209, productId: 0x0001 }]),
        info: async () => {
          const a = answers[Math.min(n++, answers.length - 1)];
          if (a === 'silent') throw new Error('The device was disconnected.');
          return { uptime_ms: a };
        },
        asked: () => n,
      };
    };
    const good = player([164_000, 164_300, 'silent', 'off', 'silent', 900]);
    await waitRestart(good, good.info, 163_900);
    assert.equal(good.asked(), 6);
    const stays = player([164_000]);
    await assert.rejects(waitRestart(stays, stays.info, 163_900, 700), /the player did not restart/);
    const dark = player(['silent', 'off']);
    await assert.rejects(waitRestart(dark, dark.info, 163_900, 700), /Orpheus did not start/);
  });

  await test('an update that breaks off says that the version before still runs', async () => {
    const { advice } = await import(pathToFileURL(join(ROOT, 'site/install/advice.js')));
    const mock = w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0')));
    const t = await open(mock);
    const out = t.controlOut.bind(t);
    const gone = () => Promise.reject(new Error("Failed to execute 'controlTransferOut' on 'USBDevice': The device was disconnected."));
    t.controlOut = (request, value, index, ...rest) => (value === 1 && index >= 20 ? gone() : out(request, value, index, ...rest));
    t.controlIn = gone;
    const e = await w.update(t, w.mockOfw(2, '0.2.0'), quiet).then(() => assert.fail(), (x) => x);
    assert.match(`${e.message}`, /^chunk 20: .*disconnected/);
    for (const text of [`${e.name} ${e.message}`, 'Error update failed: read-back differs', 'Error commit: refused']) {
      assert.match(advice(text), /still runs the version it had.*once more.*switch the player off and on first.*orpheus-….ofw.*Update firmware/, text);
    }
    assert.equal(mock.booted(), 0);
  });

  await test('a damaged update file never reaches the player', async () => {
    const mock = w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0')));
    const t = await open(mock);
    const bad = w.mockOfw(2, '0.2.0');
    bad[bad.length - 50] ^= 1;
    assert.throws(() => w.checkOfw(bad), /SHA-256/);
    await assert.rejects(w.update(t, bad, quiet), /SHA-256/);
    assert.equal(mock.booted(), 0);
  });

  await test('backup reads the flash twice; a piece damaged on the way is read again', async () => {
    const mock = w.MockDevice.stock(3);
    const t = await open(mock);
    const b = await w.backup(t, P.monitor, P.norread, quiet);
    assert.equal(b.length, 8 << 20);
    assert.deepEqual(b, mock.chip());
    assert.equal(w.classifyChip(b), 'stock');
    mock.flakyRead();
    assert.deepEqual(await w.backup(t, P.monitor, P.norread, quiet), b, 'the damaged piece is read again');
  });

  const release = () => ({ ofw: w.mockOfw(4, '0.4.0'), s2: w.mockStage(2), s1: w.mockStage(1) });
  const install = (t, b, r, confirmed) =>
    w.firstInstall(t, P.monitor, P.norread, P.norwrite, P.norwrite0, b, r.ofw, r.s2, r.s1, confirmed, quiet);

  await test('first install: refused unconfirmed, then installed; sector 0 only in its step', async () => {
    const mock = w.MockDevice.stock(5);
    const t = await open(mock);
    const b = await w.backup(t, P.monitor, P.norread, quiet);
    const r = release();
    await assert.rejects(install(t, b, r, false), /confirmation/);
    assert.deepEqual(mock.chip(), b, 'nothing written');
    await install(t, b, r, true);
    const chip = mock.chip();
    assert.deepEqual(chip.subarray(TOP), b.subarray(TOP), 'vendor data untouched');
    assert.deepEqual(chip.subarray(0, 512), r.s1);
    assert.ok(mock.sector0Writes() > 0);
    assert.equal(mock.violations(), 0);
    mock.restart();
    assert.equal(mock.mode(), 'firmware');
    assert.equal(mock.booted(), 0);
    // A second first install on what is now Orpheus is refused.
    mock.toRecovery();
    const t2 = await open(mock);
    const b2 = await w.backup(t2, P.monitor, P.norread, quiet);
    assert.equal(w.classifyChip(b2), 'orpheus');
    await assert.rejects(install(t2, b2, r, true), /original firmware/);
  });

  await test('an interrupted first install resumes where it stopped', async () => {
    const ref = w.MockDevice.stock(6);
    const tr = await open(ref);
    const br = await w.backup(tr, P.monitor, P.norread, quiet);
    await install(tr, br, release(), true);
    for (const cut of [2, 9, 20]) {
      const mock = w.MockDevice.stock(6);
      const t = await open(mock);
      const b = await w.backup(t, P.monitor, P.norread, quiet);
      mock.failCall(cut);
      await assert.rejects(install(t, b, release(), true));
      mock.failCall(0);
      await install(t, b, release(), true);
      assert.deepEqual(mock.chip(), ref.chip(), `cut ${cut}`);
      assert.equal(mock.violations(), 0);
    }
  });

  await test('restore puts the original firmware back below 0x7E0000', async () => {
    const mock = w.MockDevice.stock(8);
    const t = await open(mock);
    const b = await w.backup(t, P.monitor, P.norread, quiet);
    await install(t, b, release(), true);
    const n = await w.restore(t, P.monitor, P.norread, P.norwrite, P.norwrite0, b, true, quiet);
    assert.ok(n > 2);
    assert.deepEqual(mock.chip().subarray(0, TOP), b.subarray(0, TOP));
    assert.equal(mock.violations(), 0);
    await assert.rejects(w.restore(t, P.monitor, P.norread, P.norwrite, P.norwrite0, b, false, quiet), /confirmation/);
    mock.restart();
    assert.equal(mock.mode(), 'adfu', 'the original firmware is not Orpheus (no slot): the mock stays in recovery');
  });

  // Regression (review of the fork, FORK-2, 2026-12-30): "Reinstall" had no backup
  // and no look at the player before it wrote.
  await test('reinstall and switch refuse a player with its original firmware', async () => {
    const mock = w.MockDevice.stock(9);
    const t = await open(mock);
    const before = mock.chip();
    await assert.rejects(w.reinstall(t, P.monitor, P.norread, P.norwrite, release().ofw, quiet), /not installed/);
    await assert.rejects(w.switchSlot(t, P.monitor, P.norread, P.norwrite), /not installed/);
    assert.deepEqual(mock.chip(), before, 'nothing written');
  });

  await test('restore refuses the backup of another player', async () => {
    const mock = w.MockDevice.stock(10);
    const t = await open(mock);
    const before = mock.chip();
    const other = w.MockDevice.stock(11).chip();
    await assert.rejects(w.restore(t, P.monitor, P.norread, P.norwrite, P.norwrite0, other, true, quiet), /another player/);
    assert.deepEqual(mock.chip(), before, 'nothing written');
  });

  await test('a damaged backup file is known by the checksum in its name', async () => {
    const { backupName, sumInName, undamaged } = await import(pathToFileURL(join(ROOT, 'site/install/backup.js')));
    const b = w.MockDevice.stock(12).chip();
    const name = backupName(0, w.sha256Hex(b));
    assert.match(name, /^ym03-backup-1970-01-01-[0-9a-f]{8}\.bin$/);
    assert.ok(undamaged(name, w.sha256Hex(b)) && undamaged(name.replace('.bin', ' (1).bin'), w.sha256Hex(b)));
    b[0x123456] ^= 1;
    assert.ok(!undamaged(name, w.sha256Hex(b)) && !undamaged(name.replace('.bin', ' (1).bin'), w.sha256Hex(b)));
    for (const other of ['ym03-backup.bin', 'nor-20261230.bin']) assert.equal(sumInName(other), null);
  });

  await test('every error says what to do next', async () => {
    const { advice } = await import(pathToFileURL(join(ROOT, 'site/install/advice.js')));
    const kinds = {
      'no player chosen': /Choose the player/,
      'the player is not in recovery mode': /Restart into recovery mode/,
      "SecurityError Failed to execute 'open' on 'USBDevice': Access denied.": /WinUSB.*udev/,
      "NetworkError Failed to execute 'claimInterface' on 'USBDevice': Unable to claim interface.": /Another program/,
      'the backup does not show the original firmware: use Update or Recovery instead': /before the first install/,
      'choose the backup file you saved first, so that it can be checked': /downloads folder/,
      "the player's flash chip is write-protected: nothing was written": /keeps its firmware/,
      'stage1.bin does not match the release manifest (SHA-256): not used': /Nothing was written/,
      'the player did not enter recovery mode': /hold Next/,
      'Orpheus did not start': /by itself/,
      'no other firmware to switch to': /Reinstall/,
      'an install was begun on this player, but not with this backup: choose the backup that was made before it, or restore the original firmware from that one': /this very player.*"Restore" with it/,
      'the install that was begun with this backup cannot be continued, as something else has been written to the player since': /"Restore" with the same backup/,
      'there is no Orpheus in the player to replace: use First install or Restore (nothing was written)': /Continue.*Restore/,
    };
    for (const [text, want] of Object.entries(kinds)) assert.match(advice(text), want, text);
    // What the flows themselves say, whatever its wording.
    const mock = w.MockDevice.stock(10);
    const t = await open(mock);
    const said = (p) => p.then(() => assert.fail(), (e) => advice(`${e.message || e}`, true));
    assert.match(await said(w.restore(t, P.monitor, P.norread, P.norwrite, P.norwrite0, w.MockDevice.stock(11).chip(), true, quiet)), /this very player/);
    assert.match(await said(w.reinstall(t, P.monitor, P.norread, P.norwrite, release().ofw, quiet)), /First install/);
    assert.match(advice('bulk OUT: no answer within 1000 ms', true), /press Continue/);
    assert.match(advice('bulk OUT: no answer within 1000 ms'), /try once more/);
  });

  await test('the transport reports a stalled transfer', async () => {
    const mock = w.MockDevice.withOrpheus(w.ofwImage(w.mockOfw(1, '0.1.0')));
    const t = await open(mock);
    await assert.rejects(t.controlIn(0x55, 0, 0, 4, 1000), /stall/);
    await assert.rejects(t.bulkOut(new Uint8Array(31), 1000), /stall/);
  });

  console.log(`installer mock-device suite: ${n} tests passed`);
}

// ------------------------------------------------------------- Chromium

const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.wasm': 'application/wasm', '.css': 'text/css', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png' };

function serve(extra = {}) {
  const server = createServer((req, res) => {
    const path = decodeURIComponent(new URL(req.url, 'http://x').pathname);
    if (extra[path]) {
      res.writeHead(200, { 'content-type': 'application/octet-stream' }).end(extra[path]);
      return;
    }
    let file = normalize(join(site, path));
    if (!file.startsWith(site)) return res.writeHead(403).end();
    if (existsSync(file) && statSync(file).isDirectory()) file = join(file, 'index.html');
    if (!existsSync(file)) return res.writeHead(404).end('not found');
    res.writeHead(200, { 'content-type': TYPES[extname(file)] || 'application/octet-stream', 'cache-control': 'no-store' });
    res.end(readFileSync(file));
  });
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok(server)));
}

function which(names) {
  for (const n of names) for (const d of (process.env.PATH || '').split(':')) if (existsSync(join(d, n))) return join(d, n);
  return null;
}

async function browser(url, headed, profile) {
  const bin = opt('bin', null) || process.env.CHROME || which(['chromium-browser', 'chromium', 'google-chrome', 'google-chrome-stable']);
  if (!bin) throw new Error('no Chromium found (--bin PATH or $CHROME)');
  const proc = spawn(bin, [...(headed ? [] : ['--headless=new']), '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run', '--no-default-browser-check', ...(process.env.CI ? ['--no-sandbox'] : []), 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  const wsUrl = await new Promise((ok, err) => {
    let buf = '';
    proc.stderr.on('data', (d) => {
      buf += d;
      const m = buf.match(/DevTools listening on (ws:\/\/\S+)/);
      if (m) ok(m[1]);
    });
    proc.on('exit', (c) => err(new Error(`${bin} exited (${c}): ${buf.slice(-400)}`)));
  });
  const port = new URL(wsUrl).port;
  const page = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === 'page');
  const first = await tab(page, url);
  return {
    ...first,
    /// Another tab of the same browser: the same storage and locks.
    another: async (u) => tab(await (await fetch(`http://127.0.0.1:${port}/json/new?about:blank`, { method: 'PUT' })).json(), u),
    close: () => { first.close(); proc.kill(); },
  };
}

async function tab(page, url) {
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok, err) => { ws.onopen = ok; ws.onerror = err; });
  let id = 0;
  const pending = new Map();
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.method === 'Runtime.exceptionThrown') console.log('  [exception]', m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text);
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id);
      pending.delete(m.id);
      m.error ? p.bad(new Error(m.error.message)) : p.ok(m.result);
    }
  };
  // A call that is never answered says which one it was.
  const call = (method, params = {}) => new Promise((ok, bad) => {
    const n = ++id;
    // (A whole update of a real player with its restart takes about 45 s.)
    const t = setTimeout(() => bad(new Error(`no answer to ${method} ${JSON.stringify(params).slice(0, 200)}`)), 180000);
    const end = (f) => (v) => { clearTimeout(t); f(v); };
    pending.set(n, { ok: end(ok), bad: end(bad) });
    ws.send(JSON.stringify({ id: n, method, params }));
  });
  await call('Runtime.enable');
  await call('Page.navigate', { url });
  const evaluate = async (expr) => {
    const r = await call('Runtime.evaluate', { expression: expr, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  const t0 = Date.now();
  while (!(await evaluate('window.orpheusInstallReady === true').catch(() => false))) {
    if (Date.now() - t0 > 30000) throw new Error(`the page did not start: ${await evaluate("document.getElementById('inst-status')?.textContent")}`);
    await new Promise((r) => setTimeout(r, 200));
  }
  const shot = async (path) => {
    // A tab behind another one may never paint, and the call then hangs.
    await call('Page.bringToFront');
    await call('Emulation.setDeviceMetricsOverride', { width: 1000, height: 1400, deviceScaleFactor: 1, mobile: false });
    const r = await call('Page.captureScreenshot', { format: 'png', captureBeyondViewport: true });
    writeFileSync(path, Buffer.from(r.data, 'base64'));
  };
  return { evaluate, shot, close: () => ws.close() };
}

async function page() {
  const server = await serve();
  const b = await browser(`http://127.0.0.1:${server.address().port}/install.html?demo&hil`, false, mkdtempSync(join(tmpdir(), 'orpheus-install-')));
  try {
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'orpheus');
    const before = (await b.evaluate('orpheusInstall.info()')).build;
    // regress_progress_was_out_of_sight (2027-01-02): the status and the bar
    // were at the top of the page, far above the button that was pressed.
    const sight = await b.evaluate(`(async () => {
      const seen = (id) => {
        const r = document.getElementById(id).getBoundingClientRect();
        const at = r.width > 0 && document.elementFromPoint(r.left + Math.min(r.width, 20) / 2, (r.top + r.bottom) / 2);
        return !!at && at.id === id;
      };
      const button = document.getElementById('inst-update');
      button.scrollIntoView({ block: 'center' });
      const out = { scrolled: scrollY, button: seen('inst-update'), status: false, bar: false };
      button.click();
      for (const t0 = Date.now(); Date.now() - t0 < 3000; ) {
        await new Promise((r) => setTimeout(r, 5));
        out.status ||= seen('inst-status');
        out.bar ||= seen('inst-progress');
      }
      out.end = seen('inst-status');
      return out;
    })()`);
    assert.ok(sight.scrolled > 500, 'the button is far down the page');
    assert.deepEqual({ ...sight, scrolled: 0 }, { scrolled: 0, button: true, status: true, bar: true, end: true }, 'progress in sight beside the button');
    const after = (await b.evaluate('orpheusInstall.info()')).build;
    assert.notEqual(before, after, 'the demo update changed the running build');
    const status = await b.evaluate("document.getElementById('inst-status').textContent");
    assert.match(status, /Done/);
    const png = join(ROOT, 'target/orpheus/install-demo.png');
    await b.shot(png);
    console.log(`installer page (demo, Chromium): update ok: ${status}; screenshot ${png}`);
  } finally {
    b.close();
  }
  await releasePage(server);
  await stockPage(server);
  await halfWayPage(server);
  await keptBackupsPage(server).finally(() => server.close());
}

// A stock demo player in the browser, and the steps of a visitor; `again`
// opens the page anew, as after a reload, with the same browser storage.
async function stockTabs(server) {
  const url = `http://127.0.0.1:${server.address().port}/install.html?demo=stock&hil`;
  const b = await browser(url, false, mkdtempSync(join(tmpdir(), 'orpheus-install-')));
  const text = (t, id) => t.evaluate(`document.getElementById('${id}').textContent`);
  const until = async (t, want, what) => {
    for (const t0 = Date.now(); !want.test(await text(t, 'inst-status')); ) {
      if (Date.now() - t0 > 60000) throw new Error(`${what}: ${await text(t, 'inst-status')}`);
      await new Promise((r) => setTimeout(r, 100));
    }
  };
  const press = async (t, id, want) => {
    assert.ok(!(await t.evaluate(`document.getElementById('${id}').disabled`)), `${id} is off`);
    await t.evaluate(`document.getElementById('inst-status').textContent = ''; document.getElementById('${id}').click()`);
    await until(t, want, id);
  };
  // `bytes`: an expression with `w` (the module) and `own` (the downloaded backup).
  const choose = async (t, name, bytes, want) => {
    await t.evaluate(`(async () => {
      document.getElementById('inst-status').textContent = '';
      const w = await import('/install/pkg/orpheus_install_web.js');
      const a = document.querySelector('#inst-download a');
      const own = a && new Uint8Array(await (await fetch(a.href)).arrayBuffer());
      const t = new DataTransfer();
      t.items.add(new File([${bytes}], ${JSON.stringify(name)}));
      const i = document.getElementById('inst-backup-file');
      i.files = t.files;
      i.dispatchEvent(new Event('change'));
    })()`);
    await until(t, want, name);
  };
  const friend = (t) => choose(t, 'friend.bin', 'w.MockDevice.stock(9).chip()', /Backup file read/);
  const sum = async (t) => (await text(t, 'inst-backup-info')).match(/SHA-256 ([0-9a-f]{16})/)?.[1];
  const again = async (query = '') => {
    const t = await b.another(url + query);
    assert.equal(await t.evaluate('orpheusInstall.connect()'), 'adfu');
    return t;
  };
  const tick = (t, id) => t.evaluate(`document.getElementById('inst-confirm-${id}').checked = true`);
  return { b, text, press, choose, friend, sum, again, tick };
}

// An install that broke off, and what happens then (VER-2, 2027-01-01).
// Regression: with the site's files replaced by a later release's, "Continue"
// refused the right backup once the original firmware had run since it was
// read; the refusal took "Continue" itself away too; and the end of one
// player's job ended another's.
async function halfWayPage(server) {
  const { b, text, press, choose, sum, again, tick } = await stockTabs(server);
  const TOP = 0x7e0000;
  const chip = () => b.evaluate(`orpheusInstall.sha(orpheusInstall.mock.chip().subarray(0, ${TOP}))`);
  const offered = (t) => t.evaluate("!document.getElementById('inst-resume').hidden");
  const ran = () => b.evaluate(`for (let i = 0; i < 32; i++) orpheusInstall.mock.poke(${TOP} + i * 4096, new Uint8Array(16).fill(Math.random() * 255))`);
  const later = (seed) => b.evaluate(`(async () => {
    const w = await import('/install/pkg/orpheus_install_web.js');
    const ofw = w.mockOfw(${seed}, '0.3.${seed}-demo');
    orpheusInstall.files.set('orpheus-demo.ofw', ofw);
    return JSON.parse(w.checkOfw(ofw)).build;
  })()`);
  // Breaks off as soon as the firmware is begun.
  const broken = async () => {
    const begun = () => b.evaluate('orpheusInstall.sha(orpheusInstall.mock.chip().subarray(0x2000, 0x3000))');
    const before = await begun();
    for (let cut = 140; (await begun()) === before; cut += 3) {
      await b.evaluate(`orpheusInstall.mock.failCall(${cut})`);
      await press(b, 'inst-first', /failed.*Continue/);
    }
    await b.evaluate('orpheusInstall.mock.failCall(0)');
    assert.equal(await b.evaluate('orpheusInstall.mock.booted()'), -1, 'not whole yet');
  };
  try {
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'adfu');
    const original = await chip();
    await press(b, 'inst-backup', /identical \(stock\)/);
    await choose(b, 'mine.bin', 'own', /is complete/);
    const mine = await sum(b);
    await tick(b, 'first');
    await tick(b, 'restore');

    await ran();
    await broken();
    const build = await later(9);
    await press(b, 'inst-resume-go', /^Installed/);
    assert.equal((await b.evaluate('orpheusInstall.mock.booted()')), 0);
    assert.ok(!(await offered(b)), 'done: nothing to continue');
    await b.evaluate('orpheusInstall.mock.toRecovery()');
    await press(b, 'inst-slots-read', /Slots read/);
    assert.ok((await text(b, 'inst-slots')).includes(`Slot A: valid, build ${build.slice(0, 12)}`), await text(b, 'inst-slots'));
    await press(b, 'inst-restore', /^Restored/);
    assert.equal(await chip(), original);

    // Broken off while the rest was erased: Orpheus is whole and has been
    // started. "Continue" wants recovery mode again, and is not lost.
    await b.evaluate('orpheusInstall.mock.toRecovery()');
    for (let cut = 200; (await b.evaluate('orpheusInstall.mock.booted()')) !== 0; cut += 5) {
      await b.evaluate(`orpheusInstall.mock.failCall(${cut})`);
      await press(b, 'inst-first', /failed.*Continue/);
    }
    await b.evaluate('orpheusInstall.mock.failCall(0); orpheusInstall.mock.restart()');
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'orpheus');
    await press(b, 'inst-resume-go', /not in recovery mode.*Restart into recovery mode/);
    assert.ok(await offered(b));
    await b.evaluate('orpheusInstall.mock.toRecovery()');
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'adfu');
    await press(b, 'inst-resume-go', /^Installed/);
    await b.evaluate('orpheusInstall.mock.toRecovery()');
    await press(b, 'inst-restore', /^Restored/);
    assert.equal(await chip(), original);

    // "Continue" on another player: refused, and still there.
    await b.evaluate('orpheusInstall.mock.toRecovery()');
    await ran();
    await broken();
    const two = await again('&seed=9');
    await tick(two, 'first');
    assert.ok(await offered(two));
    await press(two, 'inst-resume-go', /this very player/);
    assert.ok(await offered(two), 'refused, but still offered');
    assert.equal(await sum(two), mine);
    // That player's own install from begin to end leaves the first one's.
    await press(two, 'inst-backup', /identical \(stock\)/);
    await choose(two, 'theirs.bin', 'own', /is complete/);
    await press(two, 'inst-first', /^Installed/);
    assert.ok(await offered(two), "the other player's job stays");
    two.close();

    // Something else was written: no way on, but the way back, with this backup.
    await b.evaluate('orpheusInstall.mock.poke(0x300000, new Uint8Array(4096))');
    await press(b, 'inst-resume-go', /cannot be continued.*"Restore" with the same backup/);
    assert.ok(await offered(b), 'refused, but still offered');
    assert.equal(await sum(b), mine);
    await press(b, 'inst-restore', /^Restored/);
    assert.equal(await chip(), original);
    assert.ok(!(await offered(b)), 'the restore ends the install of this player');
    assert.equal(await b.evaluate('orpheusInstall.mock.violations()'), 0);
    console.log("installer page (Chromium): half way: continued with a later release, refused and still offered, Restore with the same backup, another player's job ok");
  } finally {
    b.close();
  }
}

// The backups that the browser keeps. Regression (VER-2, 2027-01-01): "First
// install" and "Restore" put the chosen file in the place of the one kept
// backup before the player had been looked at. With another player's file the
// step was refused, and the kept backup of this player was gone, in the
// middle of an install too. The backup of a second player replaced the first
// one's as well, without a word.
async function keptBackupsPage(server) {
  const { b, text, press, choose, friend, sum, again, tick } = await stockTabs(server);
  try {
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'adfu');
    await press(b, 'inst-backup', /identical \(stock\).*The file is the one that counts/);
    await choose(b, 'mine.bin', 'own', /is complete/);
    const mine = await sum(b);

    for (const id of ['first', 'restore']) {
      await tick(b, id);
      await friend(b);
      await press(b, `inst-${id}`, /this very player/);
      assert.equal(await sum(b), mine, `${id}: back to this player's backup`);
      const t = await again();
      assert.equal(await sum(t), mine, `${id}: still kept`);
      assert.ok(await t.evaluate("document.getElementById('inst-resume').hidden"), 'nothing was begun');
      t.close();
    }

    // In the middle of an install, where it is the way on and the way back.
    const chip = () => b.evaluate('orpheusInstall.sha(orpheusInstall.mock.chip())');
    const original = await chip();
    for (let cut = 140; (await chip()) === original; cut += 5) {
      await b.evaluate(`orpheusInstall.mock.failCall(${cut})`);
      await press(b, 'inst-first', /failed.*Continue/);
    }
    await b.evaluate('orpheusInstall.mock.failCall(0)');
    for (const id of ['inst-first', 'inst-restore']) {
      await friend(b);
      await press(b, id, /this very player/);
      assert.equal(await sum(b), mine, id);
      const t = await again();
      assert.equal(await sum(t), mine, `after an interrupted install, ${id}`);
      assert.match(await text(t, 'inst-resume-text'), /first install/, 'Continue goes on with the install');
      t.close();
    }
    await press(b, 'inst-resume-go', /^Installed/);

    // Regression (VER-2, 2027-01-01): a file that was cut short, or no
    // backup at all, was answered with "Backup file read", in green; the
    // buttons stayed off without a reason, and the good one was let go.
    for (const [name, bytes, want] of [
      ['short.bin', 'own.subarray(0, 0x700000)', /short\.bin is not a whole backup: it has 7340032 bytes, a backup has 8388608/],
      ['empty.bin', 'new Uint8Array(0)', /not a whole backup/],
      ['song.bin', 'new Uint8Array(0x800000).fill(7)', /not a backup of the original firmware/],
      ['late.bin', 'orpheusInstall.mock.chip()', /Orpheus was installed already/],
    ]) {
      await choose(b, name, bytes, want);
      assert.equal(await sum(b), mine, `${name}: the good one stays chosen`);
    }

    // A second player: both are kept, and each can be had as a file again.
    const two = await again('&seed=9');
    await press(two, 'inst-backup', /identical \(stock\)/);
    const other = await sum(two);
    assert.notEqual(other, mine);
    const three = await again();
    const list = await text(three, 'inst-kept-list');
    assert.ok(list.includes(mine) && list.includes(other), list);
    assert.equal(await sum(three), undefined, 'with two players the page does not guess');
    await three.shot(join(ROOT, 'target/orpheus/install-demo-kept.png'));
    await three.evaluate(`[...document.querySelectorAll('#inst-kept-list p')].find((p) => p.textContent.includes('${mine}')).querySelectorAll('button').forEach((b) => b.click())`);
    assert.equal(await sum(three), mine);
    assert.match(await text(three, 'inst-download'), new RegExp(`-${mine.slice(0, 8)}\\.bin`));
    await choose(three, 'again.bin', 'own', /is complete/);

    // What the page of 0.1.0 had kept, in the middle of an install.
    await three.evaluate(`new Promise((ok, bad) => {
      const r = indexedDB.open('orpheus-install', 1);
      r.onsuccess = () => {
        const t = r.result.transaction('kv', 'readwrite');
        const s = t.objectStore('kv');
        const all = s.getAll(IDBKeyRange.bound('kept:', 'kept:z'));
        all.onsuccess = () => {
          s.clear();
          s.put(all.result.find((x) => x.sha.startsWith('${mine}')), 'backup');
          s.put({ flow: 'first', date: 1 }, 'job');
        };
        t.oncomplete = () => { r.result.close(); ok(); };
        t.onerror = () => bad(t.error);
      };
    })`);
    const old = await again();
    assert.equal(await sum(old), mine);
    assert.ok((await text(old, 'inst-kept-list')).includes(mine));
    await tick(old, 'first');
    await press(old, 'inst-resume-go', /^Installed/);
    console.log('installer page (Chromium): backups kept: another player\'s file, an interrupted install, two players, the store of 0.1.0 ok');
  } finally {
    b.close();
  }
}

// The page as visitors get it, without a player: what it says and offers
// with the site's release files, or without any.
async function releasePage(server) {
  const file = join(site, 'release/manifest.json');
  const release = existsSync(file) ? JSON.parse(readFileSync(file)) : null;
  const b = await browser(`http://127.0.0.1:${server.address().port}/install.html?hil`, false, mkdtempSync(join(tmpdir(), 'orpheus-install-')));
  try {
    const text = await b.evaluate("document.getElementById('inst-release').textContent");
    if (release) assert.ok(text.includes(release.version), text);
    else assert.match(text, /No release is published here yet/);
    const tools = await b.evaluate("[...document.querySelectorAll('#inst-tools a')].map((a) => a.download)");
    assert.deepEqual(tools, Object.keys(release?.files || {}).filter((n) => n.startsWith('orpheus-recovery-')));
    const on = await b.evaluate("[...document.querySelectorAll('#install section button')].filter((b) => !b.disabled).map((b) => b.id)");
    assert.deepEqual(on, [], 'nothing to press without a player');
    console.log(`installer page (Chromium, ${release ? `release ${release.version}` : 'no release'}): ok`);
  } finally {
    b.close();
  }
}

// The page's own steps on a simulated player with its original firmware, as
// a visitor takes them: nothing can be written before the saved backup file
// was read again and the step confirmed; an install that breaks off goes on
// with Continue, in the same page and after a reload; the restore gives the
// first chip back; a second tab is turned away.
async function stockPage(server) {
  const url = `http://127.0.0.1:${server.address().port}/install.html?demo=stock&hil`;
  const b = await browser(url, false, mkdtempSync(join(tmpdir(), 'orpheus-install-')));
  const steps = (b) => {
    const status = () => b.evaluate("document.getElementById('inst-status').textContent");
    return {
      status,
      disabled: (id) => b.evaluate(`document.getElementById('${id}').disabled`),
      hidden: (id) => b.evaluate(`document.getElementById('${id}').hidden`),
      tick: (id) => b.evaluate(`document.getElementById('${id}').checked = true`),
      chip: () => b.evaluate('orpheusInstall.sha(orpheusInstall.mock.chip().subarray(0, 0x7e0000))'),
      // Press a button and wait for the text the step ends with.
      press: async (id, want) => {
        assert.ok(!(await b.evaluate(`document.getElementById('${id}').disabled`)), `${id} is off`);
        await b.evaluate(`document.getElementById('${id}').click()`);
        const t0 = Date.now();
        while (!want.test(await status())) {
          if (Date.now() - t0 > 60000) throw new Error(`${id}: ${await status()}`);
          await new Promise((r) => setTimeout(r, 100));
        }
      },
      // Choose the downloaded file, `damage`d or not.
      choose: (damage) => b.evaluate(`(async () => {
        const a = document.querySelector('#inst-download a');
        const d = new Uint8Array(await (await fetch(a.href)).arrayBuffer());
        if (${damage}) d[0x300000] ^= 1;
        const t = new DataTransfer();
        t.items.add(new File([d], a.download));
        const i = document.getElementById('inst-backup-file');
        i.files = t.files;
        i.dispatchEvent(new Event('change'));
        await new Promise((r) => setTimeout(r, 1500));
      })()`),
    };
  };
  const p = steps(b);
  try {
    assert.equal(await b.evaluate('orpheusInstall.connect()'), 'adfu');
    const original = await p.chip();
    assert.ok((await p.disabled('inst-first')) && (await p.disabled('inst-update')), 'no install without a backup');
    await p.press('inst-reinstall', /not installed.*First install/);

    // Two tabs: while one works the other does not start.
    const q = await b.another(url);
    const second = steps(q);
    await b.evaluate("document.getElementById('inst-backup').click()");
    await second.press('inst-slots-read', /another tab/);
    const t0 = Date.now();
    while (!/identical \(stock\)/.test(await p.status())) {
      if (Date.now() - t0 > 60000) throw new Error(await p.status());
      await new Promise((r) => setTimeout(r, 100));
    }
    await second.press('inst-slots-read', /Slots read/);
    // Regression (REL-1, 2026-12-30): every step switched this button on
    // again, whatever the slots held.
    assert.ok(await second.disabled('inst-switch'), 'no other firmware to start');

    assert.ok((await p.disabled('inst-first')) && (await p.disabled('inst-restore')), 'not before the file was read again');
    await p.choose(true);
    assert.match(await p.status(), /damaged/);
    assert.ok(await p.disabled('inst-first'), 'a damaged file does not count');
    await p.choose(false);
    assert.match(await p.status(), /is complete/);
    await p.press('inst-first', /not confirmed/);
    await p.press('inst-restore', /not confirmed/);
    assert.equal(await p.chip(), original, 'nothing written so far');

    // The cable comes out in the middle.
    await p.tick('inst-confirm-first');
    assert.ok(await p.hidden('inst-resume'));
    for (let cut = 200; (await p.chip()) === original; cut += 200) {
      await b.evaluate(`document.getElementById('inst-status').textContent = ''; orpheusInstall.mock.failCall(${cut})`);
      await p.press('inst-first', /failed.*Continue/);
    }
    for (let i = 0; i < 50 && (await p.hidden('inst-resume')); i++) await new Promise((r) => setTimeout(r, 100));
    assert.ok(!(await p.hidden('inst-resume')), 'Continue is offered at once');
    // The browser is opened again: backup and job are still there.
    const later = steps(await b.another(url));
    assert.ok(!(await later.hidden('inst-resume')));
    await later.press('inst-resume-go', /not confirmed/);
    await b.evaluate('orpheusInstall.mock.failCall(0)');
    await p.press('inst-resume-go', /^Installed/);
    assert.ok(await p.hidden('inst-resume'));
    const png = join(ROOT, 'target/orpheus/install-demo-stock.png');
    await b.shot(png);

    // And back.
    await b.evaluate('orpheusInstall.mock.toRecovery(); orpheusInstall.connect()');
    await p.tick('inst-confirm-restore');
    await p.press('inst-restore', /^Restored/);
    assert.equal(await p.chip(), original, 'the first chip, byte for byte');
    assert.equal(await b.evaluate('orpheusInstall.mock.violations()'), 0);
    console.log(`installer page (demo from the original firmware, Chromium): backup, two tabs, interrupted first install, Continue, restore ok; screenshot ${png}`);
  } finally {
    b.close();
  }
}

async function device() {
  const extra = {};
  const ofw = opt('ofw', null);
  if (ofw) extra['/hil/update.ofw'] = readFileSync(ofw);
  const server = await serve(extra);
  const profile = join(ROOT, 'target/orpheus/install-hil-profile');
  mkdirSync(profile, { recursive: true });
  const b = await browser(`http://127.0.0.1:${server.address().port}/install.html?hil`, true, profile);
  try {
    let mode = await b.evaluate('orpheusInstall.connect()');
    if (mode === 'none') {
      console.log('No granted player: in the Chromium window press "Choose the player" and pick the YM03 (once per profile).');
      const t0 = Date.now();
      while (mode === 'none' && Date.now() - t0 < 120000) {
        await new Promise((r) => setTimeout(r, 1000));
        mode = await b.evaluate("document.getElementById('install').dataset.mode");
      }
    }
    console.log(`player: ${mode}`);
    if (mode === 'orpheus') {
      console.log('INFO', JSON.stringify(await b.evaluate('orpheusInstall.info()')));
      if (ofw) {
        console.log(`updating with ${ofw} …`);
        console.log(`  ${await b.evaluate("orpheusInstall.update('hil/update.ofw')")} is running`);
        console.log('INFO', JSON.stringify(await b.evaluate('orpheusInstall.info()')));
      }
    } else if (mode === 'adfu' && has('backup')) {
      console.log(`backup SHA-256 ${await b.evaluate('orpheusInstall.backup()')} (also in the Downloads folder of the profile)`);
    } else if (mode !== 'adfu' && mode !== 'orpheus') {
      throw new Error('no player');
    }
  } finally {
    b.close();
    server.close();
  }
}

try {
  if (has('device')) await device();
  else if (has('page')) await page();
  else await suite();
  process.exit(0);
} catch (e) {
  console.error(`FAILED: ${e.stack || e}`);
  process.exit(1);
}
