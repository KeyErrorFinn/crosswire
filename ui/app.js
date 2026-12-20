// Crosswire desktop UI: plain JS on top of Tauri's global API.
//
// Commands:  list_devices{flow:"output"|"input"}, list_cameras, virtual_camera_installed, firewall_status, fix_firewall, device_name,
//            start_listen{streams,pin?}, start_phone{streams,code?}, start_connect{streams,addr,pin}, stop_session,
//            set_muted{kind,muted}, preview_ack, start_discovery,
//            set_close_to_tray{on}, set_tray_status{text}, launched_in_background, get_launch_at_login, set_launch_at_login{on}
//            streams = [{kind:"system_audio"|"microphone"|"camera", role:"send"|"play", deviceId|null}]
// Events:    session-event  (listening{port,pin,addrs} | phone_listening{port,code,addrs,url,qr_svg} | connecting | reconnecting{attempt}
//                            | negotiating{peer,streams} | streaming{peer} | stats{kind,role,level,kbps,packets,lost,buffer_ms,underruns,overruns,fps,width,height}
//                            | preview{kind,jpeg_base64} | warning{message} | error{message} | stopped{reason})
//            discovery-event (found{id,name,addrs,port,streams:[{kind,role}]} | lost{id})
//            tray-stop        (the user chose "Stop streaming" in the tray menu)

'use strict';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];
const KINDS = ['system_audio', 'microphone', 'camera'];
const LABEL = { system_audio: 'sound', microphone: 'microphone', camera: 'webcam' };
const routes = Object.fromEntries(KINDS.map((k) => [k, document.querySelector(`.route[data-kind=${k}]`)]));
const icon = (name, cls = 'i') => `<svg class="${cls}"><use href="#i-${name}"/></svg>`;
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

// ---------------------------------------------------------------------------------------------
// Settings (kept in the webview's storage, which belongs to the app identifier)
// ---------------------------------------------------------------------------------------------

const SETTINGS_KEY = 'crosswire-settings-v2';
const settings = {
  modes: { system_audio: 'send', microphone: 'off', camera: 'off' },
  chosen: {},          // `${kind}:${flow}` -> device id
  addr: '',
  tab: 'nearby',
  theme: 'system',
  keepPin: false, pin: null,
  keepCode: false, code: null,
  startup: 'none',
  closeToTray: true,
  recent: null,        // { addr, pin, name }
};

function loadSettings() {
  try {
    const st = JSON.parse(localStorage.getItem(SETTINGS_KEY) || 'null');
    if (st) { Object.assign(settings, st); return; }
    // First start after a rename: take over the setup saved under an earlier name of the app.
    for (const oldKey of ['patchbay-settings-v2', 'mpc-streamer-settings-v1']) {
      const old = JSON.parse(localStorage.getItem(oldKey) || 'null');
      if (!old) continue;
      if (old.modes) Object.assign(settings.modes, old.modes);
      Object.assign(settings, Object.fromEntries(Object.entries(old).filter(([k]) => k in settings && k !== 'modes')));
      saveSettings();
      return;
    }
  } catch { /* corrupt: start fresh */ }
}
function saveSettings() {
  try { localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings)); } catch { /* not important */ }
}

// ---------------------------------------------------------------------------------------------
// Activity log + toasts
// ---------------------------------------------------------------------------------------------

const LOG_ICON = { info: 'info', ok: 'check', warn: 'alert', error: 'alert' };
let unseen = null; // highest unseen level

function log(text, level = 'info', { toast = level === 'warn' || level === 'error' } = {}) {
  const box = $('log');
  box.querySelector('.empty')?.remove();
  const d = document.createElement('div');
  d.className = 'log-item ' + level;
  d.innerHTML = `${icon(LOG_ICON[level])}<div><time>${new Date().toLocaleTimeString()}</time>${esc(text)}</div>`;
  box.prepend(d);
  while (box.children.length > 80) box.lastChild.remove();
  if ($('activityDrawer').hidden && (level === 'warn' || level === 'error')) {
    if (unseen !== 'error') unseen = level;
    $('activityBadge').hidden = false;
    $('activityBadge').className = 'badge' + (unseen === 'warn' ? ' warn' : '');
  }
  if (toast) showToast(text, level);
}

function showToast(text, level = 'info', ms = 6000) {
  const t = document.createElement('div');
  t.className = 'toast ' + level;
  t.innerHTML = `${icon(LOG_ICON[level])}<p>${esc(text)}</p><button aria-label="Dismiss">${icon('x')}</button>`;
  const close = () => { t.classList.add('out'); setTimeout(() => t.remove(), 200); };
  t.querySelector('button').onclick = close;
  $('toasts').append(t);
  while ($('toasts').children.length > 3) $('toasts').firstChild.remove();
  setTimeout(close, ms);
}

