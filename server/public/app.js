'use strict';

const $ = (sel) => document.querySelector(sel);
const views = { home: $('#home'), picker: $('#picker'), term: $('#term-view') };

// ---------- helpers ----------
async function api(path, opts = {}) {
  const res = await fetch(path, {
    ...opts,
    headers: { 'Content-Type': 'application/json', ...(opts.headers || {}) },
    credentials: 'same-origin',
  });
  if (res.status === 401) { location.reload(); throw new Error('인증 필요'); }
  // Not every answer is JSON (the 429 notice is plain text, a proxy may send an HTML error page).
  const raw = await res.text();
  let data;
  try { data = JSON.parse(raw); } catch { data = null; }
  if (!res.ok) throw new Error((data && data.error) || raw.slice(0, 120) || res.statusText);
  if (data === null) throw new Error('서버 응답을 읽을 수 없습니다');
  return data;
}

// localStorage can throw (blocked site data, private windows): the page must work without it.
const store = {
  get(key) { try { return localStorage.getItem(key); } catch { return null; } },
  set(key, value) { try { localStorage.setItem(key, value); } catch {} },
};

// confirm() does not work inside the Android WebView (it answers "no" at once), so asking happens in the page.
function askConfirm(message, okLabel = '확인') {
  return new Promise((resolve) => {
    const back = el('div', { className: 'ask-back' });
    const box = el('div', { className: 'ask', role: 'dialog' }, el('p', { textContent: message }));
    const done = (v) => { back.remove(); resolve(v); };
    const no = el('button', { className: 'ghost', textContent: '취소' });
    const yes = el('button', { className: 'primary', textContent: okLabel });
    no.onclick = () => done(false);
    yes.onclick = () => done(true);
    back.onclick = (e) => { if (e.target === back) done(false); };
    box.append(el('div', { className: 'ask-buttons' }, no, yes));
    back.append(box);
    document.body.append(back);
    yes.focus();
  });
}

let toastTimer;
function toast(msg) {
  const t = $('#toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 2600);
}

function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  Object.assign(e, props);
  for (const c of children) e.append(c);
  return e;
}

// Line icons (same stroke as the keyboard key in index.html); static strings, never user text.
const ICONS = {
  folder: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2.5h7.5A2.5 2.5 0 0 1 21 10v7.5a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5z"/>',
  home: '<path d="M4 11.5 12 5l8 6.5"/><path d="M6 10.5V19h12v-8.5"/>',
  up: '<path d="M12 19V6"/><path d="m6 11 6-6 6 6"/>',
};
function icon(name) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 24 24');
  s.setAttribute('class', 'ico');
  s.setAttribute('aria-hidden', 'true');
  s.innerHTML = ICONS[name];
  return s;
}

/** "~/work/app" for a path in the home folder; long paths keep only their last two folders ("…/work/app"). */
function shortPath(p, home = '') {
  let s = String(p);
  if (home && (s === home || s.startsWith(home + '/') || s.startsWith(home + '\\'))) s = '~' + s.slice(home.length);
  const sep = s.includes('\\') ? '\\' : '/';
  const parts = s.split(/[\\/]+/).filter(Boolean);
  return parts.length <= 3 ? s : `…${sep}${parts.slice(-2).join(sep)}`;
}

/** A tappable card that also works from the keyboard (Enter / Space) and for screen readers. */
function activatable(node, handler) {
  node.tabIndex = 0;
  node.setAttribute('role', 'button');
  node.onclick = handler;
  node.addEventListener('keydown', (e) => {
    if (e.target !== node || (e.key !== 'Enter' && e.key !== ' ')) return;
    e.preventDefault();
    handler();
  });
  return node;
}

// Server clock minus this device's clock, so "3 minutes ago" isn't skewed between devices.
let clockSkew = 0;

function ago(ts) {
  const s = Math.max(0, Math.round((Date.now() + clockSkew - ts) / 1000));
  if (s < 60) return '방금';
  if (s < 3600) return `${Math.floor(s / 60)}분 전`;
  if (s < 86400) return `${Math.floor(s / 3600)}시간 전`;
  return `${Math.floor(s / 86400)}일 전`;
}

