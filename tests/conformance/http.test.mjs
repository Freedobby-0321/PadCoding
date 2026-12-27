import assert from 'node:assert/strict';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { CF, TOKEN, sleep, startServer } from './helpers.mjs';

test('login page, pairing link, cookie and security headers', async (t) => {
  const s = await startServer(t);
  const page = await s.req('GET', '/');
  assert.equal(page.status, 401);
  assert.match(page.headers['content-type'], /^text\/html/);
  assert.match(page.text, /name="token"/);
  assert.doesNotMatch(page.text, /name="otp"/);
  assert.equal(page.headers['cache-control'], 'no-store');
  assert.equal(page.headers['x-frame-options'], 'DENY');
  assert.equal(page.headers['referrer-policy'], 'no-referrer');
  assert.equal(page.headers['x-content-type-options'], 'nosniff');
  assert.match(page.headers['content-security-policy'], /default-src 'self'; script-src 'self'; .*frame-ancestors 'none'/);

  const ok = await s.req('GET', `/?token=${TOKEN}`);
  assert.equal(ok.status, 303);
  assert.equal(ok.headers.location, '/');
  assert.match(ok.headers['set-cookie'][0], new RegExp(`^pc_sid_${s.port}=[0-9a-f]{16}\\.[\\w-]{43}; Path=/; HttpOnly; SameSite=Strict; Max-Age=7776000$`));
  const cookie = s.cookieOf(ok);
  const home = await s.req('GET', '/', { headers: { cookie } });
  assert.equal(home.status, 200);
  assert.match(home.text, /app\.js/);
  // already signed in: the pairing link only redirects, no second device
  const again = await s.req('GET', `/?token=${TOKEN}`, { headers: { cookie } });
  assert.equal(again.status, 303);
  assert.equal(JSON.parse(s.read('devices.json')).length, 1);

  assert.equal((await s.form({ token: TOKEN })).status, 303);
  const bad = await s.form({ token: '<b>"' });
  assert.equal(bad.status, 401);
  assert.match(bad.text, /토큰이 올바르지 않습니다/);
});

test('static files need a login; fonts may be cached', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  for (const [url, type] of [['/app.js', 'text/javascript'], ['/style.css', 'text/css'], ['/vendor/xterm.js', 'text/javascript'], ['/vendor/xterm.css', 'text/css'],
    ['/vendor/addon-fit.js', 'text/javascript'], ['/vendor/addon-web-links.js', 'text/javascript'], ['/vendor/d2coding.woff2', 'font/woff2'], ['/vendor/d2coding-bold.woff2', 'font/woff2']]) {
    assert.equal((await s.req('GET', url)).status, 401, url);
    const r = await s.req('GET', url, { headers: { cookie } });
    assert.equal(r.status, 200, url);
    assert.ok(r.headers['content-type'].startsWith(type), url);
    assert.ok(r.buf.length > 500, url);
    assert.equal(r.headers['cache-control'], type === 'font/woff2' ? 'private, max-age=2592000' : 'no-store', url);
  }
  assert.equal((await s.req('GET', '/nope', { headers: { cookie } })).status, 404);
  assert.equal((await s.req('GET', '/../package.json', { headers: { cookie } })).status, 404);
});

test('api: info, folders, validation', async (t) => {
  const s = await startServer(t);
  const none = await s.req('GET', '/api/info');
  assert.equal(none.status, 401);
  assert.ok(none.json.error);
  const cookie = await s.login();
  const get = (u) => s.req('GET', u, { headers: { cookie } });

  const info = (await get('/api/info')).json;
  assert.deepEqual(Object.keys(info).sort(), ['external', 'home', 'hostname', 'now', 'platform']);
  assert.equal(info.hostname, os.hostname());
  assert.equal(info.platform, process.platform);
  assert.equal(info.external, false);
  assert.ok(Math.abs(info.now - Date.now()) < 5000);

  const root = path.join(s.dir, '작업 폴더');
  for (const d of ['beta', 'Alpha', '.hidden', '가나', '10']) fs.mkdirSync(path.join(root, d), { recursive: true });
  fs.writeFileSync(path.join(root, 'file.txt'), '');
  fs.symlinkSync(path.join(root, 'beta'), path.join(root, 'link'));
  fs.symlinkSync(path.join(root, 'file.txt'), path.join(root, 'filelink'));
  fs.symlinkSync(path.join(root, 'gone'), path.join(root, 'broken'));
  const d = (await get(`/api/dirs?path=${encodeURIComponent(root)}`)).json;
  assert.equal(d.path, root);
  assert.equal(d.parent, s.dir);
  assert.equal(d.sep, '/');
  assert.deepEqual(d.roots, ['/']);
  assert.equal(d.home, os.homedir());
  assert.deepEqual(d.dirs.filter((n) => n !== '가나'), ['10', 'Alpha', 'beta', 'link', '.hidden']);
  assert.ok(d.dirs.includes('가나'));
  assert.equal((await get('/api/dirs?path=/')).json.parent, null);
  assert.equal((await get('/api/dirs')).json.path, os.homedir());
  assert.equal((await get(`/api/dirs?path=${encodeURIComponent(root + '/beta/../Alpha/')}`)).json.path, path.join(root, 'Alpha'));
  const missing = await get('/api/dirs?path=/does/not/exist');
  assert.equal(missing.status, 400);
  assert.ok(missing.json.error);

  const post = (body, type = 'application/json') => s.req('POST', '/api/sessions', { headers: { cookie, 'content-type': type }, body });
  assert.equal((await post('{}', 'text/plain')).status, 415);
  for (const b of ['[]', '1', 'null', '{bad', '{"kind":"rm"}', '{"cwd":"/does/not/exist"}', `{"cwd":"${root}/file.txt"}`, '{"cwd":5}']) assert.equal((await post(b)).status, 400, b);
  assert.deepEqual((await get('/api/sessions')).json, []);
  assert.equal((await s.req('DELETE', '/api/sessions/abc', { headers: { cookie } })).status, 404);
});

