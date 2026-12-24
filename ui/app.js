// Crosswire desktop UI: plain JS on top of Tauri's global API.
//
// Commands:  list_devices{flow:"output"|"input"}, list_cameras, list_audio_apps, virtual_camera_installed, virtual_machine,
//            firewall_status, fix_firewall, device_name, cable_setup_available, install_cable,
//            start_listen{streams,pin?}, start_phone{streams,code?}, start_connect{streams,addr,pin}, stop_session,
//            set_muted{kind,muted}, set_device{kind,deviceId}, set_volume{kind,percent}, set_latency_mode{smooth},
//            set_mic_processing{denoise,autoLevel}, start_mic_test{deviceId}, stop_mic_test, preview_ack, start_discovery,
//            newest_release -> {version,newer}, open_release_page, open_website,
//            set_mini{wanted,always}, show_main, fit_window{width,height}, grow_window{height} -> changed, set_lip_sync{on}, test_sound, request_update, run_update{path},
//            network_check{ip}, peer_mac{ip}, wake_pc{mac}, mic_users{device}, set_tray_menu{menu:{pcs:[{id,name}],live,micMuted}},
//            service_status, set_service{on,streams,pin},
//            set_follow{on,hearAll,onlyInFront}, add_connection{streams,addr,pin,name} -> id, stop_connection{id},
//            pick_window{peer} (peer "" stops waiting), forget_window{peer}, follow_state,
//            set_close_to_tray{on}, set_tray_status{text}, launched_in_background, get_launch_at_login, set_launch_at_login{on}
//            streams = [{kind:"system_audio"|"microphone"|"camera", role:"send"|"play", deviceId|null, quality?}]
//            quality: "720p"|"1080p" (sent webcam), "standard"|"high"|"max" (sent sound)
// Events:    session-event  (listening{port,pin,addrs} | phone_listening{port,code,addrs,url,qr_svg} | connecting | reconnecting{attempt}
//                            | negotiating{peer,streams,pairing_code,peer_id,update,test_sound} | streaming{peer}
//                            | update_progress{received,total} | update_ready{path,version}
//                            | stats{kind,role,level,kbps,packets,lost,buffer_ms,underruns,overruns,fps,width,height,delay_ms,delay,encoder}
//                            | preview{kind,jpeg_base64} | warning{message} | error{message} | stopped{reason})
//            discovery-event (found{id,name,addrs,port,streams:[{kind,role}]} | lost{id})
//            mic-level (0..1) | mic-test-problem (message)   while the microphone test runs
//            mini-action      ({action: hello|mute|stop|open|dismiss, kind?}) from the mini window, which gets mini-state
//            tray-stop        (the user chose "Stop streaming" in the tray menu)
//            tray-action      ({action: connect|mute|unmute, id?}) from the tray menu
//            photo            ({path, copied, error}) a photo from the phone was saved and/or put on the clipboard
//            follow-state     ({on, conns:[{id, name, state, linked, front, picking}]}) the PCs connected at once (id 0: the
//                             main session) and which one is in front
//            follow-note      ({level, message}) a problem with one of the extra connections

'use strict';

const { invoke } = window.__TAURI__.core;
const { listen, emitTo } = window.__TAURI__.event;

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
  recent: null,        // before saved PCs: { addr, pin, name } of the last PC (carried over into `saved`)
  saved: [],           // [{ id, name, peer, addr, pin, modes, chosen, last }] newest first
  startupId: null,     // the saved PC to connect to at start-up
  mini: 'hidden',      // mini window: 'hidden' (when the main window is out of sight) | 'always' | 'never'
  latency: 'low',      // 'low' | 'smooth'
  denoise: false, autoLevel: false,
  volume: { system_audio: 100, microphone: 100 },
  quality: '720p',
  soundQuality: 'standard', // sent sound: 'standard' | 'high' | 'max'
  lipSync: true,
  follow: false,             // "Follow the window in front": several PCs at once
  followHearAll: false,
  followOnlyFront: false,
  checkUpdates: true,        // look for a newer release on GitHub at start
  hiddenRelease: null,       // the version whose notice was closed
};

/** Returns true when nothing was saved before (the first start of Crosswire on this PC). */
function loadSettings() {
  try {
    const st = JSON.parse(localStorage.getItem(SETTINGS_KEY) || 'null');
    if (st) { Object.assign(settings, st); migrateRecent(); return false; }
    // First start after a rename: take over the setup saved under an earlier name of the app.
    for (const oldKey of ['patchbay-settings-v2', 'mpc-streamer-settings-v1']) {
      const old = JSON.parse(localStorage.getItem(oldKey) || 'null');
      if (!old) continue;
      if (old.modes) Object.assign(settings.modes, old.modes);
      Object.assign(settings, Object.fromEntries(Object.entries(old).filter(([k]) => k in settings && k !== 'modes')));
      migrateRecent();
      saveSettings();
      return false;
    }
  } catch { /* corrupt: start fresh */ }
  return true;
}
// The single "last connected" PC of earlier versions becomes the first saved PC.
function migrateRecent() {
  if (!Array.isArray(settings.saved)) settings.saved = [];
  const r = settings.recent;
  if (r && !settings.saved.length) {
    settings.saved.push({ id: newId(), name: r.name, peer: r.name, addr: r.addr, pin: r.pin, modes: { ...settings.modes }, chosen: {}, last: Date.now() });
    if (settings.startup === 'connect') settings.startupId = settings.saved[0].id;
  }
  settings.recent = null;
}
const newId = () => Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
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
let audioApps = [];      // apps playing sound, for "Just one app" (sent sound)
let vcamInstalled = null;
// The installer ships VB-Audio's VB-CABLE package; the app can start its setup (not in a development build).
let cableSetup = false;
const CABLE_BTN = '<button class="btn small hint-btn" data-install-cable>Install VB-CABLE</button>';
const APP_PREFIX = 'app:';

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
    ...(k === 'camera' && modeOf(k) === 'send' ? { quality: settings.quality } : {}),
    ...(k === 'system_audio' && modeOf(k) === 'send' ? { quality: settings.soundQuality } : {}),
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

/** The name of the device picked for a stream (without "(default)"), or the Windows default's name. */
function pickedName(kind) {
  const sel = routes[kind].querySelector('.device');
  if (sel.value) return sel.selectedOptions[0]?.textContent?.replace(/ \(default\)$/, '') || '';
  const mode = modeOf(kind);
  const flow = flowOf(kind, mode);
  return (devices[flow] || []).find((d) => d.is_default)?.name || '';
}
// Windows names a Bluetooth headset's call mode "Hands-Free" (e.g. "Headset (... Hands-Free AG Audio)").
const HANDS_FREE = /hands[- ]?free/i;

