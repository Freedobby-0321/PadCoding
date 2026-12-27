// The terminal on a real Windows console (ConPTY). The other files need a Unix shell; this one needs Windows.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import test from 'node:test';
import { sleep, startServer, until } from './helpers.mjs';

const skip = process.platform !== 'win32' && 'Windows only';
const env = { PADCODING_SHELL: '' }; // powershell.exe
// eslint-disable-next-line no-control-regex
const plain = (s) => s.replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, '').replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, '');
const running = (pid) => execFileSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8' }).includes(`"${pid}"`);

test('PowerShell: starts unseen, input, Korean, size, replay, exit code', { skip, timeout: 90000 }, async (t) => {
  const s = await startServer(t, { env });
  const cookie = await s.login();
  const { id } = await s.create(cookie, { cols: 90, rows: 25 });
  await sleep(6000); // nobody is watching: the console must not wait for a screen to answer its cursor question
  const w = await s.ws(id, { cookie });
  await w.has(/PS .*>/, 20000);
  assert.ok(!w.out.includes('\x1b[6n'), 'the replay asks nothing');
  w.type('"A" + "B:" + $Host.UI.RawUI.WindowSize.Width + "x" + $Host.UI.RawUI.WindowSize.Height\r');
  await w.has('AB:90x25', 15000);
  w.tx({ t: 'r', c: 77, r: 22 });
  await sleep(500);
  w.type('"C" + "D:" + $Host.UI.RawUI.WindowSize.Width + "x" + $Host.UI.RawUI.WindowSize.Height\r');
  await w.has('CD:77x22', 15000);
  w.type('"가나" + "다라"; "mark" + "er"; "PID=" + $PID + "="\r');
  await w.has('가나다라', 15000);
  await until(() => /PID=\d+=/.test(plain(w.out)), 15000);
  assert.ok(!w.out.includes('\ufffd'));
  await sleep(500);
  const v = await s.ws(id, { cookie });
  await until(() => v.first);
  assert.ok(v.first.includes('marker'));
  w.type('exit 7\r');
  await until(() => w.code !== undefined && v.code !== undefined, 15000, 'the exit message');
  assert.equal(w.code, 7);
});

test('PowerShell: ending a session ends what runs in it', { skip, timeout: 60000 }, async (t) => {
  const s = await startServer(t, { env });
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const w = await s.ws(id, { cookie });
  await w.has(/PS .*>/, 20000);
  w.type('"PID=" + $PID + "="; ping -t 127.0.0.1\r');
  await w.has(/PID=\d+=/, 15000);
  await w.has('127.0.0.1:', 15000);
  const pid = Number(plain(w.out).match(/PID=(\d+)=/)[1]);
  const kids = execFileSync('powershell', ['-NoProfile', '-Command', `(Get-CimInstance Win32_Process -Filter 'ParentProcessId=${pid} AND Name="PING.EXE"').ProcessId`], { encoding: 'utf8' }).trim().split(/\s+/).map(Number);
  assert.ok(kids[0] > 0);
  assert.equal((await s.req('DELETE', `/api/sessions/${id}`, { headers: { cookie } })).status, 200);
  await until(() => w.closed);
  assert.equal(w.closed.code, 4000);
  await until(() => !running(pid) && !running(kids[0]), 15000, 'the programs to end');
});

test('Claude Code draws its first screen', { skip: skip || (!process.env.TEST_CLAUDE && 'set TEST_CLAUDE=1 (needs claude on PATH)'), timeout: 90000 }, async (t) => {
  const s = await startServer(t, { env });
  const cookie = await s.login();
  const { id } = await s.create(cookie, { kind: 'claude', cols: 100, rows: 40 });
  const w = await s.ws(id, { cookie });
  await until(() => /Claude\s*Code|Let's\s*get\s*started/i.test(plain(w.out)), 60000, `Claude Code in ${JSON.stringify(w.out.slice(-1500))}`)
    .catch((e) => { throw new Error(`${e.message}\n${JSON.stringify(plain(w.out).slice(-1500))}`); });
  const before = w.out.length;
  w.type('\x1b[B'); // it reacts to a key
  await until(() => w.out.length > before, 15000, 'a reaction to a key');
  await sleep(1000);
  console.log(plain(w.out).slice(0, 1500));
});