// ---------------------------------------------------------------------------------------------
// Drawers, theme
// ---------------------------------------------------------------------------------------------

function openDrawer(id) {
  closeDrawers();
  $(id).hidden = false;
  $('scrim').hidden = false;
  if (id === 'activityDrawer') { unseen = null; $('activityBadge').hidden = true; }
  if (id === 'settingsDrawer') refreshChecks();
}
function closeDrawers() {
  $('activityDrawer').hidden = true;
  $('settingsDrawer').hidden = true;
  $('scrim').hidden = true;
}
$('activityBtn').onclick = () => openDrawer('activityDrawer');
$('settingsBtn').onclick = () => openDrawer('settingsDrawer');
$('scrim').onclick = closeDrawers;
$$('[data-close]').forEach((b) => (b.onclick = closeDrawers));
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeDrawers(); });
$('clearLogBtn').onclick = () => { $('log').innerHTML = '<p class="empty">Nothing yet.</p>'; };

function applyTheme() {
  if (settings.theme === 'system') document.documentElement.removeAttribute('data-theme');
  else document.documentElement.dataset.theme = settings.theme;
  $$('#themeSeg button').forEach((b) => b.classList.toggle('on', b.dataset.theme === settings.theme));
}
$$('#themeSeg button').forEach((b) => (b.onclick = () => { settings.theme = b.dataset.theme; saveSettings(); applyTheme(); }));

// ---------------------------------------------------------------------------------------------
// Streams (routes) and devices
// ---------------------------------------------------------------------------------------------

const devices = { output: [], input: [], camera: [] };
let vcamInstalled = null;

const modeOf = (kind) => settings.modes[kind];
// Microphone capture reads an input device; a sent webcam reads a camera; a received webcam has no
// device (it is shown here and as the virtual camera); everything else (loopback, playback) uses outputs.
const flowOf = (kind, mode) => {
  if (kind === 'camera') return mode === 'send' ? 'camera' : 'none';
  return kind === 'microphone' && mode === 'send' ? 'input' : 'output';
};
const cableDevice = () => devices.output.find((d) => /cable input/i.test(d.name));

function currentStreams() {
  return KINDS.filter((k) => modeOf(k) !== 'off').map((k) => ({
    kind: k,
    role: modeOf(k),
    deviceId: routes[k].querySelector('.device').value || null,
  }));
}

function subtitle(kind, mode) {
  if (mode === 'off') return { system_audio: 'Headphones & speakers', microphone: 'Your voice', camera: 'Video' }[kind];
  const dev = routes[kind].querySelector('.device');
  const name = dev.selectedOptions[0]?.textContent?.replace(/ \(default\)$/, '') || '';
  if (kind === 'camera' && mode === 'play') return vcamInstalled ? 'Shown here and as "Crosswire Camera"' : 'Shown in this window';
  if (session.active && name) return (mode === 'send' ? 'From ' : 'To ') + name;
  return {
    system_audio: { send: "Send what this PC plays", play: "Play the other side's sound" },
    microphone: { send: 'Send a microphone', play: "Use the other side's microphone" },
    camera: { send: 'Send a webcam' },
  }[kind][mode];
}

function deviceLabel(kind, mode) {
  if (kind === 'system_audio') return mode === 'send' ? 'Capture from' : 'Play on';
  if (kind === 'camera') return 'Camera';
  return mode === 'send' ? 'Microphone' : 'Play into';
}

function hintFor(kind, mode) {
  if (kind === 'system_audio' && mode === 'send') return { text: 'Everything this PC plays on that output is sent. Pick the device your apps play to.' };
  if (kind === 'microphone' && mode === 'play') {
    const cable = cableDevice();
    if (cable) return { html: 'Apps on this PC can use it as a microphone: choose <strong>CABLE Output</strong> as their mic.' };
    return { html: 'To use it as a microphone in apps, install the free <strong>VB-Cable</strong> (vb-audio.com/Cable), then play into <strong>CABLE Input</strong>.', warn: true };
  }
  if (kind === 'camera' && mode === 'play') {
    if (vcamInstalled === false) return { html: 'Shown in this window. Reinstall Crosswire with its installer to also get the <strong>Crosswire Camera</strong> for Teams, Zoom and browsers.', warn: true };
    return { html: 'Shown here, and as the camera <strong>Crosswire Camera</strong> in Teams, Zoom, browsers and the Camera app.' };
  }
  return null;
}