function hintFor(kind, mode) {
  if (kind === 'system_audio' && mode !== 'off' && HANDS_FREE.test(pickedName(kind))) {
    return { text: "This is a Bluetooth headset's call mode (Hands-Free): mono, phone-call quality. Pick the same headphones without \"Hands-Free\" for full sound.", warn: true };
  }
  if (kind === 'microphone' && mode === 'send' && HANDS_FREE.test(pickedName(kind))) {
    return { text: "A Bluetooth headset's microphone puts the headset in call mode (Hands-Free): mono, phone-call quality sound while it is used. A USB or built-in microphone keeps the headphones at full quality.", warn: true };
  }
  if (kind === 'system_audio' && mode === 'send') {
    if (routes.system_audio.querySelector('.device').value.startsWith(APP_PREFIX)) return { text: "Sends only this app's sound; everything else stays on this PC. While it is closed, silence is sent." };
    return { text: 'Sends everything played on that output: pick the one your apps use, or just one app.' };
  }
  if (kind === 'microphone' && mode === 'play') {
    const cable = cableDevice();
    if (cable) return { html: 'In apps, choose <strong>CABLE Output</strong> as the microphone.' };
    if (cableSetup) return { html: 'To use it as a microphone in apps, add the free virtual cable <strong>VB-CABLE</strong> by VB-Audio, then play into <strong>CABLE Input</strong>.' + CABLE_BTN, warn: true };
    return { html: 'To use it as a microphone in apps, install the free <strong>VB-CABLE</strong> (vb-cable.com), then play into <strong>CABLE Input</strong>.', warn: true };
  }
  if (kind === 'camera' && mode === 'play') {
    if (vcamInstalled === false) return { html: 'Shown in this window. Reinstall Crosswire with its installer to also get the <strong>Crosswire Camera</strong> for Teams, Zoom and browsers.', warn: true };
    return { html: 'Pick <strong>Crosswire Camera</strong> in Teams, Zoom or a browser.' };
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
  const list = flow === 'none' ? [] : devices[flow];
  // Sent sound can also come from one app (a bonus next to the whole output, which stays the default).
  const withApps = kind === 'system_audio' && mode === 'send';
  const key = `${kind}:${flow}`;
  const apps = withApps ? [...audioApps] : [];
  const wantedApp = settings.chosen[key];
  if (withApps && wantedApp?.startsWith(APP_PREFIX) && !apps.some((a) => a.id === wantedApp)) {
    apps.push({ id: wantedApp, name: wantedApp.slice(APP_PREFIX.length).replace(/\.exe$/i, ''), active: false, closed: true });
  }
  const signature = JSON.stringify([flow, list.map((d) => [d.id, d.name, d.is_default]), apps.map((a) => [a.id, a.name, a.closed])]);
  if (sel.dataset.sig !== signature) { // unchanged: leave an open dropdown alone
    sel.dataset.sig = signature;
    const previous = settings.chosen[key] ?? sel.value;
    sel.innerHTML = '';
    // Audio can follow the Windows default; a camera is always a named one (the list puts webcams first).
    if (flow !== 'camera') {
      const def = document.createElement('option');
      def.value = '';
      def.textContent = flow === 'input' ? 'Default microphone' : 'Default output';
      sel.append(def);
    }
    for (const d of list) {
      const o = document.createElement('option');
      o.value = d.id;
      o.textContent = d.name + (d.is_default ? ' (default)' : '');
      sel.append(o);
    }
    if (apps.length) {
      const g = document.createElement('optgroup');
      g.label = 'Just one app';
      for (const a of apps) {
        const o = document.createElement('option');
        o.value = a.id;
        o.textContent = a.name + (a.closed ? ' (not running)' : '');
        g.append(o);
      }
      sel.append(g);
    }
    // A received microphone belongs in the virtual cable, unless a device was chosen for it before.
    if (kind === 'microphone' && mode === 'play' && settings.chosen[key] === undefined && cableDevice()) sel.value = cableDevice().id;
    else if ([...sel.options].some((o) => o.value === previous)) sel.value = previous;
  }
  const hint = hintFor(kind, mode);
  const h = r.querySelector('.hint');
  h.className = 'hint' + (hint?.warn ? ' warn' : '');
  if (hint?.html) h.innerHTML = hint.html; else h.textContent = hint?.text || '';
  r.querySelector('.route-sub').textContent = subtitle(kind, mode);
  // Extras: microphone tools and webcam quality only where we send; the volume only where we play.
  if (kind === 'microphone') {
    $('micTools').hidden = mode !== 'send';
    $('micTestBtn').disabled = session.active;
    if (mode !== 'send' || session.active) stopMicTest();
  }
  if (kind === 'camera') {
    r.querySelector('.quality-row').hidden = mode !== 'send';
    $('quality').disabled = session.active;
  }
  if (kind === 'system_audio') {
    r.querySelector('.quality-row').hidden = mode !== 'send';
    $('soundQuality').disabled = session.active;
  }
  const vol = r.querySelector('.volume');
  if (vol) vol.hidden = mode !== 'play';
}

function renderRoutes() {
  KINDS.forEach(renderRoute);
  // Scenes light up when the streams match them.
  const sig = KINDS.map(modeOf).join(',');
  const scene = { 'play,send,send': 'host', 'send,play,play': settings.tab === 'phone' ? 'phone' : 'vm' }[sig];
  $$('.scene').forEach((b) => { b.classList.toggle('on', b.dataset.scene === scene); b.disabled = session.active; });
  $('routesHint').textContent = session.active
    ? 'Levels for each stream. You can mute one without stopping.'
    : 'Set each stream yourself, or pick a set-up above.';
  // Missing hardware.
  const missing = new Set();
  for (const k of KINDS) {
    const m = modeOf(k);
    const f = flowOf(k, m);
    if (m === 'off' || f === 'none' || devices[f].length) continue;
    missing.add(f === 'camera' ? 'No camera found for the webcam.' : f === 'input' ? 'No microphone found.'
      : cableSetup ? 'No audio output found. Install the virtual cable VB-CABLE by VB-Audio to get one; this updates by itself.'
      : 'No audio output found. Install a virtual audio device such as VB-CABLE (vb-cable.com) and make it the default output in Windows; this updates by itself.');
  }
  $('noDevice').hidden = missing.size === 0;
  $('noDevice').innerHTML = esc([...missing].join(' ')) + (cableSetup && [...missing].some((m) => m.includes('VB-CABLE')) ? CABLE_BTN : '');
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
  routes[k].querySelector('.device').onchange = (e) => {
    rememberChoice(k);
    renderRoute(k);
    // While streaming the stream moves to the new device straight away, without reconnecting.
    if (session.active) {
      invoke('set_device', { kind: k, deviceId: e.target.value || null })
        .then(() => log(`Now using ${e.target.selectedOptions[0]?.textContent.replace(/ \(default\)$/, '') || 'the default device'} for the ${LABEL[k]}.`, 'info'))
        .catch((err) => log(`Could not change the device: ${err}`, 'warn'));
    }
  };
  routes[k].querySelector('.mute-btn').onclick = () => toggleMute(k);
  const vol = routes[k].querySelector('.volume');
  if (vol) {
    vol.value = settings.volume[k] ?? 100;
    vol.oninput = () => {
      settings.volume[k] = Number(vol.value);
      vol.title = `Volume here: ${vol.value} %`;
      invoke('set_volume', { kind: k, percent: Number(vol.value) }).catch(() => {});
    };
    vol.onchange = saveSettings;
    vol.title = `Volume here: ${vol.value} %`;
  }
}
$('quality').onchange = (e) => { settings.quality = e.target.value; saveSettings(); };
$('soundQuality').onchange = (e) => { settings.soundQuality = e.target.value; saveSettings(); };

// Microphone: noise reduction, even volume, and a test that shows the level without connecting.
function applyMicProcessing() {
  invoke('set_mic_processing', { denoise: settings.denoise, autoLevel: settings.autoLevel }).catch(() => {});
}
$('denoise').onchange = (e) => { settings.denoise = e.target.checked; saveSettings(); applyMicProcessing(); };
$('autoLevel').onchange = (e) => { settings.autoLevel = e.target.checked; saveSettings(); applyMicProcessing(); };
let micTesting = false;
function stopMicTest() {
  if (!micTesting) return;
  micTesting = false;
  invoke('stop_mic_test').catch(() => {});
  $('micTest').hidden = true;
  $('micTestBtn').innerHTML = `${icon('mic')}Test`;
  $('micTestBtn').setAttribute('aria-pressed', 'false');
}
async function startMicTest() {
  try {
    await invoke('start_mic_test', { deviceId: routes.microphone.querySelector('.device').value || null });
    micTesting = true;
    $('micTest').hidden = false;
    $('micTest').querySelector('.meter').style.setProperty('--level', '0%');
    $('micTestBtn').innerHTML = `${icon('x')}Stop test`;
    $('micTestBtn').setAttribute('aria-pressed', 'true');
  } catch (e) { log('Could not test the microphone: ' + e, 'warn'); }
}
$('micTestBtn').onclick = () => (micTesting ? stopMicTest() : startMicTest());
listen('mic-level', ({ payload }) => {
  if (micTesting) $('micTest').querySelector('.meter').style.setProperty('--level', Math.min(100, Math.round(Math.sqrt(payload) * 100)) + '%');
});
listen('mic-test-problem', ({ payload }) => { log(payload, 'warn'); stopMicTest(); });
routes.microphone.querySelector('.device').addEventListener('change', () => {
  if (micTesting && !session.active) { stopMicTest(); startMicTest(); } // test the newly picked microphone
});

$$('.scene').forEach((b) => (b.onclick = () => {
  const s = b.dataset.scene;
  // The right panel follows the set-up: the lending PC dials, the borrowing PC waits (the swap link reverses this).
  if (s === 'host') { setModes('play', 'send', 'send'); selectTab('nearby'); }
  if (s === 'vm') { setModes('send', 'play', 'play'); selectTab('host'); }
  // Phone: its mic and camera arrive here; this PC's sound can go to the phone's headphones.
  if (s === 'phone') { selectTab('phone'); setModes('send', 'play', 'play'); }
}));

let loadingDevices = false;
async function loadDevices() {
  if (loadingDevices) return; // a slow driver: the previous look is still going on
  loadingDevices = true;
  try {
    const [output, input, cameras, apps] = await Promise.all([
      invoke('list_devices', { flow: 'output' }),
      invoke('list_devices', { flow: 'input' }),
      invoke('list_cameras'),
      invoke('list_audio_apps').catch(() => []),
    ]);
    Object.assign(devices, { output, input, camera: cameras });
    audioApps = apps;
    renderRoutes();
  } catch (e) {
    log('Could not list devices: ' + e, 'error');
  } finally {
    loadingDevices = false;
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
    const known = settings.saved.find((x) => x.peer === p.name);
    b.innerHTML = `<span class="peer-avatar"><img src="art/dev-pc.svg" alt=""></span>
      <span class="peer-text"><strong>${esc(p.name)}</strong><small>${esc(describeStreams(p.streams) || p.addrs.join(', '))}</small></span>
      ${known ? '<span class="peer-tag">Saved</span>' : ''}`;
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
      if (known?.pin) $('pin').value = known.pin;
      renderPeers();
      $('pin').focus();
    };
    box.append(b);
  }
}