test('an oversized body is answered with 413, not a reset', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const big = await s.req('POST', '/api/sessions', { headers: { cookie, 'content-type': 'application/json' }, body: Buffer.alloc(1_000_000, 97) });
  assert.equal(big.status, 413);
  assert.equal((await s.form({ token: 'x'.repeat(500_000) })).status, 413);
  assert.equal((await s.req('GET', '/api/info', { headers: { cookie } })).status, 200);
});

test('requests from other sites are refused', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const logout = (headers) => s.req('POST', '/api/logout', { headers: { cookie, ...headers } });
  assert.equal((await logout({ 'sec-fetch-site': 'cross-site' })).status, 403);
  assert.equal((await logout({ 'sec-fetch-site': 'same-site' })).status, 403);
  assert.equal((await logout({ origin: 'https://evil.example' })).status, 403);
  assert.equal((await logout({ origin: 'null' })).status, 403);
  assert.equal((await logout({ origin: `http://127.0.0.1:${s.port + 1}` })).status, 403);
  assert.equal((await s.form({ token: TOKEN }, { headers: { origin: 'null' } })).status, 303); // the login form under no-referrer
  assert.equal((await s.req('GET', '/api/info', { headers: { cookie, origin: 'https://evil.example' } })).status, 200); // reading is stopped by the browser
  assert.equal((await logout({ origin: 'https://pad.example', 'x-forwarded-host': 'pad.example' })).status, 401); // same origin, but internet without 2FA
  assert.equal((await logout({ origin: `http://127.0.0.1:${s.port}` })).status, 200);
});

test('devices: list, revoke, logout', async (t) => {
  const s = await startServer(t);
  const a = await s.login({ headers: { 'user-agent': 'Mozilla/5.0 (Linux; Android 14; wv) Chrome/120 PadCodingApp' } });
  const b = await s.login({ headers: { 'user-agent': 'Mozilla/5.0 (Windows NT 10.0) Chrome/120 Safari/537 Edg/120' } });
  const list = (await s.req('GET', '/api/devices', { headers: { cookie: a } })).json;
  assert.deepEqual(list.map((d) => [d.name, d.current, d.mfa]), [['Android PadCoding 앱', true, false], ['Windows Edge', false, false]]);
  assert.ok(list.every((d) => !('hash' in d) && d.lastIp === '127.0.0.1' && d.createdAt && d.lastSeen));
  assert.equal((await s.req('DELETE', `/api/devices/${list[1].id}`, { headers: { cookie: a } })).status, 200);
  assert.equal((await s.req('DELETE', `/api/devices/${list[1].id}`, { headers: { cookie: a } })).status, 404);
  const dead = await s.req('GET', '/api/info', { headers: { cookie: b } });
  assert.equal(dead.status, 401);
  assert.ok(dead.headers['set-cookie'].some((c) => c.startsWith(`pc_sid_${s.port}=;`) && c.includes('Max-Age=0')));
  const out = await s.req('POST', '/api/logout', { headers: { cookie: a } });
  assert.equal(out.status, 200);
  assert.ok(out.headers['set-cookie'].some((c) => c.includes('Max-Age=0')));
  assert.equal((await s.req('GET', '/api/info', { headers: { cookie: a } })).status, 401);
  const log = s.read('audit.log');
  assert.match(log, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z login Android PadCoding 앱 127\.0\.0\.1$/m);
  assert.match(log, /revoked [0-9a-f]{16}/);
  assert.ok(!log.includes(TOKEN));
});

test('token header is off by default, home network only when on', async (t) => {
  const h = { 'x-padcoding-token': TOKEN };
  const off = await startServer(t);
  const r = await off.req('GET', '/api/info', { headers: h });
  assert.equal(r.status, 401);
  assert.match(r.json.error, /PADCODING_ALLOW_HEADER_TOKEN/);
  const on = await startServer(t, { env: { PADCODING_ALLOW_HEADER_TOKEN: '1' } });
  assert.equal((await on.req('GET', '/api/info', { headers: h })).status, 200);
  assert.equal((await on.req('GET', '/api/info', { headers: { ...h, ...CF } })).status, 401);
  assert.equal((await on.req('GET', '/api/info', { headers: { 'x-padcoding-token': 'wrong' } })).status, 401);
  assert.deepEqual((await on.req('GET', '/api/devices', { headers: h })).json, []);
});

test('garbage on the socket gets a 400 and the server lives on', async (t) => {
  const s = await startServer(t);
  const answer = await new Promise((resolve) => {
    let out = '';
    const c = net.connect(s.port, '127.0.0.1', () => c.write('NOT HTTP AT ALL\r\n\r\n'));
    c.on('data', (d) => (out += d)).on('close', () => resolve(out)).on('error', () => {});
  });
  assert.match(answer, /^HTTP\/1\.[01] 400/);
  await sleep(50);
  assert.equal((await s.req('GET', '/')).status, 401);
});