const KIND_LABEL = { claude: 'Claude', 'claude-continue': 'Claude 이어서', shell: '터미널' };

// Keep the layout above the on-screen keyboard in browsers.
function syncViewport() {
  const h = window.visualViewport ? window.visualViewport.height : window.innerHeight;
  document.documentElement.style.setProperty('--vh', `${h}px`);
}
window.visualViewport?.addEventListener('resize', syncViewport);
window.addEventListener('resize', syncViewport);
syncViewport();

// ---------- routing ----------
function show(name) {
  for (const [k, v] of Object.entries(views)) v.hidden = k !== name;
}

function route() {
  const h = location.hash;
  const m = h.match(/^#s=([0-9a-f]+)/);
  if (m) {
    show('term');
    openSession(m[1]);
  } else if (h === '#new') {
    closeSocket();
    show('picker');
    loadDir(store.get('lastDir') || '');
  } else {
    closeSocket();
    show('home');
    refreshSessions();
    refreshDevices();
  }
}
window.addEventListener('hashchange', route);

// ---------- home ----------
let serverInfo = null;

async function refreshSessions() {
  try {
    if (!serverInfo) {
      serverInfo = await api('/api/info');
      clockSkew = serverInfo.now - Date.now();
      $('#host').textContent = `· ${serverInfo.hostname}`;
    }
    const list = await api('/api/sessions');
    const box = $('#sessions');
    box.replaceChildren();
    $('#no-sessions').hidden = list.length > 0;
    for (const s of list) {
      // A session that already ended has nothing to stop: it is only taken off the list, without a warning.
      const kill = el('button', { className: 'ghost kill', textContent: s.exited ? '지우기' : '종료' });
      kill.setAttribute('aria-label', `${s.name} ${s.exited ? '목록에서 지우기' : '세션 종료'}`);
      kill.onclick = async (ev) => {
        ev.stopPropagation();
        if (!s.exited && !(await askConfirm(`'${s.name}' 세션을 종료할까요? 실행 중인 작업이 중단됩니다.`, '종료'))) return;
        try { await api(`/api/sessions/${s.id}`, { method: 'DELETE' }); } catch (e) { toast(`${s.exited ? '지우지' : '종료하지'} 못했습니다: ${e.message}`); }
        refreshSessions();
      };
      const dot = el('span', { className: `dot ${s.exited ? 'bad' : 'ok'}` });
      const card = el(
        'div',
        { className: 'card', title: s.cwd },
        el(
          'div',
          { className: 'info' },
          el('div', { className: 'title' }, dot, el('span', { className: 'name', textContent: s.name }), el('span', { className: 'tag', textContent: KIND_LABEL[s.kind] || s.kind })),
          // The folder name at the end is what tells sessions apart, so a long path is cut at its start, not its end.
          el('div', { className: 'sub path-line' },
            el('span', { className: 'path' }, el('span', { textContent: shortPath(s.cwd, serverInfo?.home) })),
            el('span', { className: 'when', textContent: `· ${s.exited ? '종료됨' : ago(s.lastActivity)}` }))
        ),
        kill
      );
      activatable(card, () => (location.hash = `#s=${s.id}`));
      box.append(card);
    }
  } catch (e) {
    toast(`서버에 연결할 수 없습니다: ${e.message}`);
  }
}
setInterval(() => { if (!views.home.hidden) refreshSessions(); }, 15000);
$('#btn-new').onclick = $('#btn-new-empty').onclick = () => (location.hash = '#new');

// ---------- devices ----------
async function refreshDevices() {
  let list;
  try { list = await api('/api/devices'); } catch { return; }
  const box = $('#devices');
  box.replaceChildren();
  list.sort((a, b) => b.current - a.current || b.lastSeen - a.lastSeen);
  for (const d of list) {
    const tags = [];
    if (d.current) tags.push(el('span', { className: 'tag', textContent: '지금 이 기기' }));
    if (d.mfa) tags.push(el('span', { className: 'tag warn', textContent: '인터넷' }));
    const kill = el('button', { className: `ghost kill${d.current ? ' danger' : ''}`, textContent: d.current ? '로그아웃' : '해제' });
    kill.setAttribute('aria-label', d.current ? '이 기기에서 로그아웃' : `${d.name} 접속 해제`);
    kill.onclick = async () => {
      if (!(await askConfirm(d.current ? '이 기기에서 로그아웃할까요?' : `'${d.name}' 기기의 접속을 해제할까요?`, d.current ? '로그아웃' : '해제'))) return;
      try { await api(`/api/devices/${d.id}`, { method: 'DELETE' }); } catch (e) { return toast(`해제하지 못했습니다: ${e.message}`); }
      if (d.current) location.reload(); else refreshDevices();
    };
    box.append(el(
      'div',
      { className: `card${d.current ? ' current' : ''}` },
      el('div', { className: 'info' },
        el('div', { className: 'title' }, el('span', { className: 'name', textContent: d.name }), ...tags),
        // Two short lines: several devices can share a name, so the address and times tell them apart.
        el('div', { className: 'sub' },
          el('div', { textContent: d.lastIp || '주소 알 수 없음' }),
          el('div', {}, el('span', { className: 'nb', textContent: `마지막 접속 ${ago(d.lastSeen)}` }), ' · ',
            el('span', { className: 'nb', textContent: `로그인 ${new Date(d.createdAt).toLocaleString(undefined, { dateStyle: 'short', timeStyle: 'short' })}` })))),
      kill
    ));
  }
}

// ---------- live events: notifications and session changes ----------
function startEvents() {
  const es = new EventSource('/api/events');
  let reopened = false;
  es.addEventListener('sessions', () => { if (!views.home.hidden) refreshSessions(); });
  es.addEventListener('notify', (ev) => {
    const n = JSON.parse(ev.data);
    const text = `${n.name}: ${n.message}`;
    toast(text);
    // In the Android app, also post a system notification (shown when the app is in the background).
    try { window.PadCodingNative?.notify('PadCoding', text, n.session); } catch {}
  });
  es.onerror = () => {
    // The browser retries by itself; if the login expired, reload to show the login page.
    fetch('/api/info', { credentials: 'same-origin' }).then((r) => { if (r.status === 401) location.reload(); }).catch(() => {});
    // After an error answer (a 502 while the tunnel reconnects) the browser gives up for good: open a new stream.
    if (es.readyState === EventSource.CLOSED && !reopened) {
      reopened = true;
      es.close();
      setTimeout(startEvents, 5000);
    }
  };
}
startEvents();
// A terminal kept open for days makes no other request: touch the server now and then so the login is renewed.
setInterval(() => { fetch('/api/info', { credentials: 'same-origin' }).then((r) => { if (r.status === 401) location.reload(); }).catch(() => {}); }, 6 * 60 * 60 * 1000);

// ---------- folder picker ----------
let currentDir = null;

function recentDirs() {
  try { return JSON.parse(store.get('recentDirs') || '[]'); } catch { return []; }
}
function pushRecent(dir) {
  const list = [dir, ...recentDirs().filter((d) => d !== dir)].slice(0, 8);
  store.set('recentDirs', JSON.stringify(list));
}

async function loadDir(p) {
  let data;
  try {
    data = await api(`/api/dirs?path=${encodeURIComponent(p)}`);
  } catch (e) {
    toast(`열 수 없는 폴더입니다: ${e.message}`);
    // Stay where we are; only fall back to home on the very first load.
    if (p && !currentDir) return loadDir('');
    return;
  }
  currentDir = data.path;
  store.set('lastDir', data.path);
  $('#path-input').value = data.path;
  $('#launch-path').textContent = data.path;

  const chips = $('#chips');
  chips.replaceChildren();
  const home = el('button', { className: 'ghost' }, icon('home'), '홈');
  home.onclick = () => loadDir(data.home);
  chips.append(home);
  for (const r of data.roots) {
    const b = el('button', { className: 'ghost', textContent: r });
    b.onclick = () => loadDir(r);
    chips.append(b);
  }

  const rec = recentDirs();
  $('#recent-wrap').hidden = rec.length === 0;
  const recBox = $('#recent');
  recBox.replaceChildren();
  for (const d of rec) {
    const b = el('button', { className: 'ghost', textContent: shortPath(d, data.home), title: d });
    b.onclick = () => loadDir(d);
    recBox.append(b);
  }

  renderDirs(data);
  $('#picker .scroll').scrollTop = 0;
}

let lastDirs = null;
const showHidden = () => store.get('showHidden') === '1';

// Folders starting with a dot (.cache, .config ...) are never a project: they stay folded away unless asked for.
function renderDirs(data = lastDirs) {
  lastDirs = data;
  const box = $('#dirs');
  box.replaceChildren();
  const hidden = data.dirs.filter((n) => n.startsWith('.'));
  const shown = showHidden() ? data.dirs : data.dirs.filter((n) => !n.startsWith('.'));
  if (data.parent) {
    const up = el('div', { className: 'card up' }, el('div', { className: 'title' }, icon('up'), el('span', { className: 'name', textContent: '상위 폴더' })));
    activatable(up, () => loadDir(data.parent));
    box.append(up);
  }
  for (const name of shown) {
    const c = el('div', { className: 'card' }, el('div', { className: 'title' }, icon('folder'), el('span', { className: 'name', textContent: name })));
    activatable(c, () => loadDir(data.path.replace(/[\\/]$/, '') + data.sep + name));
    box.append(c);
  }
  const t = $('#toggle-hidden');
  t.hidden = hidden.length === 0;
  t.textContent = showHidden() ? '숨김 폴더 감추기' : `숨김 폴더 보기 (${hidden.length})`;
  t.setAttribute('aria-pressed', String(showHidden()));
  const none = $('#no-dirs');
  none.hidden = shown.length > 0;
  none.textContent = data.dirs.length ? '보이는 하위 폴더가 없습니다. 이 폴더에서 바로 시작하거나 위의 버튼으로 숨김 폴더를 볼 수 있어요.' : '하위 폴더가 없습니다. 이 폴더에서 바로 시작할 수 있어요.';
}
$('#toggle-hidden').onclick = () => { store.set('showHidden', showHidden() ? '0' : '1'); renderDirs(); };

$('#path-form').onsubmit = (e) => {
  e.preventDefault();
  loadDir($('#path-input').value.trim());
};
$('#picker-back').onclick = () => (location.hash = '');

for (const b of document.querySelectorAll('.launch-buttons button')) {
  b.onclick = async () => {
    if (!currentDir || b.disabled) return;
    for (const x of document.querySelectorAll('.launch-buttons button')) x.disabled = true; // one tap, one session
    try {
      const s = await api('/api/sessions', {
        method: 'POST',
        body: JSON.stringify({ cwd: currentDir, kind: b.dataset.kind, cols: term.cols, rows: term.rows }),
      });
      pushRecent(currentDir);
      location.replace(`#s=${s.id}`);
    } catch (e) {
      toast(`시작 실패: ${e.message}`);
    } finally {
      for (const x of document.querySelectorAll('.launch-buttons button')) x.disabled = false;
    }
  };
}

// ---------- terminal ----------
// In the Android app, navigating away from the server opens the system browser
// (window.open and confirm() don't work inside the WebView).
function openLink(uri) {
  if (!/^https?:\/\//i.test(uri)) return;
  if (/Android/i.test(navigator.userAgent)) location.href = uri;
  else window.open(uri, '_blank', 'noopener');
}

// The bundled D2Coding draws Hangul exactly two cells wide; without it Korean text drifts apart on tablets.
const FALLBACK_FONTS = '"JetBrains Mono", "D2Coding", "Cascadia Mono", Menlo, Consolas, "Noto Sans Mono CJK KR", monospace';
const TERM_FONTS = `"PadCoding Mono", ${FALLBACK_FONTS}`;

// A phone fits ~40 columns at the tablet's 15px, too few for Claude Code's boxes and diffs;
// 13px gives ~46. A size the user picked with A−/A+ always wins.
const DEFAULT_FONT_SIZE = Math.min(screen.width, screen.height) < 600 ? 13 : 15;

const term = new Terminal({
  // OSC 8 hyperlinks, e.g. Claude Code's login link whose visible text is shortened.
  linkHandler: { activate: (_event, uri) => openLink(uri), allowNonHttpProtocols: false },
  fontFamily: FALLBACK_FONTS, // switched to the bundled font once it has loaded (see below)
  fontSize: Number(store.get('fontSize')) || DEFAULT_FONT_SIZE,
  cursorBlink: true,
  scrollback: 5000,
  allowProposedApi: true,
  theme: { background: '#0f0f12', foreground: '#ecebe8', cursor: '#d97757', selectionBackground: '#d9775755' },
});
const fit = new FitAddon.FitAddon();
term.loadAddon(fit);
// Plain-text URLs in the terminal can be tapped too.
term.loadAddon(new WebLinksAddon.WebLinksAddon((_event, uri) => openLink(uri)));
term.open($('#term'));
// Full-screen apps such as Claude Code's chat use the alternate screen and/or mouse reporting: there is no
// scrollback for xterm's own touch scrolling to move, and the app scrolls only on mouse-wheel input. Turn a
// vertical swipe into wheel events there (xterm then sends wheel reports, or arrow keys, to the app).
// In the normal buffer xterm's native touch scrolling is left alone.
{
  const host = $('#term');
  let lastY = null, acc = 0;
  const appScrolls = () => term.buffer.active.type === 'alternate' || term.modes.mouseTrackingMode !== 'none';
  host.addEventListener('touchstart', (e) => {
    lastY = e.touches.length === 1 ? e.touches[0].clientY : null;
    acc = 0;
  }, { passive: true, capture: true });
  host.addEventListener('touchmove', (e) => {
    if (lastY === null || e.touches.length !== 1 || !appScrolls()) return;
    const t = e.touches[0];
    const screen = host.querySelector('.xterm-screen');
    const cell = screen ? screen.clientHeight / term.rows : 20;
    acc += lastY - t.clientY;
    lastY = t.clientY;
    const lines = Math.trunc(acc / cell);
    if (lines) {
      acc -= lines * cell;
      screen.dispatchEvent(new WheelEvent('wheel', {
        deltaY: lines, deltaMode: 1, clientX: t.clientX, clientY: t.clientY, bubbles: true, cancelable: true,
      }));
    }
    e.preventDefault();
    e.stopPropagation();
  }, { passive: false, capture: true });
}
// xterm measures the cell size when the font option changes, so switch only once the font is really there.
Promise.all([document.fonts.load('16px "PadCoding Mono"'), document.fonts.load('bold 16px "PadCoding Mono"')])
  .then(([regular]) => { if (regular.length) { term.options.fontFamily = TERM_FONTS; refit(); } })
  .catch(() => {}); // the fallback fonts still work

let ws = null;
let sessionId = null;
let retry = 0;
let retryTimer = null;
let sessionEnded = false;

// Android has no font with the media/technical symbols Claude Code draws (⏵ ⏺ ⎿ …),
// so they show as empty boxes. Swap them for look-alikes Android can render.
const GLYPH_MAP = {
  '⏵': '▸', // ⏵ → ▸
  '⏴': '◂', // ⏴ → ◂
  '⏶': '▴', // ⏶ → ▴
  '⏷': '▾', // ⏷ → ▾
  '⏺': '●', // ⏺ → ●
  '⏸': '‖', // ⏸ → ‖
  '⏹': '■', // ⏹ → ■
  '⎿': '└', // ⎿ → └
};
const GLYPH_RE = new RegExp(`[${Object.keys(GLYPH_MAP).join('')}]`, 'g');
const NEEDS_GLYPH_FIX = /Android/i.test(navigator.userAgent);
function fixGlyphs(s) {
  return NEEDS_GLYPH_FIX ? s.replace(GLYPH_RE, (c) => GLYPH_MAP[c]) : s;
}

const STATUS_LABEL = { ok: '연결됨', warn: '연결 중', bad: '연결 끊김' };
function setStatus(cls) {
  const n = $('#term-status');
  n.className = `dot ${cls}`;
  n.setAttribute('aria-label', STATUS_LABEL[cls] || '연결 중');
}

/** A dropped connection is said in words, not only by the colour of a dot. */
function showDisconnected(on) {
  $('#term-banner').hidden = !on;
  if (on) {
    $('#term-banner-text').textContent = retry > 1
      ? `서버와 연결이 끊겼습니다. 다시 연결하는 중… (${retry}번째 시도)`
      : '서버와 연결이 끊겼습니다. 다시 연결하는 중…';
  }
}

// The server accepts messages up to 256 KB, so a big paste goes out in pieces (never splitting a surrogate pair).
function sendRaw(data) {
  if (!ws || ws.readyState !== 1) return false;
  const MAX = 32 * 1024;
  for (let i = 0; i < data.length;) {
    let end = Math.min(data.length, i + MAX);
    if (end < data.length) {
      const c = data.charCodeAt(end - 1);
      if (c >= 0xd800 && c <= 0xdbff) end--; // high surrogate at the cut: keep it with its pair
    }
    ws.send(JSON.stringify({ t: 'i', d: data.slice(i, end) }));
    i = end;
  }
  return true;
}

function sendSize() {
  if (ws && ws.readyState === 1) ws.send(JSON.stringify({ t: 'r', c: term.cols, r: term.rows }));
}

function refit() {
  if (views.term.hidden) return;
  try { fit.fit(); } catch {}
}
new ResizeObserver(refit).observe($('#term-wrap'));
term.onResize(sendSize);

function closeSocket() {
  clearTimeout(retryTimer);
  showDisconnected(false);
  sessionId = null;
  if (ws) { ws.onclose = null; ws.close(); ws = null; }
}

async function openSession(id) {
  if (sessionId === id && ws && ws.readyState <= 1) return;
  closeSocket();
  sessionId = id;
  sessionEnded = false;
  retry = 0;
  term.reset(); // never leave the previous terminal's text on screen while this one connects
  $('#term-title').textContent = '연결 중…';
  try {
    const list = await api('/api/sessions');
    if (sessionId !== id) return; // the user went somewhere else while this was loading
    const info = list.find((s) => s.id === id);
    if (!info) { toast('세션이 종료되었거나 없습니다'); location.replace('#'); return; }
    $('#term-title').textContent = `${info.name} — ${KIND_LABEL[info.kind] || info.kind}`;
  } catch (e) {
    if (e.message === '인증 필요') return; // the page is reloading to the login screen
  }
  requestAnimationFrame(() => { if (sessionId === id) { refit(); connect(); } });
}

function connect() {
  if (!sessionId) return;
  if (ws && ws.readyState <= 1) return; // already open or opening: never a second socket for the same terminal
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const sock = new WebSocket(`${proto}://${location.host}/ws?session=${sessionId}`);
  ws = sock;
  setStatus('warn');
  let first = true;

  sock.onopen = () => {
    retry = 0;
    setStatus('ok');
    showDisconnected(false);
    sendSize();
  };
  sock.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.t === 'o') {
      if (first) { term.reset(); first = false; }
      term.write(fixGlyphs(msg.d));
    } else if (msg.t === 'x') {
      sessionEnded = true;
      setStatus('bad');
      term.write(`\r\n\x1b[90m[세션이 종료되었습니다 (코드 ${msg.code})]\x1b[0m\r\n`);
    }
  };
  sock.onclose = (ev) => {
    if (ws !== sock) return;
    ws = null;
    if (ev.code === 4000 || sessionEnded) { setStatus('bad'); showDisconnected(false); return; }
    setStatus('warn');
    const delay = Math.min(10000, 500 * 2 ** retry++);
    showDisconnected(true);
    const mine = sessionId;
    retryTimer = setTimeout(async () => {
      try {
        const list = await api('/api/sessions');
        if (sessionId !== mine) return; // the user left this terminal while we were asking
        if (!list.some((s) => s.id === sessionId)) {
          toast('세션이 더 이상 없습니다');
          location.replace('#');
          return;
        }
      } catch { /* server unreachable: keep retrying */ }
      connect();
    }, delay);
  };
}