// Saved PCs: every PC this one connected to, with the set-up used, to connect again in one click.
const SAVED_MAX = 8;
let editingSaved = null; // id of the saved PC whose edit row is open
function describeModes(modes) {
  const sig = KINDS.map((k) => modes?.[k] ?? 'off').join(',');
  if (sig === 'play,send,send') return 'lends my devices';
  if (sig === 'send,play,play') return 'borrows its devices';
  return KINDS.filter((k) => modes?.[k] && modes[k] !== 'off').map((k) => `${modes[k] === 'send' ? 'sends' : 'gets'} ${LABEL[k]}`).join(' · ') || 'no streams';
}
/** Where a saved PC is now: the address it is found at on the network, else the one it last had. */
function savedAddr(pc) {
  for (const p of peers.values()) if (p.name === pc.peer && p.addrs.length) return `${p.addrs[0]}:${p.port}`;
  return pc.addr;
}
function renderSaved() {
  pushTray();
  const list = $('savedList');
  $('saved').hidden = !settings.saved.length;
  list.innerHTML = '';
  for (const pc of settings.saved) {
    const row = document.createElement('div');
    row.className = 'saved-row' + (editingSaved === pc.id ? ' editing' : '');
    const online = [...peers.values()].some((p) => p.name === pc.peer);
    const waking = wake.pc === pc.id;
    const goText = waking ? 'Connect now' : !online && pc.mac ? 'Wake & connect' : 'Connect';
    row.innerHTML = `<div class="saved-main">
        <span class="peer-avatar"><img src="art/dev-pc.svg" alt=""></span>
        <span class="peer-text"><strong>${esc(pc.name)}</strong><small>${esc(savedAddr(pc))} · ${esc(describeModes(pc.modes))}</small></span>
        ${online ? '<span class="dot" title="On this network now"></span>' : ''}
        <button class="icon-btn edit" title="Rename or remove" aria-label="Edit ${esc(pc.name)}" aria-expanded="${editingSaved === pc.id}">${icon('pencil')}</button>
        <button class="btn primary small go"${!online && pc.mac && !waking ? ' title="Wakes it up first (Wake-on-LAN), then connects when it appears"' : ''}>${goText}</button>
      </div>`;
    if (waking) row.querySelector('.peer-text small').textContent = 'Waking it up...';
    row.querySelector('.go').onclick = () => connectSaved(pc);
    row.querySelector('.edit').onclick = () => { editingSaved = editingSaved === pc.id ? null : pc.id; renderSaved(); };
    if (editingSaved === pc.id) {
      const ed = document.createElement('div');
      ed.className = 'saved-edit';
      ed.innerHTML = `<label class="field"><span>Name</span><input type="text" class="name" maxlength="40" spellcheck="false"></label>
        <label class="check"><input type="checkbox" class="auto"><span>Connect when Crosswire starts</span></label>
        <div class="saved-edit-actions"><button class="btn ghost small remove">${icon('x')}Remove</button><button class="btn small done">Done</button></div>`;
      const name = ed.querySelector('.name');
      name.value = pc.name;
      name.oninput = () => { pc.name = name.value.trim() || pc.peer; saveSettings(); row.querySelector('strong').textContent = pc.name; renderStartupPeers(); };
      name.onkeydown = (e) => { if (e.key === 'Enter') ed.querySelector('.done').click(); };
      const auto = ed.querySelector('.auto');
      auto.checked = settings.startup === 'connect' && settings.startupId === pc.id;
      auto.onchange = () => {
        if (auto.checked) Object.assign(settings, { startup: 'connect', startupId: pc.id });
        else if (settings.startupId === pc.id) Object.assign(settings, { startup: 'none', startupId: null });
        saveSettings();
        $('startupAction').value = settings.startup;
        renderStartupPeers();
        renderStartupNote();
      };
      ed.querySelector('.remove').onclick = () => {
        settings.saved = settings.saved.filter((x) => x !== pc);
        if (settings.startupId === pc.id) Object.assign(settings, { startupId: settings.saved[0]?.id ?? null });
        if (!settings.saved.length && settings.startup === 'connect') settings.startup = 'none';
        editingSaved = null;
        saveSettings();
        $('startupAction').value = settings.startup;
        renderSaved(); renderPeers(); renderStartupPeers(); renderStartupNote();
      };
      ed.querySelector('.done').onclick = () => { editingSaved = null; renderSaved(); };
      row.append(ed);
      requestAnimationFrame(() => name.focus());
    }
    list.append(row);
  }
}
// Wake-on-LAN: a saved PC that is not on the network is woken first; Crosswire connects once it appears (or after a
// minute, in case this network hides it from the list).
const wake = { pc: null, timer: null };
function stopWaking() {
  clearTimeout(wake.timer);
  Object.assign(wake, { pc: null, timer: null });
}
async function wakeThenConnect(pc) {
  try { await invoke('wake_pc', { mac: pc.mac }); } catch (e) { log(`Could not wake ${pc.name}: ${e}`, 'warn'); return connectSaved(pc, true); }
  log(`Waking ${pc.name}. Crosswire connects as soon as it is up.`, 'info', { toast: true });
  stopWaking();
  wake.pc = pc.id;
  wake.timer = setTimeout(() => { if (wake.pc === pc.id) { stopWaking(); connectSaved(pc, true); } }, 60000);
  renderSaved();
}
/** Connect to a saved PC with the set-up and devices used last time. */
function connectSaved(pc, now = false) {
  if (session.active) return;
  const online = [...peers.values()].some((p) => p.name === pc.peer);
  if (wake.pc === pc.id) now = true; // "Connect now" while waking
  if (!now && !online && pc.mac) return wakeThenConnect(pc);
  stopWaking();
  if (pc.modes) setModes(pc.modes.system_audio ?? 'off', pc.modes.microphone ?? 'off', pc.modes.camera ?? 'off');
  if (pc.chosen) {
    Object.assign(settings.chosen, pc.chosen);
    KINDS.forEach((k) => { routes[k].querySelector('.device').dataset.sig = ''; });
    renderRoutes();
  }
  const addr = savedAddr(pc);
  $('addr').value = addr;
  $('pin').value = pc.pin || '';
  startConnect(addr, pc.pin || '');
}
/** After connecting to a PC: remember it (or update it) with this set-up. */
function rememberPeer(peer) {
  KINDS.forEach(rememberChoice);
  const chosen = {};
  for (const k of KINDS) {
    const m = modeOf(k);
    const key = `${k}:${flowOf(k, m)}`;
    if (m !== 'off' && key in settings.chosen) chosen[key] = settings.chosen[key];
  }
  let pc = settings.saved.find((x) => x.peer === peer) || settings.saved.find((x) => x.addr === session.addr);
  if (!pc) { pc = { id: newId(), name: peer }; settings.saved.unshift(pc); }
  if (pc.name === pc.peer) pc.name = peer; // follow a renamed PC unless the user named it here
  Object.assign(pc, { peer, addr: session.addr, pin: session.pin, modes: { ...settings.modes }, chosen, last: Date.now() });
  if (session.peerId) pc.peerId = session.peerId;
  // Its hardware address, to wake it up next time (only known for PCs on this network segment).
  const host = session.addr.replace(/:\d+$/, '');
  invoke('peer_mac', { ip: host }).then((mac) => { if (mac && mac !== pc.mac) { pc.mac = mac; saveSettings(); } }).catch(() => {});
  settings.saved.sort((a, b) => (b.last || 0) - (a.last || 0));
  settings.saved = settings.saved.slice(0, SAVED_MAX);
  if (settings.startup === 'connect' && !settings.saved.some((x) => x.id === settings.startupId)) settings.startupId = pc.id;
  saveSettings();
  renderStartupPeers();
  renderStartupNote();
  pushTray();
}

