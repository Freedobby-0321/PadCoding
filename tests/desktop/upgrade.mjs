// node upgrade.mjs <old installer> <new installer>
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { chromium } from 'playwright-core';
import WebSocket from 'ws';

/** What the PC looks like when something fails: a picture, the processes, and the app's own error log. */
process.on('uncaughtException', (e) => {
  console.error(e);
  const ps = (cmd) => console.log(spawnSync('powershell', ['-NoProfile', '-Command', cmd], { encoding: 'utf8', timeout: 30000 }).stdout);
  ps("Get-Process | Where-Object { $_.MainWindowTitle } | Format-Table Id, ProcessName, MainWindowTitle -AutoSize");
  ps("Get-CimInstance Win32_Process | Where-Object { $_.Name -match 'PadCoding|webview2' } | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }");
  ps(`Add-Type -AssemblyName System.Windows.Forms, System.Drawing; $b = [Windows.Forms.SystemInformation]::VirtualScreen; $i = New-Object Drawing.Bitmap $b.Width, $b.Height; [Drawing.Graphics]::FromImage($i).CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size); $i.Save('${path.resolve('failure.png').replaceAll('\\', '/')}')`);
  try { console.log(fs.readFileSync(path.join(CONF, 'error.log'), 'utf8')); } catch {}
  process.exit(1);
});