/** Fill one route's device list for its mode, keeping a sensible selection. */
function renderRoute(kind) {
  const r = routes[kind];
  const mode = modeOf(kind);
  const flow = flowOf(kind, mode);
  r.dataset.mode = mode;
  $$('.seg button', r).forEach((b) => {
    b.classList.toggle('on', b.dataset.mode === mode);
    b.setAttribute('aria-checked', b.dataset.mode === mode);
    b.disabled = session.active;
  });
  r.querySelector('.deviceLabel').textContent = deviceLabel(kind, mode);
  const sel = r.querySelector('.device');
  sel.closest('.select').hidden = flow === 'none';
  sel.disabled = session.active;
  const list = flow === 'none' ? [] : devices[flow];
  const signature = JSON.stringify([flow, list.map((d) => [d.id, d.name, d.is_default])]);
  if (sel.dataset.sig !== signature) { // unchanged: leave an open dropdown alone
    sel.dataset.sig = signature;
    const key = `${kind}:${flow}`;
    const previous = settings.chosen[key] ?? sel.value;
    sel.innerHTML = '';
    const def = document.createElement('option');
    def.value = '';
    def.textContent = flow === 'input' ? 'Default microphone' : flow === 'camera' ? 'First camera' : 'Default output';
    sel.append(def);
    for (const d of list) {
      const o = document.createElement('option');
      o.value = d.id;
      o.textContent = d.name + (d.is_default ? ' (default)' : '');
      sel.append(o);
    }
    if ([...sel.options].some((o) => o.value === previous)) sel.value = previous;
    else if (kind === 'microphone' && mode === 'play' && cableDevice()) sel.value = cableDevice().id; // the virtual cable is where a received mic belongs
  }
  const hint = hintFor(kind, mode);
  const h = r.querySelector('.hint');
  h.className = 'hint' + (hint?.warn ? ' warn' : '');
  if (hint?.html) h.innerHTML = hint.html; else h.textContent = hint?.text || '';
  r.querySelector('.route-sub').textContent = subtitle(kind, mode);
}

function renderRoutes() {
  KINDS.forEach(renderRoute);
  // Scenes light up when the streams match them.
  const sig = KINDS.map(modeOf).join(',');
  const scene = { 'play,send,send': 'host', 'send,play,play': settings.tab === 'phone' ? 'phone' : 'vm' }[sig];
  $$('.scene').forEach((b) => { b.classList.toggle('on', b.dataset.scene === scene); b.disabled = session.active; });
  $('routesHint').textContent = session.active
    ? 'Levels for each stream. You can mute one without stopping.'
    : 'Pick a preset, or set each stream yourself.';
  // Missing hardware.
  const missing = new Set();
  for (const k of KINDS) {
    const m = modeOf(k);
    const f = flowOf(k, m);
    if (m === 'off' || f === 'none' || devices[f].length) continue;
    missing.add(f === 'camera' ? 'No camera found for the webcam.' : f === 'input' ? 'No microphone found.'
      : 'No audio output found. Install a virtual audio device such as VB-Cable (vb-audio.com/Cable) and make it the default output in Windows; this updates by itself.');
  }
  $('noDevice').hidden = missing.size === 0;
  $('noDevice').textContent = [...missing].join(' ');
}

function rememberChoice(kind) {
  const m = modeOf(kind);
  if (m === 'off') return;
  const f = flowOf(kind, m);
  if (f !== 'none') settings.chosen[`${kind}:${f}`] = routes[kind].querySelector('.device').value;
  saveSettings();
}

function setModes(system, mic, cam) {
  KINDS.forEach(rememberChoice);
  Object.assign(settings.modes, { system_audio: system, microphone: mic, camera: cam });
  saveSettings();
  renderRoutes();
}

for (const k of KINDS) {
  $$('.seg button', routes[k]).forEach((b) => (b.onclick = () => {
    if (session.active) return;
    rememberChoice(k);
    settings.modes[k] = b.dataset.mode;
    saveSettings();
    renderRoutes();
  }));
  routes[k].querySelector('.device').onchange = () => { rememberChoice(k); renderRoute(k); };
  routes[k].querySelector('.mute-btn').onclick = () => toggleMute(k);
}

$$('.scene').forEach((b) => (b.onclick = () => {
  const s = b.dataset.scene;
  // The right panel follows the set-up: the lending PC dials, the borrowing PC waits (the swap link reverses this).
  if (s === 'host') { setModes('play', 'send', 'send'); selectTab('nearby'); }
  if (s === 'vm') { setModes('send', 'play', 'play'); selectTab('host'); }
  // Phone: its mic and camera arrive here; this PC's sound can go to the phone's headphones.
  if (s === 'phone') { selectTab('phone'); setModes('send', 'play', 'play'); }
}));