// Network check: about three seconds of pings to the PC in the address field, with a plain verdict.
const LINK = { wifi: 'Wi-Fi', ethernet: 'cable' };
let netChecking = false;
$('netCheckBtn').onclick = async () => {
  if (netChecking) return;
  const host = $('addr').value.trim().replace(/:\d+$/, '');
  const out = $('netCheckResult');
  if (!/^\d{1,3}(\.\d{1,3}){3}$/.test(host)) { out.textContent = 'Pick a PC above or type its address first.'; return; }
  netChecking = true;
  $('netCheckBtn').disabled = true;
  out.innerHTML = '<span class="spinner"></span> Checking for about three seconds...';
  try {
    const r = await invoke('network_check', { ip: host });
    const nums = r.rtt_ms == null ? '' : `${fmt(r.rtt_ms)} ms round trip · ${fmt(r.loss_pct)}% lost · ${fmt(r.jitter_ms ?? 0)} ms jitter${LINK[r.link] ? ' · this PC on ' + LINK[r.link] : ''}`;
    out.innerHTML = `<span class="nc-dot ${esc(r.verdict)}"></span>${esc(r.summary)}${nums ? `<small>${esc(nums)}</small>` : ''}`;
  } catch (e) { out.textContent = 'Could not check: ' + e; }
  netChecking = false;
  $('netCheckBtn').disabled = false;
};
$('addr').addEventListener('input', () => { $('netCheckResult').textContent = ''; });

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
  pairCode: null,   // six digits both PCs show (PC connections)
  peerId: null,     // the peer installation's id
  peerTestSound: false,
  update: null,     // { version } offered | { pct } arriving | { path, version } ready
};

function setPill(tone, text) {
  const p = $('pill');
  p.dataset.tone = tone;
  $('pillText').textContent = text;
  invoke('set_tray_status', { text }).catch(() => {});
  pushMini();
}

function setState(text, cls = '', detail = '') {
  $('state').textContent = text;
  $('state').className = 'state ' + cls;
  $('detail').textContent = detail;
}

function begin(kind) {
  closeDrawers();
  $('lastError').hidden = true;
  Object.assign(session, { active: true, kind, phase: 'starting', peer: '', since: null, muted: {}, totals: {}, quality: [], pairCode: null, peerId: null, peerTestSound: false, update: null });
  $('pairCode').hidden = true;
  renderUpdate();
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
  Object.assign(mini, { manual: false, dismissed: false });
  updateMini();
}

function end() {
  Object.assign(session, { active: false, phase: 'idle', since: null });
  followConns = [];
  renderFollow();
  $('pairCode').hidden = true;
  $('testSoundBtn').hidden = true;
  $('micUsers').hidden = true;
  // An update that already arrived stays on offer; one that was only offered goes with the session.
  if (!session.update?.path) { session.update = null; renderUpdate(); }
  document.body.classList.remove('session', 'live');
  $('connectView').hidden = false;
  $('sessionView').hidden = true;
  $('pillTimer').textContent = '';
  for (const k of KINDS) routes[k].querySelector('.route-live').hidden = true;
  clearPreview();
  renderRoutes();
  renderSaved();
  renderPeers();
  updateMini();
  pushTray();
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
  if (session.kind === 'connect') rememberPeer(peer);
  renderRoutes();
  renderTestSound();
  pushMini();
  pushTray();
  refreshMicUsers();
  renderFollow();
}

