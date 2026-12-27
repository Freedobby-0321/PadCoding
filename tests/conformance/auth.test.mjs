import assert from 'node:assert/strict';
import test from 'node:test';
import { CF, TOKEN, TOTP_SECRET, lanIp, sha256, startServer, totp, until, wrongCode } from './helpers.mjs';

const totpFile = { secret: TOTP_SECRET, lastCounter: -1, used: false, createdAt: 1 };
const withTotp = { files: { 'totp.json': totpFile } };
const DAY = 86400_000;

test('internet login needs the authenticator code, once per code', async (t) => {
  const s = await startServer(t, withTotp);
  const page = await s.req('GET', '/', { headers: CF });
  assert.match(page.text, /name="otp"/);
  const ask = await s.req('GET', `/?token=${TOKEN}`, { headers: CF });
  assert.equal(ask.status, 200);
  assert.match(ask.text, new RegExp(`type="hidden" name="token" value="${TOKEN}"`));
  assert.equal(ask.headers['set-cookie'], undefined);
  assert.equal((await s.form({ token: TOKEN, otp: wrongCode() }, { headers: CF })).status, 401);
  const code = totp();
  const ok = await s.form({ token: TOKEN, otp: `${code.slice(0, 3)} ${code.slice(3)}` }, { headers: { ...CF, 'cf-visitor': '{"scheme":"https"}' } });
  assert.equal(ok.status, 303);
  assert.match(ok.headers['set-cookie'][0], /Max-Age=1209600; Secure$/);
  const replay = await s.form({ token: TOKEN, otp: code }, { headers: CF });
  assert.equal(replay.status, 401);
  assert.match(replay.text, /방금 쓴 코드/);
  const saved = JSON.parse(s.read('totp.json'));
  assert.equal(saved.used, true);
  assert.equal(saved.secret, TOTP_SECRET);
  assert.ok(saved.lastCounter > 1e6);

  const inet = s.cookieOf(ok);
  const info = await s.req('GET', '/api/info', { headers: { ...CF, cookie: inet } });
  assert.equal(info.json.external, true);
  const [d] = (await s.req('GET', '/api/devices', { headers: { cookie: inet } })).json;
  assert.equal(d.mfa, true);
});

test('a home login does not work from the internet, and survives being refused', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  for (const h of [CF, { 'x-forwarded-for': '1.2.3.4' }, { 'x-real-ip': '1.2.3.4' }, { via: '1.1 proxy' }, { forwarded: 'for=1.2.3.4' }, { 'cf-ray': 'x' }]) {
    const r = await s.req('GET', '/api/info', { headers: { ...h, cookie } });
    assert.equal(r.status, 401, JSON.stringify(h));
    assert.equal(r.headers['set-cookie'], undefined);
  }
  assert.equal((await s.req('GET', '/api/info', { headers: { cookie } })).status, 200);
});

test('ten wrong tokens block that address only; signed-in devices go on', async (t) => {
  const s = await startServer(t, withTotp);
  const cookie = await s.login();
  for (let i = 0; i < 10; i++) assert.equal((await s.form({ token: 'wrong' })).status, 401);
  assert.equal((await s.req('GET', `/?token=${TOKEN}`)).status, 429);
  assert.equal((await s.req('GET', '/')).status, 429);
  assert.equal((await s.req('GET', '/api/info', { headers: { cookie } })).status, 200);
  assert.equal((await s.req('GET', '/', { headers: CF })).status, 401); // someone else
  assert.match(s.read('audit.log'), /blocked 127\.0\.0\.1 token/);
});

test('IPv6 clients are counted per /64', async (t) => {
  const s = await startServer(t);
  const from = (ip) => ({ headers: { 'cf-connecting-ip': ip } });
  for (let i = 0; i < 10; i++) await s.form({ token: 'wrong' }, from(`2001:db8:1:2::${i + 1}`));
  assert.equal((await s.req('GET', '/', from('2001:db8:1:2:ffff::9'))).status, 429);
  assert.equal((await s.req('GET', '/', from('2001:db8:1:3::1'))).status, 401);
});