async function loadDevices() {
  try {
    const [output, input, cameras] = await Promise.all([
      invoke('list_devices', { flow: 'output' }),
      invoke('list_devices', { flow: 'input' }),
      invoke('list_cameras'),
    ]);
    Object.assign(devices, { output, input, camera: cameras });
    renderRoutes();
  } catch (e) {
    log('Could not list devices: ' + e, 'error');
  }
}

// ---------------------------------------------------------------------------------------------
// Connect panel
// ---------------------------------------------------------------------------------------------

const PANES = {
  nearby: ['Connect to the other PC', 'Pick the PC that is waiting and type the PIN it shows.'],
  host: ['Wait for the other PC', 'The other PC connects to this one with a PIN.'],
  phone: ['Connect your phone', 'Show a QR code here and scan it with the Crosswire app.'],
};
// One pane at a time, chosen by the set-up (settings.tab keeps its old name so saved settings carry over).
function selectTab(tab) {
  if (!PANES[tab]) tab = 'nearby';
  settings.tab = tab;
  saveSettings();
  for (const t in PANES) $('tab-' + t).hidden = t !== tab;
  [$('paneTitle').textContent, $('paneHint').textContent] = PANES[tab];
  renderRoutes();
}
$$('.swap').forEach((b) => (b.onclick = () => selectTab(b.dataset.pane)));

const peers = new Map();
function describeStreams(streams) {
  return (streams ?? []).map((s) => `${s.role === 'send' ? 'sends' : 'plays'} ${LABEL[s.kind]}`).join(' · ');
}
function renderPeers() {
  const box = $('peers');
  box.innerHTML = '';
  if (peers.size === 0) {
    box.innerHTML = '<p class="peers-empty">No other PCs running Crosswire found yet. If yours does not appear, type its address below.</p>';
    return;
  }
  const current = $('addr').value.trim();
  for (const p of peers.values()) {
    const addr = `${p.addrs[0] ?? ''}:${p.port}`;
    const b = document.createElement('button');
    b.className = 'peer' + (current === addr ? ' on' : '');
    const last = settings.recent && settings.recent.name === p.name;
    b.innerHTML = `<span class="peer-avatar"><img src="art/dev-pc.svg" alt=""></span>
      <span class="peer-text"><strong>${esc(p.name)}</strong><small>${esc(describeStreams(p.streams) || p.addrs.join(', '))}</small></span>
      ${last ? '<span class="peer-tag">Last used</span>' : ''}`;
    b.onclick = () => {
      $('addr').value = addr;
      settings.addr = addr;
      saveSettings();
      if (p.streams?.length) {
        // Mirror the peer: where it sends we play and vice versa; the rest stays off.
        const mode = (kind) => {
          const s = p.streams.find((x) => x.kind === kind);
          return s ? (s.role === 'send' ? 'play' : 'send') : 'off';
        };
        setModes(mode('system_audio'), mode('microphone'), mode('camera'));
      }
      if (last && settings.recent.pin) $('pin').value = settings.recent.pin;
      renderPeers();
      $('pin').focus();
    };
    box.append(b);
  }
}

function renderRecent() {
  const r = settings.recent;
  $('recent').hidden = !r;
  if (!r) return;
  $('recentName').textContent = r.name;
  $('recentAddr').textContent = r.addr;
}

$('addr').addEventListener('input', () => { settings.addr = $('addr').value.trim(); saveSettings(); renderPeers(); });
$('pin').addEventListener('input', () => { $('pin').value = $('pin').value.replace(/\D/g, '').slice(0, 6); });
$('pin').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('connectBtn').click(); });

// ---------------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------------

const session = {
  active: false,
  kind: null,       // 'listen' | 'phone' | 'connect'
  phase: 'idle',
  peer: '',
  addr: '', pin: '',
  since: null,      // streaming since (ms)
  muted: {},
  totals: {},       // kind -> last stats
  quality: [],      // recent "trouble" flags
};

function setPill(tone, text) {
  const p = $('pill');
  p.dataset.tone = tone;
  $('pillText').textContent = text;
  invoke('set_tray_status', { text }).catch(() => {});
}

function setState(text, cls = '', detail = '') {
  $('state').textContent = text;
  $('state').className = 'state ' + cls;
  $('detail').textContent = detail;
}