function backToWaiting() {
  session.phase = 'waiting';
  renderFollow();
  $('testSoundBtn').hidden = true;
  $('micUsers').hidden = true;
  pushTray();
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
// The dots after "searching" and the light of the waiting pill (see .pill-dot in style.css).
const stillness = matchMedia('(prefers-reduced-motion: reduce)');
let beat = 0;
setInterval(() => {
  if (document.hidden || stillness.matches) return;
  beat += 1;
  $$('.scan').forEach((s) => { s.dataset.dots = '.'.repeat(beat % 4); });
  $('pill').classList.toggle('dim', beat % 2 === 1);
}, 500);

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
  pushMini();
  pushTray();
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
function chip(text, bad = false, title = '') { return `<span class="chip${bad ? ' bad' : ''}"${title ? ` title="${esc(title)}"` : ''}>${esc(text)}</span>`; }

// End-to-end delay: from the sound or picture on one side to the speaker or screen on the other.
const WHERE = { system_audio: 'Sound', microphone: 'Microphone', camera: 'Webcam' };
function delayText(s) { return `${fmt(s.delay_ms)}${s.delay?.partial ? '+' : ''} ms`; }
function delayTitle(s) {
  const d = s.delay || {};
  const part = (label, v) => (v == null ? null : `${label} ${fmt(v)} ms`);
  const parts = s.role === 'play'
    ? [part('other side (capture and encoding)', d.sender_ms), part('network', d.network_ms),
       part(s.kind === 'camera' ? 'decoding and display' : 'buffer', d.buffer_ms), part('output device', d.output_ms)]
    : [part('this PC (capture and encoding)', d.sender_ms), part('network', d.network_ms)];
  let t = `${WHERE[s.kind]} ${s.role === 'play' ? 'to this PC' : 'to the other side'}: ${delayText(s)}`;
  const known = parts.filter(Boolean);
  if (known.length) t += ` (${known.join(', ')})`;
  if (s.role === 'send') t += '. Measured by the other side.';
  if (d.partial) t += '. Not every part can be measured, so the real delay is a little higher.';
  return t;
}
function renderDelayTile() {
  const all = Object.values(session.totals).filter((x) => x.delay_ms != null);
  const tile = $('liveDelayStat');
  if (!all.length) { $('liveDelay').textContent = '-'; tile.title = 'Shown once the other side reports its part (older versions do not).'; return; }
  // The sound is what people notice: show it, the webcam only when no sound flows.
  const audio = all.filter((x) => x.kind !== 'camera');
  const shown = (audio.length ? audio : all).reduce((a, b) => (b.delay_ms > a.delay_ms ? b : a));
  $('liveDelay').textContent = delayText(shown);
  $('liveDelay').className = shown.delay_ms > 250 ? 'bad' : 'good';
  tile.title = all.map(delayTitle).join('\n');
}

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
    if (s.encoder) chips += chip(s.encoder === 'graphics card' ? 'GPU' : 'CPU', false, `Encoded by the ${s.encoder === 'graphics card' ? 'graphics card' : 'processor (no graphics card encoder was found)'}`);
    if (s.delay_ms != null) chips += chip(`${delayText(s)} delay`, s.delay_ms > 300, delayTitle(s));
    else if (s.role === 'play') chips += chip(`${fmt(s.buffer_ms)} ms delay`, s.buffer_ms > 300);
    $('videoBadge').textContent = s.role === 'play' ? `${s.width}×${s.height} · ${fmt(s.fps)} fps` : '';
  } else {
    live.querySelector('.meter').style.setProperty('--level', (session.muted[s.kind] ? 0 : Math.min(100, Math.round(Math.sqrt(s.level) * 100))) + '%');
    chips += chip(`${fmt(s.kbps)} kbps`);
    if (s.delay_ms != null) chips += chip(`${delayText(s)} delay`, s.delay_ms > 250, delayTitle(s));
    else if (s.role === 'play') chips += chip(`${fmt(s.buffer_ms)} ms buffer`, s.buffer_ms > 200);
    if (s.role === 'play' && s.lost) chips += chip(`${s.lost} lost`, newLost > 2);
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
  renderDelayTile();
  pushMini();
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
      Object.assign(session, { pairCode: ev.pairing_code ?? null, peerId: ev.peer_id ?? null, peerTestSound: !!ev.test_sound });
      renderPairCode(ev.peer);
      if (ev.update && !session.update?.path) { session.update = { version: ev.update }; renderUpdate(); }
      break;
    }
    case 'update_progress':
      session.update = { pct: Math.floor((ev.received * 100) / Math.max(1, ev.total)) };
      renderUpdate();
      break;
    case 'update_ready':
      session.update = { path: ev.path, version: ev.version };
      renderUpdate();
      log(`Crosswire ${ev.version} arrived from the other PC and is ready to install.`, 'ok', { toast: true });
      break;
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
  if (!editingSaved) renderSaved();
  // A PC that was being woken up has appeared: connect to it now.
  if (ev.type === 'found' && wake.pc) {
    const pc = settings.saved.find((x) => x.id === wake.pc);
    if (pc && pc.peer === ev.name) { stopWaking(); connectSaved(pc, true); }
  }
});

// Pairing code: six digits made from the connection's own key, so both PCs only show the same ones when they
// are really talking to each other. A saved PC also remembers which installation it is.
function renderPairCode(peer) {
  const box = $('pairCode');
  box.hidden = !session.pairCode;
  if (!session.pairCode) return;
  const saved = session.kind === 'connect' ? settings.saved.find((x) => x.peer === peer) : null;
  const changed = !!(saved?.peerId && session.peerId && saved.peerId !== session.peerId);
  box.classList.toggle('bad', changed);
  box.innerHTML = changed
    ? `This ${esc(peer)} is not the one saved before (reinstalled, or another computer). Check it shows the code <strong>${esc(session.pairCode)}</strong> too.`
    : `Pairing code <strong>${esc(session.pairCode)}</strong>: the other PC shows the same.`;
  if (changed) log(`${peer} answered as a different installation than the one saved. If you did not reinstall Crosswire there, check that both PCs show the pairing code ${session.pairCode}.`, 'warn');
}

// Update from the other PC: offered when it runs a newer Crosswire; it sends its installer over the paired connection.
function renderUpdate() {
  const box = $('updateBox');
  const u = session.update;
  box.hidden = !u;
  if (!u) return;
  if (u.path) {
    box.innerHTML = `<p>Crosswire ${esc(u.version)} from the other PC is ready to install. Crosswire closes while it installs.</p><button class="btn primary small" id="installUpdateBtn">Install now</button>`;
    $('installUpdateBtn').onclick = async () => {
      try { await invoke('run_update', { path: u.path }); } catch (e) { log(String(e), 'warn'); }
    };
  } else if (u.pct != null) {
    box.innerHTML = `<p>Receiving the update from the other PC: ${u.pct}%</p>`;
  } else {
    box.innerHTML = `<p>The other PC has Crosswire ${esc(u.version)}${myVersion ? ` (this one has ${esc(myVersion)})` : ''}. It can hand it over, no internet needed.</p><button class="btn small" id="getUpdateBtn">Get it</button>`;
    $('getUpdateBtn').onclick = () => {
      session.update = { pct: 0 };
      renderUpdate();
      invoke('request_update').catch((e) => log('Could not ask for the update: ' + e, 'warn'));
    };
  }
}
let myVersion = '';

// A newer release on GitHub: a notice under the title bar that opens its page. Looked for at start (Settings > Updates).
let newestRelease = null;
function renderRelease() {
  const r = newestRelease;
  $('releaseBanner').hidden = !r?.newer || settings.hiddenRelease === r.version;
  if (!r) return;
  $('releaseTitle').textContent = `Crosswire ${r.version} is out.`;
  $('releaseState').textContent = r.newer ? `Version ${r.version} is out` : 'You have the newest version';
  $('releaseCheckBtn').textContent = r.newer ? 'Get it' : 'Check now';
}
async function checkRelease(asked) {
  const b = $('releaseCheckBtn');
  b.disabled = true;
  try {
    newestRelease = await invoke('newest_release');
    renderRelease();
  } catch (e) {
    // At start a PC without internet is nothing to bother anyone with.
    if (asked) $('releaseState').textContent = String(e);
  }
  b.disabled = false;
}
function openReleasePage() { invoke('open_release_page').catch((e) => log(String(e), 'warn')); }
$('releaseBtn').onclick = openReleasePage;
$('websiteBtn').onclick = () => invoke('open_website').catch((e) => log(String(e), 'warn'));
$('releaseHideBtn').onclick = () => { settings.hiddenRelease = newestRelease?.version ?? null; saveSettings(); renderRelease(); };
$('releaseCheckBtn').onclick = () => (newestRelease?.newer ? openReleasePage() : checkRelease(true));
$('checkUpdates').onchange = (e) => { settings.checkUpdates = e.target.checked; saveSettings(); };