test('twenty wrong codes overall lock internet logins', async (t) => {
  const s = await startServer(t, withTotp);
  const from = (i) => ({ headers: { 'cf-connecting-ip': `198.51.100.${i}` } });
  for (let i = 0; i < 20; i++) assert.equal((await s.form({ token: TOKEN, otp: wrongCode() }, from(i))).status, 401);
  const r = await s.form({ token: TOKEN, otp: totp() }, from(99));
  assert.equal(r.status, 429);
  assert.match(r.text, /인증 코드가 너무 많이 틀려/);
  assert.equal((await s.req('GET', `/?token=${TOKEN}`)).status, 303); // home is not affected
});

test('with the tunnel off, a made-up address does not dodge the lockout', { skip: !lanIp && 'no LAN address' }, async (t) => {
  const s = await startServer(t, { host: '0.0.0.0' });
  // Tunnel off: the made-up address is not believed at all, so ten are enough.
  for (let i = 0; i < 10; i++) await s.form({ token: 'wrong' }, { address: lanIp, headers: { 'cf-connecting-ip': `198.51.100.${i}` } });
  assert.equal((await s.req('GET', '/', { address: lanIp, headers: { 'cf-connecting-ip': '198.51.100.77' } })).status, 429);
  assert.equal((await s.req('GET', '/')).status, 401);
});

test('state files written by the Node server are used as they are', async (t) => {
  const now = Date.now();
  const dev = (id, secret, o) => ({ id, hash: sha256(secret), name: 'Android PadCoding 앱', createdAt: now - 80 * DAY, lastSeen: now - DAY, lastIp: '192.168.0.9', mfa: false, ...o });
  const s = await startServer(t, {
    env: { PADCODING_TOKEN: '' },
    files: { token: 'a-token-from-before-123\n', 'devices.json': [dev('aaaaaaaaaaaaaaaa', 's1'), dev('bbbbbbbbbbbbbbbb', 's2', { lastSeen: now - 91 * DAY }), dev('cccccccccccccccc', 's3', { lastSeen: now - 15 * DAY, mfa: true })] },
  });
  const as = (v) => s.req('GET', '/api/devices', { headers: { cookie: `pc_sid_${s.port}=${v}` } });
  const ok = await as('aaaaaaaaaaaaaaaa.s1');
  assert.equal(ok.status, 200);
  assert.match(ok.headers['set-cookie'][0], /^pc_sid_\d+=aaaaaaaaaaaaaaaa\.s1; .*Max-Age=7776000/); // renewed about once a day
  assert.equal((await as('aaaaaaaaaaaaaaaa.s1')).headers['set-cookie'], undefined);
  assert.equal((await as('aaaaaaaaaaaaaaaa.nope')).status, 401);
  assert.equal((await as('bbbbbbbbbbbbbbbb.s2')).status, 401); // 90 days at home
  assert.equal((await as('cccccccccccccccc.s3')).status, 401); // 14 days on the internet
  const d = JSON.parse(s.read('devices.json')).find((x) => x.id[0] === 'a');
  assert.equal(d.lastIp, '127.0.0.1');
  assert.ok(d.lastSeen >= now);
  assert.equal(d.createdAt, now - 80 * DAY);
  assert.equal((await s.req('GET', '/?token=a-token-from-before-123')).status, 303);
});

test('damaged state files are set aside', async (t) => {
  const s = await startServer(t, { files: { 'devices.json': '{"half', 'totp.json': '{"secret":5}' } });
  assert.equal(s.read('devices.json.bad'), '{"half');
  assert.equal(s.read('totp.json.bad'), '{"secret":5}');
  await s.login();
  assert.equal(JSON.parse(s.read('devices.json')).length, 1);
  await until(() => /devices\.json 파일이 손상/.test(s.out));
});

test('a token is made on the first start; a short one is refused', async (t) => {
  const s = await startServer(t, { env: { PADCODING_TOKEN: '' } });
  assert.match(s.read('token'), /^[\w-]{24}\n$/);
  await assert.rejects(startServer(t, { env: { PADCODING_TOKEN: 'short' } }), /16자 이상/);
});