function begin(kind) {
  closeDrawers();
  $('lastError').hidden = true;
  Object.assign(session, { active: true, kind, phase: 'starting', peer: '', since: null, muted: {}, totals: {}, quality: [] });
  document.body.classList.add('session');
  document.body.classList.remove('live');
  $('connectView').hidden = true;
  $('sessionView').hidden = false;
  $('pinBox').hidden = $('phoneBox').hidden = true;
  $('liveGrid').hidden = true;
  $('peerAvatar').innerHTML = `<img src="art/${kind === 'phone' ? 'dev-phone' : 'dev-pc'}.svg" alt="">`;
  for (const k of KINDS) {
    routes[k].querySelector('.route-live').hidden = true;
    routes[k].classList.remove('muted');
    setMuteButton(k, false);
  }
  clearPreview();
  setState('Starting...');
  setPill('wait', 'Starting');
  renderRoutes();
}

function end() {
  Object.assign(session, { active: false, phase: 'idle', since: null });
  document.body.classList.remove('session', 'live');
  $('connectView').hidden = false;
  $('sessionView').hidden = true;
  $('pillTimer').textContent = '';
  for (const k of KINDS) routes[k].querySelector('.route-live').hidden = true;
  clearPreview();
  renderRoutes();
  renderRecent();
  renderPeers();
}

function goLive(peer) {
  session.phase = 'live';
  session.peer = peer;
  if (!session.since) session.since = Date.now();
  document.body.classList.add('live');
  $('pinBox').hidden = $('phoneBox').hidden = true;
  $('liveGrid').hidden = false;
  setState('Streaming', 'ok', 'Connected to ' + peer);
  setPill('live', 'Live with ' + peer);
  if (session.kind === 'connect') {
    settings.recent = { addr: session.addr, pin: session.pin, name: peer };
    saveSettings();
  }
  renderRoutes();
}

function backToWaiting() {
  session.phase = 'waiting';
  session.since = null;
  document.body.classList.remove('live');
  $('liveGrid').hidden = true;
  $('pillTimer').textContent = '';
  for (const k of KINDS) routes[k].querySelector('.route-live').hidden = true;
  clearPreview();
}

function fmtDuration(ms) {
  const s = Math.floor(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}
setInterval(() => {
  if (!session.since) return;
  const t = fmtDuration(Date.now() - session.since);
  $('pillTimer').textContent = t;
  $('liveTime').textContent = t;
}, 1000);

function fail(e) {
  end();
  showError(String(e));
}
function showError(message) {
  $('lastError').hidden = false;
  $('lastError').textContent = message;
  setPill('err', 'Problem');
  log(message, 'error');
}

async function startListen() {
  const streams = currentStreams();
  if (!streams.length) return log('Switch at least one stream to Send or Receive first.', 'warn');
  begin('listen');
  try { await invoke('start_listen', { streams, pin: settings.keepPin ? settings.pin : null }); } catch (e) { fail(e); }
}
async function startPhone() {
  const streams = currentStreams();
  if (!streams.length) return log('Switch at least one stream to Send or Receive first (or pick the Phone setup).', 'warn');
  begin('phone');
  try { await invoke('start_phone', { streams, code: settings.keepCode ? settings.code : null }); } catch (e) { fail(e); }
}
async function startConnect(addr, pin) {
  const streams = currentStreams();
  if (!streams.length) return log('Switch at least one stream to Send or Receive first.', 'warn');
  if (!addr) { $('addr').focus(); return log('Pick a PC from the list or type its address.', 'warn'); }
  if (!/^\d{6}$/.test(pin)) { $('pin').focus(); return log('Type the 6-digit PIN the other PC shows.', 'warn'); }
  begin('connect');
  Object.assign(session, { addr, pin });
  setState('Connecting...', '', addr);
  setPill('wait', 'Connecting');
  try { await invoke('start_connect', { streams, addr, pin }); } catch (e) { fail(e); }
}

$('listenBtn').onclick = startListen;
$('phoneBtn').onclick = startPhone;
$('connectBtn').onclick = () => startConnect($('addr').value.trim(), $('pin').value.trim());
$('recentBtn').onclick = () => {
  const r = settings.recent;
  $('addr').value = r.addr;
  $('pin').value = r.pin;
  startConnect(r.addr, r.pin);
};
$('stopBtn').onclick = () => invoke('stop_session');
$('copyPinBtn').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('pinValue').textContent);
    $('copyPinBtn').innerHTML = `${icon('check')}Copied`;
    setTimeout(() => ($('copyPinBtn').innerHTML = `${icon('copy')}Copy PIN`), 1500);
  } catch { /* clipboard unavailable */ }
};