// Test sound: a short chime in the sound this PC sends (heard on the other side), or asked from the other side.
function renderTestSound() {
  const m = modeOf('system_audio');
  const can = session.phase === 'live' && (m === 'send' || (m === 'play' && session.peerTestSound));
  const b = $('testSoundBtn');
  b.hidden = !can;
  b.title = m === 'send' ? "Play a test sound on the other side's speakers or headphones" : 'Ask the other side for a test sound (plays here)';
  b.setAttribute('aria-label', b.title);
}
$('testSoundBtn').onclick = () => {
  invoke('test_sound').catch(() => {});
  showToast(modeOf('system_audio') === 'send' ? 'Test sound sent: the other side should hear two short notes.' : 'Asked for a test sound: you should hear two short notes.', 'info', 3500);
};

// Received microphone: which apps record from the virtual cable right now ("CABLE Input" plays into "CABLE Output").
async function refreshMicUsers() {
  const el = $('micUsers');
  const wanted = session.phase === 'live' && modeOf('microphone') === 'play' && /cable input/i.test(pickedName('microphone'));
  if (!wanted) { el.hidden = true; return; }
  try {
    const apps = await invoke('mic_users', { device: 'CABLE Output' });
    el.hidden = false;
    el.innerHTML = apps.length
      ? `Used now by <strong>${apps.map((a) => esc(a.name)).join(', ')}</strong>`
      : 'No app is using <strong>CABLE Output</strong> as its microphone yet.';
  } catch { el.hidden = true; }
}
setInterval(refreshMicUsers, 3000);

// Tray menu: saved PCs while idle, mute and stop while streaming.
function pushTray() {
  const live = session.active;
  invoke('set_tray_menu', {
    menu: {
      pcs: settings.saved.map((pc) => ({ id: pc.id, name: pc.name })),
      live,
      micMuted: live && modeOf('microphone') === 'send' ? !!session.muted.microphone : null,
    },
  }).catch(() => {});
}
listen('tray-action', ({ payload: a }) => {
  if (a.action === 'connect') {
    const pc = settings.saved.find((x) => x.id === a.id);
    if (pc && !session.active) connectSaved(pc);
  } else if ((a.action === 'mute' || a.action === 'unmute') && session.active && modeOf('microphone') === 'send') {
    if (!!session.muted.microphone !== (a.action === 'mute')) toggleMute('microphone');
  }
});