$('#term-retry').onclick = () => {
  if (!sessionId || (ws && ws.readyState <= 1)) return;
  clearTimeout(retryTimer);
  retry = 0;
  connect();
};

// Reconnect right away when the tablet wakes up or the app returns to foreground.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && sessionId && (!ws || ws.readyState > 1)) {
    clearTimeout(retryTimer);
    retry = 0;
    connect();
  }
});

// ---------- input & special keys ----------
let ctrlArmed = false;
function setCtrl(on) {
  ctrlArmed = on;
  $('#ctrl-key').classList.toggle('on', on);
  $('#ctrl-key').setAttribute('aria-pressed', String(on));
}

term.onData((data) => {
  if (ctrlArmed && data.length === 1) {
    const c = data.toLowerCase();
    if (c >= 'a' && c <= 'z') data = String.fromCharCode(c.charCodeAt(0) - 96);
    else if (c === '[') data = '\x1b';
    else if (c === ' ') data = '\x00';
    setCtrl(false);
  }
  sendRaw(data);
});

function arrow(letter) {
  return (term.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[') + letter;
}

const KEYS = {
  esc: () => '\x1b',
  tab: () => '\t',
  stab: () => '\x1b[Z',
  ctrlc: () => '\x03',
  up: () => arrow('A'),
  down: () => arrow('B'),
  right: () => arrow('C'),
  left: () => arrow('D'),
  slash: () => '/',
  enter: () => '\r',
};

for (const b of document.querySelectorAll('#keys button')) {
  // Keep focus (and the on-screen keyboard) where it is.
  b.addEventListener('pointerdown', (e) => e.preventDefault());
  b.addEventListener('click', () => {
    const k = b.dataset.key;
    if (k === 'ctrl') return setCtrl(!ctrlArmed);
    if (k === 'compose') return toggleCompose();
    if (k === 'kbd') {
      const ta = document.querySelector('.xterm-helper-textarea');
      if (document.activeElement === ta) ta.blur(); else term.focus();
      return;
    }
    const fn = KEYS[k];
    if (fn) sendRaw(fn());
  });
}

// A fade on the edge of the key row where more keys are hidden.
{
  const row = $('#keys');
  const sync = () => {
    row.classList.toggle('more-left', row.scrollLeft > 4);
    row.classList.toggle('more-right', row.scrollLeft + row.clientWidth < row.scrollWidth - 4);
  };
  row.addEventListener('scroll', sync, { passive: true });
  window.addEventListener('resize', sync);
  new ResizeObserver(sync).observe(row);
  sync();
}

// Compose box: comfortable Korean (IME) and multi-line input.
function toggleCompose(force) {
  const box = $('#compose');
  const open = force ?? box.hidden;
  box.hidden = !open;
  $('[data-key="compose"]').classList.toggle('on', open);
  $('[data-key="compose"]').setAttribute('aria-pressed', String(open));
  if (open) $('#compose-text').focus(); else term.focus();
}

function sendCompose() {
  const ta = $('#compose-text');
  const text = ta.value.replace(/\r\n/g, '\n');
  if (!text) { sendRaw('\r'); return; }
  const sent = text.includes('\n') && term.modes.bracketedPasteMode
    ? sendRaw(`\x1b[200~${text}\x1b[201~`)
    : sendRaw(text.replace(/\n/g, '\r'));
  if (!sent) { toast('연결이 끊겨 있어요. 입력한 글은 그대로 두었습니다. 연결되면 다시 보내세요.'); return; } // never throw a typed prompt away
  // Enter goes separately so the app treats it as "submit", not part of a paste.
  setTimeout(() => sendRaw('\r'), 60);
  ta.value = '';
}

$('#compose-send').addEventListener('pointerdown', (e) => e.preventDefault());
$('#compose-send').onclick = sendCompose;
$('#compose-close').onclick = () => toggleCompose(false);
$('#compose-text').addEventListener('keydown', (e) => {
  // Ctrl/Cmd+Enter sends; plain Enter makes a new line.
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !e.isComposing) {
    e.preventDefault();
    sendCompose();
  }
});

// Font size
function setFont(delta) {
  const size = Math.max(9, Math.min(28, term.options.fontSize + delta));
  term.options.fontSize = size;
  store.set('fontSize', size);
  refit();
}
$('#font-up').onclick = () => setFont(1);
$('#font-down').onclick = () => setFont(-1);
$('#term-back').onclick = () => (location.hash = '');

// Exposed for the Android app (hardware back button).
window.padcodingBack = () => {
  if (!$('#compose').hidden) { toggleCompose(false); return true; }
  if (location.hash) { location.hash = ''; return true; }
  return false;
};

route();
