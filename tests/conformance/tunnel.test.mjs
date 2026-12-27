import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { CF, TOTP_SECRET, lanIp, script, startServer, until } from './helpers.mjs';

const tmp = (t) => { const d = fs.mkdtempSync(path.join(os.tmpdir(), 'padcoding-cf-')); t.after(() => fs.rmSync(d, { recursive: true, force: true })); return d; };
const used = { 'totp.json': { secret: TOTP_SECRET, lastCounter: 5, used: true, createdAt: 1 } };
const dead = (pid) => { try { return / Z /.test(fs.readFileSync(`/proc/${pid}/stat`, 'utf8')); } catch { return true; } };

test('temporary tunnel: address, files, everything local counts as internet', async (t) => {
  const d = tmp(t);
  const bin = script(d, 'cloudflared', `
echo "$@ T=[$TUNNEL_TOKEN] P=[$PADCODING_TOKEN]" > ${d}/args
echo "2026-01-01T00:00:00Z ERR failed to reach https://api.trycloudflare.com" >&2
printf '2026-01-01T00:00:00Z INF |  https://quick-' >&2; sleep 0.2
echo 'brown-fox.trycloudflare.com  |' >&2
exec sleep 60`);
  const s = await startServer(t, { args: ['--tunnel'], env: { PADCODING_CLOUDFLARED: bin }, files: used });
  await until(() => s.out.includes('https://quick-brown-fox.trycloudflare.com/?token='));
  assert.equal(s.read('public-url'), 'https://quick-brown-fox.trycloudflare.com\n');
  assert.equal(fs.readFileSync(`${d}/args`, 'utf8'), `tunnel --no-autoupdate --url http://127.0.0.1:${s.port} T=[] P=[]\n`);
  assert.match(s.out, /\[터널\] ERR failed to reach/);
  assert.match((await s.req('GET', '/')).text, /name="otp"/); // no header at all, still internet
  const pid = Number(s.read(`tunnel-${s.port}.pid`));
  assert.ok(pid > 0 && !dead(pid));
  await s.stop();
  await until(() => dead(pid));
  assert.equal(s.read(`tunnel-${s.port}.pid`), null);
  assert.equal(s.read('public-url'), null);
});

test('named tunnel: token by environment, own address is same-origin', async (t) => {
  const d = tmp(t);
  const bin = script(d, 'cloudflared', `
echo "$@ T=[$TUNNEL_TOKEN]" > ${d}/args
echo '2026-01-01T00:00:00Z INF Registered tunnel connection connIndex=0' >&2
exec sleep 60`);
  const s = await startServer(t, { env: { PADCODING_CLOUDFLARED: bin, PADCODING_TUNNEL_TOKEN: 'secret-tunnel', PADCODING_PUBLIC_URL: 'https://pad.example.com/' }, files: used });
  await until(() => s.out.includes('https://pad.example.com/?token='));
  assert.equal(fs.readFileSync(`${d}/args`, 'utf8'), 'tunnel --no-autoupdate run T=[secret-tunnel]\n');
  const post = (origin) => s.req('POST', '/api/logout', { headers: { ...CF, origin } });
  assert.equal((await post('https://pad.example.com')).status, 401);
  assert.equal((await post('https://other.example.com')).status, 403);
});

test('a tunnel that ends is reported and tried again', { timeout: 25000 }, async (t) => {
  const d = tmp(t);
  const bin = script(d, 'cloudflared', `echo x >> ${d}/runs; echo 'INF last words' >&2; exit 3`);
  const s = await startServer(t, { args: ['--tunnel'], env: { PADCODING_CLOUDFLARED: bin }, files: used });
  await until(() => /터널이 종료되었습니다 \(코드 3\)/.test(s.out) && s.out.includes('last words'));
  assert.equal(s.read(`tunnel-${s.port}.pid`), null);
  await until(() => fs.readFileSync(`${d}/runs`, 'utf8').length >= 4, 15000, 'the retry');
});

test('missing cloudflared', async (t) => {
  const s = await startServer(t, { args: ['--tunnel'], env: { PADCODING_CLOUDFLARED: '/nope/cloudflared' }, files: used });
  await until(() => s.out.includes('cloudflared를 찾을 수 없습니다'));
  assert.doesNotMatch((await s.req('GET', '/')).text, /name="otp"/); // the tunnel is off
});

test('with the tunnel on, a LAN client inventing addresses is stopped after 100', { skip: !lanIp && 'no LAN address' }, async (t) => {
  const d = tmp(t);
  const bin = script(d, 'cloudflared', 'exec sleep 60');
  const s = await startServer(t, { args: ['--tunnel'], host: '0.0.0.0', env: { PADCODING_CLOUDFLARED: bin }, files: used });
  await until(() => s.read(`tunnel-${s.port}.pid`));
  const from = (i) => ({ address: lanIp, headers: { 'cf-connecting-ip': `198.51.${i >> 8}.${i & 255}` } });
  for (let i = 0; i < 99; i++) await s.form({ token: 'wrong' }, from(i));
  assert.equal((await s.req('GET', '/', from(900))).status, 401);
  await s.form({ token: 'wrong' }, from(99));
  assert.equal((await s.req('GET', '/', from(901))).status, 429);
  assert.equal((await s.req('GET', '/')).status, 401); // the tunnel's own (loopback) connection is never blocked as a whole
});

test('a cloudflared left over from a crash is stopped, anything else is not', async (t) => {
  const d = tmp(t);
  fs.copyFileSync('/bin/sleep', `${d}/cloudflared`);
  fs.chmodSync(`${d}/cloudflared`, 0o755);
  const { spawn } = await import('node:child_process');
  const left = spawn(`${d}/cloudflared`, ['60'], { stdio: 'ignore' });
  const innocent = spawn('sleep', ['60'], { stdio: 'ignore' });
  t.after(() => { left.kill('SIGKILL'); innocent.kill('SIGKILL'); });
  // The pid file's name holds the port, which is only known once the server is started: go through a fixed one.
  const net = await import('node:net');
  const port = await new Promise((r) => { const x = net.createServer().listen(0, () => { const p = x.address().port; x.close(() => r(p)); }); });
  const run = async (pid) => {
    const cfg = tmp(t);
    fs.writeFileSync(`${cfg}/tunnel-${port}.pid`, String(pid));
    const s = await startServer(t, { args: ['--port', String(port)], env: { PADCODING_CONFIG_DIR: cfg }, probePort: port });
    await until(() => !fs.existsSync(`${cfg}/tunnel-${port}.pid`));
    return s;
  };
  const a = await run(left.pid);
  await until(() => dead(left.pid) || left.signalCode);
  await a.stop();
  await run(innocent.pid);
  assert.ok(!dead(innocent.pid) && !innocent.signalCode);
});
