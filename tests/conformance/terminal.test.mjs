import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { CF, TOKEN, lanIp, script, sleep, startServer, until } from './helpers.mjs';

test('a terminal: input, size, Korean, replay, exit', async (t) => {
  const s = await startServer(t, { env: { CLAUDECODE: '1', KEEP_ME: 'yes' } });
  const cookie = await s.login();
  const info = await s.create(cookie, { cols: 90, rows: 25 });
  assert.deepEqual(Object.keys(info).sort(), ['clients', 'createdAt', 'cwd', 'exitCode', 'exited', 'id', 'kind', 'lastActivity', 'name']);
  assert.match(info.id, /^[0-9a-f]{12}$/);
  assert.equal(info.cwd, s.dir);
  const w = await s.ws(info.id, { cookie });
  w.type('stty size; echo "T=$TERM C=$COLORTERM K=$KEEP_ME CC=[$CLAUDECODE] P=[$PADCODING_TOKEN]"; pwd\r');
  await w.has('25 90');
  await w.has('T=xterm-256color C=truecolor K=yes CC=[] P=[]');
  await w.has(new RegExp(`\\n${s.dir}`));
  w.tx({ t: 'r', c: 77, r: 22 });
  w.type('stty size\r');
  await w.has('22 77');
  w.tx({ t: 'r', c: 9999, r: 'x' }); // clamped, not refused
  w.type('stty size\r');
  await w.has('5 500');
  for (const junk of ['{bad', 'null', '5', '{"t":"i"}', '{"t":"zzz"}']) w.tx(junk);
  w.type('for i in $(seq 3000); do echo "가나다라$i마바사🙂"; done; echo END$((1+1))\r');
  await w.has('END2', 10000);
  assert.equal(new Set(w.out.match(/가나다라\d+마바사🙂/g)).size, 3000);
  assert.ok(!w.out.includes('\ufffd'));

  await sleep(300);
  const v = await s.ws(info.id, { cookie });
  await until(() => v.first);
  assert.ok(w.out.endsWith(v.first), 'the replay is the end of what the first screen saw');
  assert.equal((await s.req('GET', '/api/sessions', { headers: { cookie } })).json[0].clients, 2);

  w.type('exit 7\r');
  await until(() => w.code === 7 && v.code === 7);
  const [ended] = (await s.req('GET', '/api/sessions', { headers: { cookie } })).json;
  assert.equal(ended.exited, true);
  assert.equal(ended.exitCode, 7);
  const late = await s.ws(info.id, { cookie });
  await until(() => late.code === 7);
  assert.match(late.first, /END2/);
  assert.equal((await s.req('DELETE', `/api/sessions/${info.id}`, { headers: { cookie } })).status, 200);
  await until(() => w.closed && late.closed);
  assert.equal(w.closed.code, 4000);
  assert.equal(late.closed.code, 4000);
});

test('the replay buffer is limited', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const w = await s.ws(id, { cookie });
  w.type('head -c 1500000 /dev/zero | tr "\\0" x; echo; echo DO""NE\r');
  await w.has('DONE', 10000);
  const v = await s.ws(id, { cookie });
  await until(() => v.first);
  assert.ok(v.first.length > 300_000 && v.first.length <= 700_000, String(v.first.length));
});

test('ending a session ends its shell, and stopping the server ends all', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const pids = [];
  for (let i = 0; i < 2; i++) {
    const { id } = await s.create(cookie);
    const w = await s.ws(id, { cookie });
    w.type('echo "PID=$$="\r');
    await w.has(/PID=\d+=/);
    pids.push([id, Number(w.out.match(/PID=(\d+)=/)[1])]);
  }
  const gone = (pid) => { try { return / Z /.test(fs.readFileSync(`/proc/${pid}/stat`, 'utf8')); } catch { return true; } };
  await s.req('DELETE', `/api/sessions/${pids[0][0]}`, { headers: { cookie } });
  await until(() => gone(pids[0][1]));
  assert.ok(!gone(pids[1][1]));
  await s.stop();
  await until(() => gone(pids[1][1]));
});

test('who may open a terminal', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const refused = (headers, sid = id) => assert.rejects(s.ws(sid, headers), { status: 403 });
  await refused({});
  await refused({ cookie }, 'ffff');
  await refused({ cookie, origin: 'https://evil.example' });
  await refused({ cookie, origin: 'null' });
  await refused({ cookie, ...CF });
  (await s.ws(id, { cookie, origin: `http://127.0.0.1:${s.port}` })).close();
  (await s.ws(id, { cookie, origin: 'https://x', 'sec-fetch-site': 'same-origin' })).close();
  for (let i = 0; i < 10; i++) await s.form({ token: 'wrong' });
  await assert.rejects(s.ws(id, {}), { status: 429 });
});

test('too big a message ends that connection only', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const w = await s.ws(id, { cookie });
  const v = await s.ws(id, { cookie });
  w.on('error', () => {});
  w.type('x'.repeat(300 * 1024));
  await until(() => w.closed);
  assert.notEqual(w.closed.code, 4000);
  v.type('echo al""ive\r');
  await v.has('alive');
});

