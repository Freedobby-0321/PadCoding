// Emulator viewer: shows an Android emulator's (or a USB device's) screen in any browser, view only.
// Meant for watching what Claude Code does while it tests an app on the PC from the tablet.
//
//   node tools/emulator-view.mjs [--port 8100] [--serial emulator-5554] [--interval 400] [--host 0.0.0.0]
//
// Needs only Node 18+ and adb (on PATH, in ANDROID_HOME/platform-tools, or set ADB=path). The screen is taken with
// `adb exec-out screencap` while someone is watching, about two frames a second; nothing can be typed or tapped.
// The address contains a random key, printed at start; open it from the tablet over Tailscale or the home network.

import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { execFile } from 'node:child_process';

const arg = (name, fallback) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
};
const PORT = Number(arg('port', process.env.EMU_VIEW_PORT || 8100));
const HOST = arg('host', process.env.EMU_VIEW_HOST || '0.0.0.0');
const SERIAL = arg('serial', process.env.ANDROID_SERIAL || '');
const MIN_GAP = Math.max(100, Number(arg('interval', 400))); // ms between two screenshots
const KEY = process.env.EMU_VIEW_KEY || crypto.randomBytes(9).toString('base64url');
const IDLE_AFTER = 15000; // nobody asked for a frame for this long: stop taking screenshots

function findAdb() {
  if (process.env.ADB) return process.env.ADB;
  const sdk = process.env.ANDROID_HOME || process.env.ANDROID_SDK_ROOT;
  return sdk ? path.join(sdk, 'platform-tools', process.platform === 'win32' ? 'adb.exe' : 'adb') : 'adb';
}
const ADB = findAdb();

let frame = null;      // latest PNG
let frameId = 0;
let lastError = '';
let lastAsked = 0;
let fps = 0;
const waiters = new Set();

function capture() {
  return new Promise((resolve) => {
    const args = [...(SERIAL ? ['-s', SERIAL] : []), 'exec-out', 'screencap', '-p'];
    execFile(ADB, args, { encoding: 'buffer', maxBuffer: 64 * 1024 * 1024, timeout: 10000, windowsHide: true }, (err, out, errOut) => {
      if (err) {
        lastError = err.code === 'ENOENT'
          ? 'adb를 찾을 수 없습니다. Android SDK의 platform-tools를 PATH에 넣거나 ADB 환경 변수에 adb 경로를 지정하세요.'
          : `화면을 가져오지 못했습니다: ${(errOut?.toString() || err.message).trim().split('\n')[0]}`;
        return resolve(false);
      }
      // Some adb versions turn \n into \r\n on Windows; a PNG that does not start right is repaired or refused.
      let png = out;
      if (!(png.length > 8 && png[0] === 0x89 && png.toString('latin1', 1, 4) === 'PNG')) {
        const fixed = Buffer.from(png.toString('latin1').replace(/\r\n/g, '\n'), 'latin1');
        if (!(fixed.length > 8 && fixed[0] === 0x89 && fixed.toString('latin1', 1, 4) === 'PNG')) {
          lastError = '화면 이미지를 읽을 수 없습니다. 에뮬레이터가 켜졌는지 `adb devices`로 확인하세요.';
          return resolve(false);
        }
        png = fixed;
      }
      lastError = '';
      frame = png;
      frameId++;
      for (const w of [...waiters]) w();
      resolve(true);
    });
  });
}

let stopped = false;
(async function loop() {
  let last = Date.now();
  while (!stopped) {
    if (Date.now() - lastAsked > IDLE_AFTER) { await new Promise((r) => setTimeout(r, 300)); continue; }
    const t0 = Date.now();
    const ok = await capture();
    const took = Date.now() - t0;
    if (ok) fps = fps ? fps * 0.7 + (1000 / Math.max(1, Date.now() - last)) * 0.3 : 1000 / Math.max(1, took);
    last = Date.now();
    await new Promise((r) => setTimeout(r, ok ? Math.max(0, MIN_GAP - took) : 2000));
  }
})();