// A photo from the phone: the app saved it and put it on the clipboard.
listen('photo', ({ payload: r }) => {
  const where = r.path ? ' Saved in Pictures\\Crosswire.' : '';
  if (r.copied) log('Photo from the phone copied: paste it anywhere.' + where, 'ok', { toast: true });
  else if (r.path) log('Photo from the phone saved in Pictures\\Crosswire (it could not be copied: ' + (r.error || 'clipboard busy') + ').', 'warn');
  else log('The photo from the phone could not be used: ' + (r.error || 'unknown problem'), 'warn');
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

function startupPc() { return settings.saved.find((x) => x.id === settings.startupId) || settings.saved[0] || null; }
function renderStartupPeers() {
  const sel = $('startupPeer');
  $('startupPeerField').hidden = settings.startup !== 'connect' || settings.saved.length < 2;
  sel.innerHTML = settings.saved.map((pc) => `<option value="${esc(pc.id)}">${esc(pc.name)}</option>`).join('');
  const pc = startupPc();
  if (pc) sel.value = pc.id;
}
$('startupPeer').onchange = (e) => { settings.startupId = e.target.value; saveSettings(); renderStartupNote(); };
function renderStartupNote() {
  const n = $('startupNote');
  const pc = startupPc();
  if (settings.startup === 'connect' && !pc) n.textContent = 'Connect to the other PC once; it is then saved and Crosswire connects to it at start-up.';
  else if (settings.startup === 'connect') n.textContent = `Connects to ${pc.name}. For this to keep working, turn on "Keep the same PIN" on ${pc.name}.`;
  else if (settings.startup === 'listen' && !settings.keepPin) n.textContent = 'Tip: turn on "Keep the same PIN" so the other PC can reconnect without you.';
  else if (settings.startup === 'phone' && !settings.keepCode) n.textContent = 'Tip: turn on "Keep the same phone code" so the phone can reconnect with one tap.';
  else n.textContent = '';
}
$('startupAction').onchange = (e) => {
  settings.startup = e.target.value;
  if (settings.startup === 'connect' && !settings.startupId) settings.startupId = settings.saved[0]?.id ?? null;
  saveSettings(); renderStartupPeers(); renderStartupNote();
  if (editingSaved) renderSaved();
};

// Low delay or Smooth: how much a received stream keeps in reserve. Applies straight away.
function applyLatency() {
  $$('#latencySeg button').forEach((b) => {
    b.classList.toggle('on', b.dataset.latency === settings.latency);
    b.setAttribute('aria-checked', b.dataset.latency === settings.latency);
  });
  $('latencyNote').textContent = settings.latency === 'smooth'
    ? 'Keeps more in reserve (sound at least 60 ms, video about 120 ms) so a busy network or Wi-Fi does not cause drop-outs. For what this PC receives.'
    : 'Plays what this PC receives as soon as it can. Best on a cable or a quiet network; if the sound crackles, pick Smooth.';
  invoke('set_latency_mode', { smooth: settings.latency === 'smooth' }).catch(() => {});
}
$$('#latencySeg button').forEach((b) => (b.onclick = () => { settings.latency = b.dataset.latency; saveSettings(); applyLatency(); }));
function applyLipSync() { invoke('set_lip_sync', { on: settings.lipSync }).catch(() => {}); }

// Follow the window in front: stay connected to several PCs (VMs, remote desktops); the one whose window is in front
// gets the microphone and webcam, the others wait with them off. Crosswire finds a PC's window by its name in a VM or
// remote-desktop window's title, or by the window the user picked for it.
let followConns = [];
function applyFollow() {
  $('followOptions').hidden = !settings.follow;
  invoke('set_follow', { on: settings.follow, hearAll: settings.followHearAll, onlyInFront: settings.followOnlyFront }).catch(() => {});
  renderFollow();
}
for (const [id, key] of [['follow', 'follow'], ['followHearAll', 'followHearAll'], ['followOnlyFront', 'followOnlyFront']]) {
  $(id).onchange = (e) => { settings[key] = e.target.checked; saveSettings(); applyFollow(); };
}
const FOLLOW_WAIT = { connecting: 'Connecting...', reconnecting: 'Reconnecting...' };
function followButton(html, title, onclick, cls = 'btn ghost small') {
  const b = document.createElement('button');
  b.className = cls;
  b.innerHTML = html;
  if (title) { b.title = title; b.setAttribute('aria-label', title); }
  b.onclick = onclick;
  return b;
}
function renderFollow() {
  const box = $('followBox');
  box.hidden = !(settings.follow && session.active && session.phase === 'live' && session.kind !== 'phone');
  if (box.hidden) return;
  const list = $('followList');
  list.innerHTML = '';
  for (const c of followConns) {
    const row = document.createElement('div');
    row.className = 'follow-row' + (c.front && c.state === 'live' ? ' front' : '');
    const what = FOLLOW_WAIT[c.state]
      || (c.picking ? 'Now click its window (VM, remote desktop)...'
        : c.front ? 'In front: has your microphone and webcam'
          : 'Waiting, microphone and webcam off');
    row.innerHTML = `<span class="follow-led"></span><span class="follow-name"><strong>${esc(c.name)}</strong><small>${esc(what)}</small></span>`;
    if (c.picking) row.append(followButton('Cancel', '', () => invoke('pick_window', { peer: '' })));
    else {
      row.append(followButton(c.linked ? 'Change window' : 'Pick its window',
        c.linked ? 'Link another window to this PC' : 'Crosswire finds VM and remote-desktop windows named after the PC; pick the window if it does not',
        () => invoke('pick_window', { peer: c.name })));
      if (c.linked) row.append(followButton('Unlink', 'Forget the window picked for this PC', () => invoke('forget_window', { peer: c.name })));
    }
    if (c.id) row.append(followButton(icon('x'), `Disconnect ${c.name}`, () => invoke('stop_connection', { id: c.id }), 'icon-btn'));
    list.append(row);
  }
  const add = $('followAdd');
  add.innerHTML = '';
  const taken = new Set(followConns.map((c) => c.name));
  const free = settings.saved.filter((pc) => pc.pin && !taken.has(pc.peer) && !taken.has(pc.name) && pc.peer !== session.peer);
  if (free.length) add.innerHTML = '<small>Add:</small>';
  else if (followConns.length < 2) add.innerHTML = '<small>Other PCs you have connected to before appear here to add.</small>';
  for (const pc of free) add.append(followButton(`${icon('plus')}${esc(pc.name)}`, `Also connect to ${pc.name}`, () => addFollow(pc)));
}
async function addFollow(pc) {
  const streams = currentStreams();
  if (!streams.length) return;
  try { await invoke('add_connection', { streams, addr: savedAddr(pc), pin: pc.pin, name: pc.name }); }
  catch (e) { log(`Could not connect to ${pc.name}: ${e}`, 'warn'); }
}
listen('follow-state', ({ payload }) => { followConns = payload.conns || []; renderFollow(); });
listen('follow-note', ({ payload }) => log(payload.message, payload.level === 'error' ? 'warn' : payload.level));
$('lipSync').onchange = (e) => { settings.lipSync = e.target.checked; saveSettings(); applyLipSync(); };

// Mini window: a small always-on-top bar with the mute buttons and Stop, while a session runs. By default
// it only appears when this window is minimised or in the tray; closing it hides it until the next session.
const mini = { manual: false, dismissed: false };
function updateMini() {
  const wanted = session.active && !mini.dismissed && (settings.mini !== 'never' || mini.manual);
  const always = settings.mini === 'always' || mini.manual;
  invoke('set_mini', { wanted, always }).catch(() => {});
  $('miniBtn').setAttribute('aria-pressed', String(wanted && always));
  $('miniBtn').title = wanted && always ? 'Hide the mini window' : 'Show the mini window';
  pushMini();
}
function pushMini() {
  if (!emitTo) return;
  emitTo('mini', 'mini-state', {
    active: session.active,
    live: session.phase === 'live',
    status: $('pillText').textContent,
    tone: $('pill').dataset.tone,
    peer: session.peer,
    phone: session.kind === 'phone',
    since: session.since,
    streams: KINDS.filter((k) => modeOf(k) !== 'off').map((k) => ({
      kind: k,
      role: modeOf(k),
      muted: !!session.muted[k],
      level: session.muted[k] ? 0 : (session.totals[k]?.level ?? 0),
      canMute: !(k === 'camera' && modeOf(k) === 'play'),
    })),
  }).catch(() => {});
}
$('miniBtn').onclick = () => {
  const showing = $('miniBtn').getAttribute('aria-pressed') === 'true';
  if (showing) Object.assign(mini, { manual: false, dismissed: true });
  else Object.assign(mini, { manual: true, dismissed: false });
  updateMini();
};
$('miniMode').onchange = (e) => { settings.mini = e.target.value; saveSettings(); mini.manual = false; updateMini(); };
listen('mini-action', ({ payload: a }) => {
  if (a.action === 'hello') pushMini();
  else if (a.action === 'mute' && session.active && KINDS.includes(a.kind)) toggleMute(a.kind);
  else if (a.action === 'stop') invoke('stop_session');
  else if (a.action === 'dismiss') { Object.assign(mini, { manual: false, dismissed: true }); updateMini(); }
});
// Background service: waits for the other PC from start-up with today's streams and a fixed PIN.
async function refreshService() {
  try {
    const st = await invoke('service_status');
    $('serviceOn').checked = st.installed;
    $('serviceInfo').textContent = st.installed
      ? `On: another PC can connect with PIN ${settings.pin || '(the kept PIN)'} before anyone signs in. To change its streams, turn it off and on again.`
      : 'Another PC can connect as soon as this one is on, with the streams and PIN set now. Pauses while this window is open. Windows asks for permission.';
  } catch { $('serviceOn').closest('.switch-row').hidden = true; }
}
$('serviceOn').onchange = async (e) => {
  const on = e.target.checked;
  e.target.disabled = true;
  try {
    let pin = null;
    if (on) {
      const streams = currentStreams();
      if (!streams.length) throw new Error('switch at least one stream to Send or Receive first');
      // It needs a PIN that stays the same: keep the current one, or make one now.
      if (!settings.keepPin || !settings.pin) {
        const n = crypto.getRandomValues(new Uint32Array(1))[0] % 1000000;
        Object.assign(settings, { keepPin: true, pin: String(n).padStart(6, '0') });
        saveSettings();
        renderSecretsInfo();
      }
      pin = settings.pin;
      await invoke('set_service', { on, streams, pin });
      log(`Crosswire now waits for the other PC from start-up, with PIN ${pin}.`, 'ok', { toast: true });
    } else {
      await invoke('set_service', { on, streams: [], pin: null });
      log('Crosswire no longer waits before sign-in.', 'info', { toast: true });
    }
  } catch (err) {
    log('Not changed: ' + err, 'warn');
  }
  e.target.disabled = false;
  refreshService();
};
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
  setCheck('cableRow', !!cable, cable ? 'Found: a received microphone can be used by apps'
    : cableSetup ? 'Not installed (optional). Donationware by VB-Audio, ' : 'Not found (optional): ');
  // The web address shouldn't break at its hyphen.
  if (!cable) $('cableInfo').insertAdjacentHTML('beforeend', '<span class="nowrap">www.vb-cable.com</span>');
  $('cableFixBtn').hidden = !!cable || !cableSetup;
  try { $('launchAtLogin').checked = await invoke('get_launch_at_login'); } catch { /* ignore */ }
  refreshService();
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

// VB-CABLE: VB-Audio's own setup installs it, so the person sees whose it is; we say so too, as VB-Audio asks.
let cableBusy = false;
async function installCable() {
  if (cableBusy) return;
  cableBusy = true;
  $$('[data-install-cable]').forEach((b) => (b.disabled = true));
  log("Opening VB-Audio's setup for VB-CABLE. VB-CABLE is donationware from www.vb-cable.com; all participations are welcome.", 'info', { toast: true });
  try {
    await invoke('install_cable');
    // The new devices can take a moment to show up.
    for (let i = 0; i < 6 && !cableDevice(); i++) {
      await loadDevices();
      if (!cableDevice()) await new Promise((r) => setTimeout(r, 1000));
    }
    if (cableDevice()) log('VB-CABLE is installed: apps can now use CABLE Output as their microphone.', 'ok', { toast: true });
    else log("VB-CABLE doesn't show up yet. If its setup asked you to restart Windows, restart; otherwise try Install VB-CABLE again.", 'warn');
  } catch (e) {
    log(String(e), 'warn');
  }
  cableBusy = false;
  $$('[data-install-cable]').forEach((b) => (b.disabled = false));
  renderRoutes();
  refreshChecks();
}
document.addEventListener('click', (e) => { if (e.target.closest('[data-install-cable]')) installCable(); });

// ---------------------------------------------------------------------------------------------
// Window size
// ---------------------------------------------------------------------------------------------

// The height the page needs so nothing scrolls, whichever set-up and pane is picked, with the pictures at full size.
function naturalHeight() {
  const root = document.documentElement;
  root.classList.add('measuring');
  const layout = $('layout');
  const css = getComputedStyle(layout);
  if (getComputedStyle(layout).gridTemplateColumns.split(' ').length < 2) { // one column: everything stacks
    const h = layout.getBoundingClientRect().bottom + scrollY;
    root.classList.remove('measuring');
    return Math.ceil(h);
  }
  const panelsTop = $('connectPanel').getBoundingClientRect().top + scrollY;
  // Right: each pane in turn (read synchronously, so nothing is painted).
  let right = 0;
  if (!$('connectView').hidden) {
    for (const t in PANES) {
      for (const u in PANES) $('tab-' + u).hidden = u !== t;
      right = Math.max(right, $('connectPanel').offsetHeight);
    }
    for (const u in PANES) $('tab-' + u).hidden = u !== settings.tab;
  } else right = $('connectPanel').offsetHeight;
  // Left: the streams as each set-up shows them (their hints differ), on an off-screen copy.
  const panel = $('routesPanel');
  let left = panel.offsetHeight;
  for (const set of [['play', 'send', 'send'], ['send', 'play', 'play']]) {
    const c = panel.cloneNode(true);
    c.querySelectorAll('[id]').forEach((e) => e.removeAttribute('id'));
    c.removeAttribute('id');
    c.style.cssText = `position:absolute; left:0; top:0; visibility:hidden; width:${panel.offsetWidth}px`;
    KINDS.forEach((k, i) => {
      const r = c.querySelector(`.route[data-kind="${k}"]`);
      const hint = hintFor(k, set[i]);
      const el = r.querySelector('.hint');
      r.dataset.mode = set[i];
      if (hint?.html) el.innerHTML = hint.html; else el.textContent = hint?.text || '';
      r.querySelector('.select').hidden = flowOf(k, set[i]) === 'none';
      const tools = r.querySelector('.mic-tools');
      if (tools) tools.hidden = set[i] !== 'send';
      const q = r.querySelector('.quality-row');
      if (q) q.hidden = set[i] !== 'send';
    });
    document.body.append(c);
    left = Math.max(left, c.offsetHeight);
    c.remove();
  }
  root.classList.remove('measuring');
  return Math.ceil(panelsTop + Math.max(left, right) + parseFloat(css.paddingBottom));
}

// At start, size the (still hidden) window to its contents, within the screen, then show it.
async function fitWindow() {
  try {
    const width = 1180; // wide enough for the set-up tiles and two columns; the PC side makes it fit the screen
    // First as tall as the screen allows, so the measurement sees the full layout rather than the short-screen one.
    const resized = new Promise((r) => {
      const t = setTimeout(r, 400);
      addEventListener('resize', () => { clearTimeout(t); requestAnimationFrame(() => r()); }, { once: true });
    });
    await invoke('fit_window', { width, height: 10000 });
    await resized;
    await document.fonts.ready;
    await invoke('fit_window', { width, height: naturalHeight() });
  } catch { /* an older backend: keep the default size */ }
  invoke('window_ready').catch(() => {});
}

// A running session can need more height than the set-up screen did (meters, picture, several PCs): grow the window
// so nothing scrolls. Only when the page fitted before, so a window someone made smaller stays that way.
const grow = { fits: true, busy: false };
function pageFits() { return Math.ceil($('layout').getBoundingClientRect().bottom + scrollY) <= innerHeight; }
async function growToFit() {
  if (document.hidden || !innerHeight) return;
  if (pageFits()) { grow.fits = true; return; }
  if (!grow.fits || grow.busy || !session.active) return;
  grow.fits = false;
  grow.busy = true;
  const height = Math.ceil($('layout').getBoundingClientRect().bottom + scrollY);
  // When it did change, the resize event below looks again: a taller window can switch to the roomier layout.
  try { if (!(await invoke('grow_window', { height }))) grow.busy = false; } catch { grow.busy = false; }
}
addEventListener('resize', () => {
  if (document.hidden || !innerHeight) return;
  if (grow.busy) { Object.assign(grow, { busy: false, fits: true }); growToFit(); } else grow.fits = pageFits();
});
new ResizeObserver(growToFit).observe($('layout'));

// ---------------------------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------------------------

(async function init() {
  const firstRun = loadSettings();
  applyTheme();
  $('addr').value = settings.addr || '';
  $('startupAction').value = settings.startup;
  $('closeToTray').checked = settings.closeToTray;
  invoke('set_close_to_tray', { on: settings.closeToTray }).catch(() => {});
  $('denoise').checked = settings.denoise;
  $('autoLevel').checked = settings.autoLevel;
  $('quality').value = settings.quality === '1080p' ? '1080p' : '720p';
  $('soundQuality').value = ['high', 'max'].includes(settings.soundQuality) ? settings.soundQuality : 'standard';
  $('lipSync').checked = settings.lipSync !== false;
  $('checkUpdates').checked = settings.checkUpdates !== false;
  $('follow').checked = !!settings.follow;
  $('followHearAll').checked = !!settings.followHearAll;
  $('followOnlyFront').checked = !!settings.followOnlyFront;
  applyFollow();
  applyLipSync();
  $('miniMode').value = settings.mini;
  applyMicProcessing();
  applyLatency();
  for (const k of ['system_audio', 'microphone']) {
    if ((settings.volume[k] ?? 100) !== 100) invoke('set_volume', { kind: k, percent: settings.volume[k] }).catch(() => {});
  }
  renderSecretsInfo();
  renderStartupPeers();
  renderStartupNote();
  selectTab(settings.tab || 'nearby');
  renderSaved();
  renderPeers();
  // In a VM (or a Citrix or Remote Desktop session) this PC most likely borrows the devices of a real one:
  // suggest that set-up, and pick it on the very first start. Any set-up can still be chosen.
  try {
    const vm = await invoke('virtual_machine');
    if (vm) {
      $('vmTag').hidden = false;
      $('vmTag').title = `This looks like ${vm}`;
      if (firstRun) {
        setModes('send', 'play', 'play');
        selectTab('host');
        showToast(`This looks like ${vm}, so "Borrow devices" is picked. You can choose another set-up at any time.`, 'info', 9000);
      }
    } else if (firstRun) {
      setModes('play', 'send', 'send');
      selectTab('nearby');
    }
  } catch { /* an older backend */ }
  invoke('device_name').then((n) => ($('deviceName').textContent = n)).catch(() => {});
  window.__TAURI__.app?.getVersion?.().then((v) => { myVersion = v; $('version').textContent = 'v' + v; }).catch(() => {});
  try { vcamInstalled = await invoke('virtual_camera_installed'); } catch { vcamInstalled = null; }
  try { cableSetup = await invoke('cable_setup_available'); } catch { cableSetup = false; }
  refreshFirewall();
  await loadDevices();
  await fitWindow();
  // Pick up devices that appear/disappear (e.g. after installing VB-CABLE), but never mid-session, and only now and then
  // while the window is in the tray.
  let quiet = 0;
  setInterval(() => {
    quiet = document.hidden ? quiet + 1 : 0;
    if (!session.active && quiet % 20 === 0) loadDevices();
  }, 3000);
  try { await invoke('start_discovery'); } catch (e) { log('Network discovery unavailable: ' + e, 'warn'); }
  setPill('idle', 'Ready');
  if (settings.checkUpdates !== false) checkRelease(false);

  // Automatic start (Settings > Start-up).
  if (settings.startup === 'listen') startListen();
  else if (settings.startup === 'phone') startPhone();
  else if (settings.startup === 'connect' && startupPc()) connectSaved(startupPc());
})();