test('signing a device out closes what it has open', async (t) => {
  const s = await startServer(t);
  const a = await s.login();
  const b = await s.login();
  const { id } = await s.create(a);
  const [wa, wb, ea, eb] = [await s.ws(id, { cookie: a }), await s.ws(id, { cookie: b }), await s.sse(a), await s.sse(b)];
  const other = (await s.req('GET', '/api/devices', { headers: { cookie: a } })).json.find((d) => !d.current);
  await s.req('DELETE', `/api/devices/${other.id}`, { headers: { cookie: a } });
  await until(() => wb.closed && eb.ended);
  assert.notEqual(wb.closed.code, 4000);
  assert.ok(!wa.closed && !ea.ended);
});

test('events: session list changes, terminal notifications', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const e = await s.sse(cookie);
  assert.match(e.res.headers['content-type'], /^text\/event-stream/);
  const make = async (line) => {
    const { id, name } = await s.create(cookie);
    const w = await s.ws(id, { cookie });
    w.type(`${line}; echo do""ne\r`);
    await w.has('done');
    await sleep(150);
    return [name, e.events('notify').filter((n) => n.session === id).map((n) => n.message)];
  };
  // The typed line is echoed with \e as plain text, so only printf's output counts.
  assert.deepEqual((await make(`printf '\\e]9;hello\\a'`))[1], ['[터미널] hello']);
  assert.deepEqual((await make(`printf '\\e]777;notify;Title;the body\\e\\\\'`))[1], ['[터미널] the body']);
  assert.deepEqual((await make(`printf '\\e]9;4;1;50\\a\\e]0;title\\a'`))[1], []);
  assert.deepEqual((await make(`printf '\\e]9;sp'; sleep 0.3; printf 'lit\\a'`))[1], ['[터미널] split']);
  assert.deepEqual((await make(`printf '\\a'`))[1], ['터미널에서 알림이 왔어요']);
  assert.deepEqual((await make(`printf '\\a'; sleep 0.2; printf '\\a'`))[1], ['터미널에서 알림이 왔어요']); // not twice in 5 s
  assert.ok(e.events('sessions').length >= 6);
  await until(() => /\[알림\] .*hello/.test(s.out));
});

test('Claude Code: how it is started, and "finished" after real work', { timeout: 30000 }, async (t) => {
  const sh = script(fs.mkdtempSync('/tmp/padcoding-sh-'), 'fake shell', `
printf 'ARG<%s>' "$@"
case "$2" in *continue*) exit 0;; esac
for i in $(seq 45); do printf .; sleep 0.2; done
sleep 60`);
  const s = await startServer(t, { env: { PADCODING_SHELL: sh } });
  const cookie = await s.login();
  const e = await s.sse(cookie);
  const c = await s.create(cookie, { kind: 'claude-continue' });
  const wc = await s.ws(c.id, { cookie });
  await wc.has(`ARG<-lc>ARG<claude --continue; exec "$0" -l>ARG<${sh}>`);
  const { id } = await s.create(cookie, { kind: 'claude' });
  await until(() => e.events('notify').some((n) => n.session === id), 20000, 'the finished notice');
  assert.match(e.events('notify').find((n) => n.session === id).message, /작업이 끝났거나/);
});

test('at most 20 live sessions', async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  await Promise.all(Array.from({ length: 20 }, () => s.create(cookie)));
  await assert.rejects(s.create(cookie), /400.*20개/);
});

test('keep-alive: pings on both streams', { timeout: 45000 }, async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const [w, e] = [await s.ws(id, { cookie }), await s.sse(cookie)];
  let pinged = false;
  w.on('ping', () => (pinged = true));
  await until(() => pinged && e.text.includes(': ping'), 35000, 'pings');
  assert.ok(!w.closed);
});

test('script access by token header', async (t) => {
  const s = await startServer(t, { env: { PADCODING_ALLOW_HEADER_TOKEN: '1' }, host: lanIp ? '0.0.0.0' : '127.0.0.1' });
  const h = { 'x-padcoding-token': TOKEN };
  const r = await s.req('POST', '/api/sessions', { headers: { ...h, 'content-type': 'application/json' }, body: JSON.stringify({ cwd: s.dir, kind: 'shell' }) });
  assert.equal(r.status, 200);
  const w = await s.ws(r.json.id, h);
  w.type('echo o""k\r');
  await w.has('ok');
  assert.match(s.read('audit.log'), /session script shell /);
});

test('a screen that stops reading holds nobody up and never misses part of the output', { timeout: 40000 }, async (t) => {
  const s = await startServer(t);
  const cookie = await s.login();
  const { id } = await s.create(cookie);
  const [fast, slow] = [await s.ws(id, { cookie }), await s.ws(id, { cookie })];
  slow.on('error', () => {});
  slow._socket.pause();
  fast.type('seq 1 3000000; echo al""l\r');
  await fast.has('3000000\r\nall', 25000);
  slow._socket.resume();
  await until(() => slow.closed || slow.out.includes('3000000\r\nall'), 10000);
  if (slow.closed) { // the server gave up on it: the page reconnects and gets the replay
    assert.notEqual(slow.closed.code, 4000);
    const again = await s.ws(id, { cookie });
    await again.has('3000000\r\nall');
  }
});
