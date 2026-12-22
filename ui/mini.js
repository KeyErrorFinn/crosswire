// Crosswire - mini window. Shows what the main window sends it ("mini-state") and sends the presses back
// ("mini-action": mute{kind} | stop | dismiss | hello). Opening the main window goes straight to the app (show_main).
'use strict';

const { invoke } = window.__TAURI__.core;
const { listen, emitTo } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const icon = (name) => `<svg class="i"><use href="#i-${name}"/></svg>`;
const send = (action, extra = {}) => emitTo('main', 'mini-action', { action, ...extra }).catch(() => {});

const NAMES = {
  system_audio: { send: 'Sound you send', play: 'Sound you hear', on: 'headphones', off: 'volume-off' },
  microphone: { send: 'Your microphone', play: 'Their microphone', on: 'mic', off: 'mic-off' },
  camera: { send: 'Your webcam', play: 'Their webcam', on: 'video', off: 'video-off' },
};

let state = null;

function fmtDuration(ms) {
  const s = Math.floor(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

function renderText() {
  if (!state) return;
  $('dot').dataset.tone = state.tone || 'idle';
  $('peer').textContent = state.live && state.peer ? state.peer : state.status || 'Crosswire';
  $('sub').textContent = state.live && state.since ? fmtDuration(Date.now() - state.since) : state.live ? '' : 'Crosswire';
}

function render() {
  renderText();
  const box = $('streams');
  const sig = JSON.stringify(state.streams.map((s) => [s.kind, s.role, s.muted, s.canMute]));
  if (box.dataset.sig !== sig) {
    box.dataset.sig = sig;
    box.innerHTML = state.streams.map((s) => {
      const n = NAMES[s.kind];
      const label = s.canMute ? `${n[s.role]}: ${s.muted ? 'muted, press to unmute' : 'press to mute'}` : n[s.role];
      return `<button class="key stream" data-kind="${esc(s.kind)}" data-role="${esc(s.role)}" aria-pressed="${s.muted}"
        title="${esc(label)}" aria-label="${esc(label)}" ${s.canMute ? '' : 'disabled'}>${icon(s.muted ? n.off : n.on)}<span class="lvl"></span></button>`;
    }).join('');
    box.querySelectorAll('.key.stream').forEach((b) => (b.onclick = () => send('mute', { kind: b.dataset.kind })));
  }
  for (const s of state.streams) {
    const b = box.querySelector(`[data-kind="${s.kind}"] .lvl`);
    if (b) b.style.setProperty('--level', Math.min(1, Math.sqrt(s.level || 0)).toFixed(3));
  }
}

listen('mini-state', ({ payload }) => { state = payload; render(); });
const stillness = matchMedia('(prefers-reduced-motion: reduce)');
setInterval(() => {
  renderText();
  if (!stillness.matches) $('dot').classList.toggle('dim');
}, 1000);

$('stopBtn').onclick = () => send('stop');
$('closeBtn').onclick = () => send('dismiss');
$('openBtn').onclick = () => invoke('show_main').catch(() => {});

// Ask the main window for the current state (it may have started before this page loaded).
send('hello');