// Mute
function setMuteButton(kind, muted) {
  const b = routes[kind].querySelector('.mute-btn');
  b.setAttribute('aria-pressed', muted);
  const mode = modeOf(kind);
  const names = {
    system_audio: [mode === 'send' ? 'Mute (send silence)' : 'Mute here', 'volume', 'volume-off'],
    microphone: [mode === 'send' ? 'Mute microphone' : 'Mute here', 'mic', 'mic-off'],
    camera: ['Turn camera off (send black)', 'video', 'video-off'],
  }[kind];
  b.title = muted ? 'Unmute' : names[0];
  b.innerHTML = icon(muted ? names[2] : names[1]);
  routes[kind].classList.toggle('muted', muted);
}
async function toggleMute(kind) {
  const muted = !session.muted[kind];
  try {
    await invoke('set_muted', { kind, muted });
    session.muted[kind] = muted;
    setMuteButton(kind, muted);
  } catch (e) { log('Could not mute: ' + e, 'warn'); }
}

// Live stats per route
function fmt(n, d = 0) { return Number(n).toFixed(d); }
function chip(text, bad = false) { return `<span class="chip${bad ? ' bad' : ''}">${esc(text)}</span>`; }

function renderStats(s) {
  const r = routes[s.kind];
  if (!r) return;
  const prev = session.totals[s.kind];
  session.totals[s.kind] = s;
  const live = r.querySelector('.route-live');
  if (live.hidden) { live.hidden = false; setMuteButton(s.kind, !!session.muted[s.kind]); }
  // Camera received: no mute (nothing to mute on this side).
  r.querySelector('.mute-btn').hidden = s.kind === 'camera' && s.role === 'play';
  const newLost = prev ? s.lost - prev.lost : 0;
  const newUnder = prev ? s.underruns - prev.underruns : 0;
  if (s.role === 'play') session.quality.push(newLost > 2 || newUnder > 0);
  let chips = '';
  if (s.kind === 'camera') {
    chips += chip(`${s.width}×${s.height}`) + chip(`${fmt(s.fps)} fps`) + chip(`${fmt(s.kbps)} kbps`);
    if (s.role === 'play') chips += chip(`${fmt(s.buffer_ms)} ms delay`, s.buffer_ms > 300);
    $('videoBadge').textContent = s.role === 'play' ? `${s.width}×${s.height} · ${fmt(s.fps)} fps` : '';
  } else {
    r.querySelector('.meter').style.setProperty('--level', (session.muted[s.kind] ? 0 : Math.min(100, Math.round(Math.sqrt(s.level) * 100))) + '%');
    chips += chip(`${fmt(s.kbps)} kbps`);
    if (s.role === 'play') chips += chip(`${fmt(s.buffer_ms)} ms buffer`, s.buffer_ms > 200) + (s.lost ? chip(`${s.lost} lost`, newLost > 2) : '');
  }
  r.querySelector('.chips').innerHTML = chips;
  renderRoute(s.kind);
  // Summary tiles
  const total = Object.values(session.totals).reduce((a, x) => a + x.kbps, 0);
  $('liveRate').textContent = total >= 1000 ? `${fmt(total / 1000, 1)} Mbps` : `${fmt(total)} kbps`;
  session.quality = session.quality.slice(-20);
  const troubles = session.quality.filter(Boolean).length;
  const q = $('liveQuality');
  q.textContent = troubles === 0 ? 'Excellent' : troubles < 4 ? 'Good' : 'Unstable';
  q.className = troubles < 4 ? 'good' : 'bad';
}

// Received video: decode off the main path and draw only the newest frame on the display's own clock.
const previewCanvas = $('preview');
const previewCtx = previewCanvas.getContext('2d');
let latestFrame = null;
let drawQueued = false;

function drawPreview() {
  drawQueued = false;
  if (!latestFrame) return;
  if (previewCanvas.width !== latestFrame.width || previewCanvas.height !== latestFrame.height) {
    previewCanvas.width = latestFrame.width;
    previewCanvas.height = latestFrame.height;
  }
  previewCtx.drawImage(latestFrame, 0, 0);
  $('videoBox').hidden = false;
}
function showPreview(b64) {
  // Tell the app we have taken this frame, so it only sends as fast as we can show them.
  const ack = () => invoke('preview_ack').catch(() => {});
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  createImageBitmap(new Blob([bytes], { type: 'image/jpeg' })).then((bmp) => {
    latestFrame?.close();
    latestFrame = bmp;
    if (!drawQueued) { drawQueued = true; requestAnimationFrame(drawPreview); }
  }).catch(() => {}).finally(ack);
}
function clearPreview() {
  latestFrame?.close();
  latestFrame = null;
  $('videoBox').hidden = true;
  $('videoBadge').textContent = '';
}

