// Starts a server (PADCODING_TEST_CMD, default the Node one) on a free port with its own config folder.
import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CMD = process.env.PADCODING_TEST_CMD
  ? [path.resolve(HERE, process.env.PADCODING_TEST_CMD)]
  : [process.execPath, path.join(HERE, '../../server/server.js')];

export const TOKEN = 'test-token-0123456789';
export const TOTP_SECRET = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'; // "12345678901234567890"
export const CF = { 'cf-connecting-ip': '203.0.113.7' };
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const sha256 = (s) => crypto.createHash('sha256').update(s).digest('hex');
export const lanIp = Object.values(os.networkInterfaces()).flat().find((a) => a.family === 'IPv4' && !a.internal)?.address;

export async function until(fn, ms = 5000, what = 'condition') {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(25);
  }
}

export function totp(offset = 0) {
  const msg = Buffer.alloc(8);
  msg.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000) + offset));
  const h = crypto.createHmac('sha1', '12345678901234567890').update(msg).digest();
  return String((h.readUInt32BE(h[19] & 15) & 0x7fffffff) % 1e6).padStart(6, '0');
}
export const wrongCode = () => {
  const ok = [-2, -1, 0, 1, 2].map(totp);
  for (let i = 0; ; i++) if (!ok.includes(String(i).padStart(6, '0'))) return String(i).padStart(6, '0');
};

const freePort = () => new Promise((resolve) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); });
});

export function script(dir, name, body) {
  const file = path.join(dir, name);
  fs.writeFileSync(file, `#!/bin/bash\n${body}\n`, { mode: 0o755 });
  return file;
}

/** `files`: config files to put there first. `t.after` stops the server. */
export async function startServer(t, { env = {}, args = [], files = {}, host = '127.0.0.1', probePort } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'padcoding-test-'));
  for (const [name, v] of Object.entries(files)) fs.writeFileSync(path.join(dir, name), typeof v === 'string' ? v : JSON.stringify(v));
  const port = probePort ?? await freePort();
  const clean = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith('PADCODING_')));
  const proc = spawn(CMD[0], [...CMD.slice(1), ...args], {
    env: { ...clean, PADCODING_TOKEN: TOKEN, PADCODING_PORT: String(port), PADCODING_HOST: host, PADCODING_CONFIG_DIR: dir, PADCODING_SHELL: '/bin/bash', ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const s = { dir, port, proc, out: '' };
  proc.stdout.on('data', (d) => (s.out += d));
  proc.stderr.on('data', (d) => (s.out += d));
  const ended = new Promise((r) => proc.on('exit', r));
  s.stop = async () => { proc.kill('SIGTERM'); await ended; if (process.platform === 'win32') await sleep(500); };
  t.after(async () => {
    if (proc.exitCode === null && proc.signalCode === null) await s.stop();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  s.req = (method, url, { headers = {}, body, address = '127.0.0.1' } = {}) => new Promise((resolve, reject) => {
    const r = http.request({ host: address, port, method, path: url, headers, agent: false }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const buf = Buffer.concat(chunks);
        const text = buf.toString();
        resolve({ status: res.statusCode, headers: res.headers, text, buf, get json() { return JSON.parse(text); } });
      });
      res.on('error', reject);
    });
    r.on('error', reject);
    r.end(body);
  });
  s.form = (fields, opts = {}) => s.req('POST', '/login', {
    ...opts, headers: { 'content-type': 'application/x-www-form-urlencoded', ...opts.headers }, body: new URLSearchParams(fields).toString(),
  });
  s.cookieOf = (res) => res.headers['set-cookie'][0].split(';')[0];
  /** Signs in from the home network, returns the Cookie header value. */
  s.login = async (opts) => {
    const res = await s.req('GET', `/?token=${TOKEN}`, opts);
    if (res.status !== 303) throw new Error(`login: ${res.status}`);
    return s.cookieOf(res);
  };
  s.create = async (cookie, spec = {}) => {
    const res = await s.req('POST', '/api/sessions', { headers: { cookie, 'content-type': 'application/json' }, body: JSON.stringify({ cwd: dir, kind: 'shell', ...spec }) });
    if (res.status !== 200) throw new Error(`create: ${res.status} ${res.text}`);
    return res.json;
  };
  s.ws = (id, headers) => new Promise((resolve, reject) => {
    const w = new WebSocket(`ws://127.0.0.1:${port}/ws?session=${id}`, { headers });
    Object.assign(w, { out: '', first: null, code: undefined, closed: null });
    w.on('upgrade', (r) => (w.upgradeHeaders = r.headers));
    w.on('message', (m) => {
      m = JSON.parse(m);
      if (m.t === 'o') { w.first ??= m.d; w.out += m.d; } else if (m.t === 'x') w.code = m.code;
    });
    w.on('close', (code, reason) => (w.closed = { code, reason: String(reason) }));
    w.on('open', () => resolve(w));
    w.on('unexpected-response', (_r, res) => { res.resume(); reject(Object.assign(new Error('refused'), { status: res.statusCode })); });
    w.on('error', reject);
    w.tx = (o) => w.send(typeof o === 'string' ? o : JSON.stringify(o));
    w.type = (d) => w.tx({ t: 'i', d });
    w.has = (x, ms) => until(() => (typeof x === 'string' ? w.out.includes(x) : x.test(w.out)), ms, `${x} in ${JSON.stringify(w.out.slice(-500))}`);
  });
  s.sse = (cookie) => new Promise((resolve, reject) => {
    const r = http.get({ host: '127.0.0.1', port, path: '/api/events', headers: { cookie }, agent: false }, (res) => {
      const e = { res, text: '', ended: false, close: () => r.destroy() };
      e.events = (type) => [...e.text.matchAll(/event: (\w+)\ndata: (.*)\n\n/g)].filter((m) => m[1] === type).map((m) => JSON.parse(m[2]));
      res.on('data', (d) => (e.text += d));
      for (const ev of ['end', 'close', 'error']) res.on(ev, () => (e.ended = true));
      until(() => e.text.includes(': connected'), 3000, 'SSE').then(() => resolve(e), reject);
    });
    r.on('error', reject);
  });
  s.read = (name) => { try { return fs.readFileSync(path.join(dir, name), 'utf8'); } catch { return null; } };

  await until(() => {
    if (proc.exitCode !== null) throw new Error(`server ended: ${s.out}`);
    return new Promise((r) => { const c = net.connect(port, '127.0.0.1', () => { c.destroy(); r(true); }).on('error', () => r(false)); });
  }, 8000, 'server to listen');
  return s;
}