const PAGE = `<!doctype html><html lang="ko"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="dark light">
<title>에뮬레이터 보기</title>
<style>
:root{color-scheme:dark;--bg:#16161a;--panel:#1f1f24;--line:#34343c;--text:#ecebe8;--muted:#9a9aa3;--warn-bg:#4a3b16;--warn:#ffe3a3}
@media (prefers-color-scheme:light){:root{color-scheme:light;--bg:#f6f5f2;--panel:#fff;--line:#d6d3cb;--text:#1d1d20;--muted:#5d5d66;--warn-bg:#fff1cf;--warn:#5c4400}}
*{box-sizing:border-box}html,body{margin:0;height:100%;background:var(--bg);color:var(--text);font:16px/1.45 system-ui,"Noto Sans KR",sans-serif;word-break:keep-all}
body{display:flex;flex-direction:column;height:100dvh}
header{display:flex;gap:12px;align-items:center;justify-content:space-between;padding:10px 16px;background:var(--panel);border-bottom:1px solid var(--line)}
b{display:flex;align-items:center;gap:8px}.dot{width:9px;height:9px;border-radius:50%;background:#e06464}.dot.ok{background:#5fbf7f}
small{color:var(--muted);font-size:13px}
main{flex:1;min-height:0;display:grid;place-items:center;padding:12px}
img{max-width:100%;max-height:100%;object-fit:contain;border-radius:10px;border:1px solid var(--line);background:#000}
#msg{margin:0;padding:10px 16px;background:var(--warn-bg);color:var(--warn);font-size:14px}
</style>
<header><b><span id="dot" class="dot"></span>에뮬레이터 보기 <small>(보기 전용)</small></b><small id="info">연결 중…</small></header>
<p id="msg" hidden></p>
<main><img id="shot" alt="에뮬레이터 화면" hidden></main>
<script>
const key = ${JSON.stringify(KEY)};
const $ = (s) => document.querySelector(s);
let after = 0, url = null;
async function tick() {
  try {
    const r = await fetch('/frame.png?k=' + encodeURIComponent(key) + '&after=' + after, { cache: 'no-store' });
    if (r.status === 200) {
      after = Number(r.headers.get('X-Frame')) || after;
      const next = URL.createObjectURL(await r.blob());
      $('#shot').src = next; $('#shot').hidden = false;
      if (url) URL.revokeObjectURL(url);
      url = next;
      $('#dot').className = 'dot ok';
      $('#msg').hidden = true;
      $('#info').textContent = (r.headers.get('X-Fps') || '') + ' fps';
    } else if (r.status === 204) {
      // nothing newer yet: ask again
    } else {
      const t = await r.text();
      $('#dot').className = 'dot'; $('#msg').textContent = t || '서버가 응답하지 않습니다.'; $('#msg').hidden = false;
      $('#info').textContent = '';
      await new Promise((x) => setTimeout(x, 2000));
    }
  } catch {
    $('#dot').className = 'dot'; $('#msg').textContent = 'PC와 연결이 끊겼습니다. 다시 연결하는 중…'; $('#msg').hidden = false;
    await new Promise((x) => setTimeout(x, 2000));
  }
  tick();
}
tick();
</script></html>`;

const HEADERS = {
  'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff', 'Referrer-Policy': 'no-referrer', 'X-Frame-Options': 'DENY',
  'Content-Security-Policy': "default-src 'none'; img-src blob:; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
};
const keyOk = (k) => {
  const a = Buffer.from(String(k || '')), b = Buffer.from(KEY);
  return a.length === b.length && crypto.timingSafeEqual(a, b);
};

const server = http.createServer((req, res) => {
  const url = new URL(req.url, 'http://x');
  if (req.method !== 'GET' || !keyOk(url.searchParams.get('k'))) { res.writeHead(404, HEADERS); return res.end('not found'); }
  if (url.pathname === '/') { res.writeHead(200, { ...HEADERS, 'Content-Type': 'text/html; charset=utf-8' }); return res.end(PAGE); }
  if (url.pathname !== '/frame.png') { res.writeHead(404, HEADERS); return res.end('not found'); }

  lastAsked = Date.now();
  const after = Number(url.searchParams.get('after')) || 0;
  const answer = () => {
    clearTimeout(timer); waiters.delete(answer);
    if (res.writableEnded || res.destroyed) return;
    if (frame && frameId > after) {
      res.writeHead(200, { ...HEADERS, 'Content-Type': 'image/png', 'X-Frame': String(frameId), 'X-Fps': fps.toFixed(1) });
      return res.end(frame);
    }
    if (lastError) { res.writeHead(503, { ...HEADERS, 'Content-Type': 'text/plain; charset=utf-8' }); return res.end(lastError); }
    res.writeHead(204, HEADERS); res.end();
  };
  if ((frame && frameId > after) || lastError) return answer();
  // Hold the request until a newer screenshot exists (or give up after 8 s so the page asks again).
  const timer = setTimeout(answer, 8000);
  waiters.add(answer);
  req.on('close', () => { clearTimeout(timer); waiters.delete(answer); });
});

server.on('clientError', (_e, socket) => { try { socket.destroy(); } catch {} });
server.on('error', (e) => {
  console.error(e.code === 'EADDRINUSE' ? `${PORT} 포트를 이미 다른 프로그램이 쓰고 있습니다. --port 로 다른 포트를 지정하세요.` : e.message);
  process.exit(1);
});
server.listen(PORT, HOST, () => {
  console.log('\n에뮬레이터 보기 서버가 실행 중입니다 (보기 전용).');
  console.log(`  adb: ${ADB}${SERIAL ? `  기기: ${SERIAL}` : ''}\n`);
  console.log('태블릿 브라우저에서 아래 주소 중 하나를 여세요:');
  const any = HOST === '0.0.0.0' || HOST === '::';
  let shown = 0;
  for (const [name, list] of Object.entries(os.networkInterfaces())) {
    for (const a of list || []) {
      if (a.family !== 'IPv4' || a.internal || (!any && a.address !== HOST)) continue;
      console.log(`  http://${a.address}:${PORT}/?k=${KEY}  (${a.address.startsWith('100.') ? 'Tailscale' : name})`);
      shown++;
    }
  }
  if (!shown) console.log(`  http://${HOST}:${PORT}/?k=${KEY}`);
  console.log(`\n방화벽: server\\allow-dev-port.bat ${PORT}  (관리자 권한, 끝나면 "${PORT} remove")`);
  console.log('종료: Ctrl+C\n');
});

const quit = () => { stopped = true; server.close(); process.exit(0); };
process.on('SIGINT', quit);
process.on('SIGTERM', quit);