const [oldSetup, newSetup] = process.argv.slice(2);
const LOCAL = process.env.LOCALAPPDATA;
const OLD = path.join(LOCAL, 'Programs', 'PadCoding', 'PadCoding.exe');
const NEW = path.join(LOCAL, 'PadCoding', 'PadCoding.exe');
const CONF = path.join(os.homedir(), '.padcoding');
const BASE = 'http://127.0.0.1:7681';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, what, ms = 30000) {
  const end = Date.now() + ms;
  for (;;) {
    let v;
    try { v = await fn(); } catch (e) { v = null; if (Date.now() > end) throw new Error(`${what}: ${e.message}`); }
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await sleep(200);
  }
}
const step = (s) => console.log(`== ${s}`);
const run = (exe, args = []) => spawn(exe, args, { detached: true, stdio: 'ignore' }).unref();
const get = (url, headers = {}) => fetch(BASE + url, { headers, redirect: 'manual' });
const startup = (name) => spawnSync('reg', ['query', 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run', '/v', name], { encoding: 'utf8' }).stdout.trim();
const processes = (name) => execFileSync('tasklist', ['/FI', `IMAGENAME eq ${name}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8' }).split('\n').filter((l) => l.startsWith(`"${name}"`)).length;
const settings = () => JSON.parse(fs.readFileSync(path.join(CONF, 'desktop.json'), 'utf8'));

step('the old version, installed, running, with a signed-in device');
execFileSync(oldSetup, ['/S']);
assert.ok(fs.existsSync(OLD));
run(OLD, ['--hidden']);
await until(async () => (await get('/')).status === 401, 'the old server');
const token = fs.readFileSync(path.join(CONF, 'token'), 'utf8').trim();
const login = await get(`/?token=${token}`);
assert.equal(login.status, 303);
const cookie = login.headers.get('set-cookie').split(';')[0];
assert.match(startup('com.padcoding.desktop'), /--hidden/, 'the name the Electron version registers under');

step('installing the new version over it');
const r = spawnSync(newSetup, ['/S'], { timeout: 180000 });
assert.equal(r.status, 0);
await until(() => fs.existsSync(NEW), 'the new program');
assert.ok(!fs.existsSync(OLD), 'the old program is gone');
assert.equal(settings().publicUrl, 'https://pad.example.com');
await until(async () => { try { await get('/'); return false; } catch { return true; } }, 'the old server to end');

step('first start of the new version');
// How this script looks into the window. CI runs as administrator, where WebView2 listens to this policy only, not to
// its environment variable.
execFileSync('reg', ['add', 'HKLM\\SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2\\AdditionalBrowserArguments', '/v', 'PadCoding.exe', '/d', '--remote-debugging-port=9333', '/f']);
run(NEW, ['--hidden']);
await until(async () => (await get('/')).status === 401, 'the new server');
assert.equal((await get('/api/info', { cookie })).status, 200, 'the device is still signed in');
assert.equal(startup('com.padcoding.desktop'), '');
assert.match(startup('PadCoding'), /AppData\\Local\\PadCoding\\PadCoding\.exe" --hidden/i);
await sleep(1000);
assert.equal(processes('msedgewebview2.exe'), 0, 'no window when started hidden');

step('a terminal in it');
const made = await fetch(`${BASE}/api/sessions`, { method: 'POST', headers: { cookie, 'content-type': 'application/json' }, body: '{"kind":"shell"}' });
assert.equal(made.status, 200);
const { id } = await made.json();
let out = '';
let code;
const ws = new WebSocket(`ws://127.0.0.1:7681/ws?session=${id}`, { headers: { cookie } });
ws.on('message', (m) => { m = JSON.parse(m); if (m.t === 'o') out += m.d; else code = m.code; });
await until(() => /PS .*>/.test(out), 'the PowerShell prompt');
ws.send(JSON.stringify({ t: 'i', d: '"가나" + "다라"\r' }));
await until(() => out.includes('가나다라'), 'the answer');

step('the window: opened by starting it again');
run(NEW);
const browser = await until(() => chromium.connectOverCDP('http://127.0.0.1:9333'), 'the window');
const page = await until(() => browser.contexts()[0]?.pages()[0], 'the page');
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
await page.waitForFunction(() => document.querySelector('#status').textContent.includes('세션 1개'));
await page.click('#show-token');
assert.equal(await page.textContent('#token'), token);
assert.ok(await page.evaluate(() => [...document.images].every((i) => i.naturalWidth > 0)), 'every image is drawn');
await page.screenshot({ path: 'window-connect.png' });
await page.click('nav [data-tab="internet"]');
assert.equal(await page.isVisible('#token-lost'), false, 'the tunnel token of the Electron version can be read');
assert.match(await page.getAttribute('#named-token', 'placeholder'), /저장됨/);
assert.equal(await page.inputValue('#public-url'), 'https://pad.example.com');
await page.screenshot({ path: 'window-internet.png' });
// input type=checkbox may be drawn as a switch: set it the way a click does
const toggle = (sel) => page.evaluate((s) => document.querySelector(s).click(), sel);
await page.click('nav [data-tab="settings"]');
await toggle('#prevent-sleep');
await until(() => settings().preventSleep === false, 'the setting to be saved');
await toggle('#auto-start');
await until(() => startup('PadCoding') === '', 'the startup entry to go');
await toggle('#auto-start');
await until(() => startup('PadCoding') !== '', 'the startup entry to come back');
await page.screenshot({ path: 'window-settings.png' });

step('errors, events and limits of the page');
const bad = await page.evaluate(() => window.pad.saveTunnel({ publicUrl: 'http://x' }).then(() => '', (e) => e.message));
assert.match(bad, /https:\/\/호스트 형식/);
await page.evaluate(() => window.pad.saveTunnel({ namedToken: 'new-token', publicUrl: 'https://two.example.com' }));
await page.waitForFunction(() => document.querySelector('#public-url').value === 'https://two.example.com'); // the "changed" event
assert.ok(settings().namedTokenDpapi && settings().namedTokenEnc, 'the old version could still read its own');
assert.ok(!JSON.stringify(settings()).includes('new-token'));
const denied = await page.evaluate(() => window.__TAURI_INTERNALS__.invoke('plugin:window|close', { label: 'main' }).then(() => 'allowed', () => 'denied'));
assert.equal(denied, 'denied');
await page.evaluate(() => { location.href = 'https://example.com/'; });
await sleep(1000);
assert.match(page.url(), /tauri\.localhost/);
assert.deepEqual(errors.filter((e) => !/example\.com/.test(e)), []);
const [device] = await page.evaluate(async () => (await window.pad.state()).devices);
await page.evaluate((d) => window.pad.revokeDevice(d), device.id);
await until(() => ws.readyState === WebSocket.CLOSED, 'the revoked terminal to close');
assert.equal(code, undefined);

step('closing the window leaves the server running');
execFileSync('powershell', ['-NoProfile', '-Command', "(Get-Process PadCoding | Where-Object MainWindowHandle -ne 0).CloseMainWindow()"]);
await until(() => processes('msedgewebview2.exe') === 0, 'the window to go');
assert.equal((await get('/')).status, 401);
run(NEW);
await until(() => chromium.connectOverCDP('http://127.0.0.1:9333'), 'the window again');
assert.equal(processes('PadCoding.exe'), 1);

step('memory (MB)');
console.log(execFileSync('powershell', ['-NoProfile', '-Command', "Get-Process PadCoding | ForEach-Object { [math]::Round($_.WorkingSet64/1MB) }"], { encoding: 'utf8' }).trim());
console.log('ALL OK');
process.exit(0);