function addrChips(addrs, port) {
  return addrs.map((a) => `<span>${esc(a)}:${port}</span>`).join('');
}

listen('session-event', ({ payload: ev }) => {
  switch (ev.type) {
    case 'listening':
      if (session.phase === 'live') backToWaiting();
      session.phase = 'waiting';
      setState('Waiting for the other PC', '', 'On the other PC choose this one and type the PIN');
      setPill('wait', 'Waiting for a PC');
      $('pinBox').hidden = false;
      $('pinValue').innerHTML = [...ev.pin].map((d) => `<span>${esc(d)}</span>`).join('');
      $('pinAddr').innerHTML = addrChips(ev.addrs, ev.port);
      if (settings.keepPin && settings.pin !== ev.pin) { settings.pin = ev.pin; saveSettings(); renderSecretsInfo(); }
      break;
    case 'phone_listening':
      if (session.phase === 'live') backToWaiting();
      session.phase = 'waiting';
      setState('Waiting for your phone', '', 'Scan the QR code with the Crosswire app');
      setPill('wait', 'Waiting for the phone');
      $('phoneBox').hidden = false;
      $('phoneQr').innerHTML = ev.qr_svg;
      $('phoneCode').textContent = ev.code;
      $('phoneAddr').innerHTML = addrChips(ev.addrs, ev.port);
      if (settings.keepCode && settings.code !== ev.code) { settings.code = ev.code; saveSettings(); renderSecretsInfo(); }
      break;
    case 'connecting':
      setState('Connecting...', '', session.addr);
      setPill('wait', 'Connecting');
      break;
    case 'reconnecting':
      if (session.phase === 'live') backToWaiting();
      session.phase = 'reconnecting';
      setState('Reconnecting...', 'warn', `The connection dropped. Trying again (${ev.attempt})`);
      setPill('wait', 'Reconnecting');
      break;
    case 'negotiating': {
      const what = ev.streams.map((s) => `${s.role === 'send' ? 'send' : 'receive'} ${LABEL[s.kind]}`).join(', ');
      setState('Pairing with ' + ev.peer, '', what);
      $('pinBox').hidden = $('phoneBox').hidden = true;
      break;
    }
    case 'streaming':
      goLive(ev.peer);
      log(`Streaming with ${ev.peer}`, 'ok', { toast: false });
      break;
    case 'stats': renderStats(ev); break;
    case 'preview': showPreview(ev.jpeg_base64); break;
    case 'warning':
      // Virtual camera progress notes are information, not problems (only "cannot reach" is one).
      if (/^Virtual camera:/.test(ev.message) && !/cannot/.test(ev.message)) log(ev.message, 'info', { toast: false });
      else log(ev.message, 'warn');
      break;
    case 'error':
      session.error = ev.message;
      setState('Problem', 'err', ev.message);
      break;
    case 'stopped': {
      const err = session.error;
      session.error = null;
      end();
      if (err) showError(err);
      else {
        setPill('idle', 'Ready');
        if (ev.reason === 'session ended') log('The other side ended the session.', 'info', { toast: true });
        else if (ev.reason && ev.reason !== 'stopped') log(ev.reason, 'info', { toast: true });
      }
      break;
    }
  }
});

listen('discovery-event', ({ payload: ev }) => {
  if (ev.type === 'found') peers.set(ev.id, ev);
  else peers.delete(ev.id);
  renderPeers();
});

// ---------------------------------------------------------------------------------------------
// Settings drawer
// ---------------------------------------------------------------------------------------------

function renderSecretsInfo() {
  $('keepPin').checked = $('keepPinQuick').checked = settings.keepPin;
  $('keepCode').checked = $('keepCodeQuick').checked = settings.keepCode;
  $('keepPinInfo').textContent = settings.keepPin
    ? (settings.pin ? `Always ${settings.pin}` : 'Chosen the next time you start waiting')
    : 'A new PIN every time you start waiting';
  $('keepCodeInfo').textContent = settings.keepCode
    ? (settings.code ? `Always ${settings.code}` : 'Chosen the next time you show the QR code')
    : 'A new code every time you show the QR code';
}
function setKeepPin(on) { settings.keepPin = on; if (!on) settings.pin = null; saveSettings(); renderSecretsInfo(); }
function setKeepCode(on) { settings.keepCode = on; if (!on) settings.code = null; saveSettings(); renderSecretsInfo(); }
$('keepPin').onchange = (e) => setKeepPin(e.target.checked);
$('keepPinQuick').onchange = (e) => setKeepPin(e.target.checked);
$('keepCode').onchange = (e) => setKeepCode(e.target.checked);
$('keepCodeQuick').onchange = (e) => setKeepCode(e.target.checked);
$('newSecretsBtn').onclick = () => {
  settings.pin = null; settings.code = null; saveSettings(); renderSecretsInfo();
  showToast('A new PIN and code will be made the next time you start waiting.', 'ok', 4000);
};

function renderStartupNote() {
  const n = $('startupNote');
  if (settings.startup === 'connect' && !settings.recent) n.textContent = 'Connect to the other PC once; Crosswire then reconnects to it at start-up.';
  else if (settings.startup === 'connect' && settings.recent) n.textContent = `Reconnects to ${settings.recent.name}. For this to keep working, turn on "Keep the same PIN" on ${settings.recent.name}.`;
  else if (settings.startup === 'listen' && !settings.keepPin) n.textContent = 'Tip: turn on "Keep the same PIN" so the other PC can reconnect without you.';
  else if (settings.startup === 'phone' && !settings.keepCode) n.textContent = 'Tip: turn on "Keep the same phone code" so the phone can reconnect with one tap.';
  else n.textContent = '';
}
$('startupAction').onchange = (e) => { settings.startup = e.target.value; saveSettings(); renderStartupNote(); };
$('closeToTray').onchange = (e) => { settings.closeToTray = e.target.checked; saveSettings(); invoke('set_close_to_tray', { on: settings.closeToTray }).catch(() => {}); };
$('launchAtLogin').onchange = async (e) => {
  try { await invoke('set_launch_at_login', { on: e.target.checked }); }
  catch (err) { e.target.checked = !e.target.checked; log('Could not change start-up: ' + err, 'warn'); }
};

function setCheck(row, ok, text) {
  $(row).className = 'check-row ' + (ok ? 'ok' : 'warn');
  $(row).querySelector('small').textContent = text;
}
async function refreshChecks() {
  setCheck('vcamRow', vcamInstalled, vcamInstalled ? 'Installed: received video appears as "Crosswire Camera"' : 'Not installed: reinstall Crosswire with its installer');
  const cable = cableDevice();
  setCheck('cableRow', !!cable, cable ? 'Found: a received microphone can be used by apps' : 'Not found: optional, from vb-audio.com/Cable');
  try { $('launchAtLogin').checked = await invoke('get_launch_at_login'); } catch { /* ignore */ }
  refreshFirewall();
}

async function refreshFirewall() {
  try {
    const st = await invoke('firewall_status');
    $('firewallBanner').hidden = st.ok;
    setCheck('fwRow', st.ok, st.ok ? 'Other devices can connect' : 'Blocks incoming connections');
    $('fwFixBtn').hidden = st.ok;
  } catch { /* backend without the check */ }
}
async function fixFirewall() {
  try {
    await invoke('fix_firewall');
    log('Firewall updated: other devices can now connect.', 'ok', { toast: true });
  } catch (e) { log('Firewall not changed: ' + e, 'warn'); }
  refreshFirewall();
}
$('fixFirewallBtn').onclick = fixFirewall;
$('fwFixBtn').onclick = fixFirewall;

// ---------------------------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------------------------

(async function init() {
  loadSettings();
  applyTheme();
  $('addr').value = settings.addr || '';
  $('startupAction').value = settings.startup;
  $('closeToTray').checked = settings.closeToTray;
  invoke('set_close_to_tray', { on: settings.closeToTray }).catch(() => {});
  renderSecretsInfo();
  renderStartupNote();
  selectTab(settings.tab || 'nearby');
  renderRecent();
  renderPeers();
  invoke('device_name').then((n) => ($('deviceName').textContent = n)).catch(() => {});
  window.__TAURI__.app?.getVersion?.().then((v) => ($('version').textContent = 'v' + v)).catch(() => {});
  try { vcamInstalled = await invoke('virtual_camera_installed'); } catch { vcamInstalled = null; }
  refreshFirewall();
  await loadDevices();
  // Pick up devices that appear/disappear (e.g. after installing VB-Cable), but never mid-session.
  setInterval(() => { if (!session.active) loadDevices(); }, 3000);
  try { await invoke('start_discovery'); } catch (e) { log('Network discovery unavailable: ' + e, 'warn'); }
  setPill('idle', 'Ready');

  // Automatic start (Settings > Start-up).
  if (settings.startup === 'listen') startListen();
  else if (settings.startup === 'phone') startPhone();
  else if (settings.startup === 'connect' && settings.recent) {
    $('addr').value = settings.recent.addr;
    startConnect(settings.recent.addr, settings.recent.pin);
  }
})();
