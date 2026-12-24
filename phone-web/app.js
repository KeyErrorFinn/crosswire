// Crosswire phone client. Runs inside the Android app's WebView (or any modern browser on a secure origin).
//
// It speaks the same negotiation as the PCs (crates/crosswire-core/src/wire.rs, protocol 3) over an
// encrypted WebSocket (crates/crosswire-core/src/phone.rs) and then lets the browser engine do the
// media: getUserMedia -> RTCPeerConnection (Opus audio, H.264 video) straight to the PC.
//
// Optional native hooks (window.Android, provided by the Kotlin app):
//   scanQr()                 open the QR scanner; the result comes back through window.onQrScanned(text)
//                            (a pairing link opened from outside comes through window.onPairingLink(text))
//   setStreaming(bool)       start/stop the foreground service that keeps capture alive with the screen off
//   setMicState(has, muted)  for the notification's Mute button and the Quick Settings tile
//   setRotation(bool)        let the screen turn sideways (only while connected)
//   deviceName()             friendly name of the phone
//   cameraRates()            the [lowest, highest] frame rates each camera can be held to, as JSON by facing mode
// The app calls window.onNativeAction("mute" | "stop") for the notification and tile buttons.

'use strict';

const PROTOCOL_VERSION = 3;
const KINDS = ['system_audio', 'microphone', 'camera']; // m-line order, same as the PC
const KIND_LABEL = { system_audio: 'PC sound', microphone: 'Microphone', camera: 'Camera' };
const RECONNECT_TRIES = 30;

const $ = (id) => document.getElementById(id);
const android = window.Android || null;

function log(text, cls = '') {
  const d = document.createElement('div');
  d.className = cls;
  d.textContent = `${new Date().toLocaleTimeString()}  ${text}`;
  $('log').prepend(d);
  while ($('log').children.length > 30) $('log').lastChild.remove();
  if ((cls === 'warn' || cls === 'error') && !$('activity').open) $('activityDot').hidden = false;
  if (cls === 'warn' || cls === 'error') toast(text, cls);
}

let toastTimer = null;
function toast(text, cls = '') {
  const t = $('toast');
  t.textContent = text;
  t.className = 'toast ' + cls;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 5000);
}

function setState(text, cls = '', detail = '') {
  $('state').textContent = text;
  $('state').className = 'state ' + cls;
  $('detail').textContent = detail;
  const chip = $('topChip');
  chip.hidden = !running;
  chip.textContent = cls === 'ok' ? 'Live' : cls === 'err' ? 'Problem' : 'Connecting';
  chip.className = 'chip ' + (cls === 'ok' ? 'live' : cls === 'err' ? '' : 'wait');
  $('liveDot').classList.toggle('on', cls === 'ok');
}

// ---------------------------------------------------------------------------------------------
// Pairing code, encryption
// ---------------------------------------------------------------------------------------------

const normalizeCode = (c) => c.replace(/[^A-Za-z0-9]/g, '').toUpperCase();
const enc = new TextEncoder();
const dec = new TextDecoder();
const hex = (buf) => [...new Uint8Array(buf)].map((b) => b.toString(16).padStart(2, '0')).join('');

async function hmacKey(code) {
  return crypto.subtle.importKey('raw', enc.encode(code), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
}

function fromHex(s) {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.substr(i * 2, 2), 16);
  return out;
}

function joined(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
}

/** Each direction has its own key, so the number of the message is unique under it. */
function gcm(seq) {
  const iv = new Uint8Array(12);
  new DataView(iv.buffer).setBigUint64(4, BigInt(seq));
  return { name: 'AES-GCM', iv };
}

/**
 * The control channel to the PC (mirror of WsChannel in phone.rs, which explains it). Encrypted, unless the PC is too old
 * to send a key with its challenge (up to 1.0.1): then the messages are only signed.
 */
class Control {
  constructor(ws, code, macKey) {
    this.ws = ws;
    this.code = code;
    this.key = macKey;
    this.keys = null; // { mine, toPc, fromPc } when encrypted
    this.nonce = null;
    this.sendSeq = 0;
    this.recvSeq = 0;
    this.queue = [];
    this.waiter = null;
    this.closed = false;
    ws.binaryType = 'arraybuffer';
    // One at a time: reading a message is asynchronous, and the next one needs the number after it.
    let reading = Promise.resolve();
    ws.onmessage = (ev) => { reading = reading.then(() => this.onFrame(ev.data)); };
    // After what came before it: the PC says why it turns the phone away, then hangs up.
    ws.onclose = ws.onerror = () => { reading = reading.then(() => this.onClose()); };
  }

  onClose() {
    this.closed = true;
    if (this.waiter) { const w = this.waiter; this.waiter = null; w.reject(new Error('connection closed')); }
  }

  get encrypted() { return this.keys !== null; }

  /** Both sides' keys for this connection give a shared secret; that and the pairing code give the keys to encrypt with. */
  async startEncryption(pcKey) {
    const curve = { name: 'ECDH', namedCurve: 'P-256' };
    const own = await crypto.subtle.generateKey(curve, false, ['deriveBits']);
    const mine = new Uint8Array(await crypto.subtle.exportKey('raw', own.publicKey));
    const peer = await crypto.subtle.importKey('raw', pcKey, curve, false, []);
    const secret = await crypto.subtle.deriveBits({ name: 'ECDH', public: peer }, own.privateKey, 256);
    const info = joined(enc.encode(`crosswire phone 1|${this.nonce}|`), pcKey, mine);
    const bits = await crypto.subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: enc.encode(this.code), info },
      await crypto.subtle.importKey('raw', secret, 'HKDF', false, ['deriveBits']), 512);
    const key = (from, use) => crypto.subtle.importKey('raw', bits.slice(from, from + 32), 'AES-GCM', false, [use]);
    this.keys = { mine, toPc: await key(0, 'encrypt'), fromPc: await key(32, 'decrypt') };
  }

  async onFrame(data) {
    let item;
    try {
      if (this.nonce === null) {
        const v = JSON.parse(data);
        if (typeof v.challenge !== 'string') throw new Error('no challenge');
        this.nonce = v.challenge;
        if (v.key !== undefined) await this.startEncryption(Uint8Array.from(atob(v.key), (c) => c.charCodeAt(0)));
        item = { challenge: true };
      } else if (this.encrypted) {
        const plain = await crypto.subtle.decrypt(gcm(this.recvSeq), this.keys.fromPc, data);
        this.recvSeq++;
        item = { msg: JSON.parse(dec.decode(plain)) };
      } else {
        const v = JSON.parse(data);
        const ok = await crypto.subtle.verify('HMAC', this.key, fromHex(v.mac),
          enc.encode(`c|${this.nonce}|${this.recvSeq}|${v.m}`));
        if (!ok) throw new Error('bad MAC');
        this.recvSeq++;
        item = { msg: JSON.parse(v.m) };
      }
    } catch (e) {
      item = { error: e };
    }
    if (this.waiter) { const w = this.waiter; this.waiter = null; w.resolve(item); } else this.queue.push(item);
  }

  next(timeoutMs = 10000) {
    if (this.queue.length) return Promise.resolve(this.queue.shift());
    if (this.closed) return Promise.reject(new Error('connection closed'));
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => { this.waiter = null; reject(new Error('timed out')); }, timeoutMs);
      this.waiter = { resolve: (x) => { clearTimeout(t); resolve(x); }, reject: (e) => { clearTimeout(t); reject(e); } };
    });
  }

  async recv(timeoutMs) {
    const item = await this.next(timeoutMs);
    if (item.error) throw item.error;
    if (!item.msg) throw new Error('unexpected frame');
    return item.msg;
  }

  // Messages go out one at a time, in the order of their sequence numbers (encrypting is asynchronous).
  send(msg) {
    const run = async () => {
      const m = JSON.stringify(msg);
      if (this.encrypted) {
        const sealed = new Uint8Array(await crypto.subtle.encrypt(gcm(this.sendSeq), this.keys.toPc, enc.encode(m)));
        // The PC needs this side's key to read the first message.
        this.ws.send(this.sendSeq++ === 0 ? joined(this.keys.mine, sealed) : sealed);
        return;
      }
      const mac = await crypto.subtle.sign('HMAC', this.key, enc.encode(`p|${this.nonce}|${this.sendSeq}|${m}`));
      this.sendSeq++;
      this.ws.send(JSON.stringify({ m, mac: hex(mac) }));
    };
    const p = (this.sending || Promise.resolve()).then(run);
    this.sending = p.catch(() => {});
    return p;
  }

  close() { try { this.ws.close(); } catch { /* already closed */ } }
}

async function openControl(host, port, code, timeoutMs = 8000) {
  const unreachable = new Error(`Could not reach ${host}:${port}. Is the PC showing its QR code, and is the phone on the same Wi-Fi?`);
  const key = await hmacKey(code);
  const ws = new WebSocket(`ws://${host}:${port}/`);
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => { try { ws.close(); } catch { /* ignore */ } reject(unreachable); }, timeoutMs);
    ws.onopen = () => { clearTimeout(t); resolve(); };
    ws.onerror = ws.onclose = () => { clearTimeout(t); reject(unreachable); };
  });
  const ctl = new Control(ws, code, key); // takes over the handlers; the challenge arrives as the first frame
  const first = await ctl.next(8000);
  if (!first.challenge) throw new Error('The PC did not answer like Crosswire.');
  return ctl;
}

// ---------------------------------------------------------------------------------------------
// Negotiation (same rules as wire.rs `negotiate`)
// ---------------------------------------------------------------------------------------------

function wantedIntents() {
  const out = [];
  if ($('hear').checked) out.push({ kind: 'system_audio', role: 'play' });
  if ($('micSend').checked) out.push({ kind: 'microphone', role: 'send' });
  if ($('camSend').checked) out.push({ kind: 'camera', role: 'send' });
  return out;
}

function negotiate(local, peer) {
  const opposite = (r) => (r === 'send' ? 'play' : 'send');
  const out = local.filter((l) => peer.some((p) => p.kind === l.kind && p.role === opposite(l.role)));
  out.sort((a, b) => KINDS.indexOf(a.kind) - KINDS.indexOf(b.kind));
  return out.filter((x, i) => i === 0 || out[i - 1].kind !== x.kind);
}

function describe(intents) {
  return intents.length
    ? intents.map((i) => `${i.role === 'send' ? 'send' : 'play'} ${KIND_LABEL[i.kind].toLowerCase()}`).join(', ')
    : 'nothing';
}

// ---------------------------------------------------------------------------------------------
// Media
// ---------------------------------------------------------------------------------------------

let session = null; // { ctl, pc, tracks, statsTimer, stopped }

const VIDEO_FPS = 30; // what is sent

/**
 * The frame rate to ask the camera for. In dim light a camera takes longer pictures, and so fewer: down to the lowest
 * rate of the range it is held to. The browser engine picks that range from the rate asked for, and at 30 it prefers
 * one that goes far down (10 to 30, say), which makes the picture stutter and late. If asking for 60 gets a range that
 * stays higher, ask for 60; still only 30 are sent.
 */
function cameraRate(facing) {
  try {
    const ranges = JSON.parse(android.cameraRates())[facing];
    const lowest = (rate) => engineRange(ranges, rate)[0];
    if (lowest(60) >= 24 && lowest(60) > lowest(30)) return 60;
  } catch { /* a browser, or an older app around this page */ }
  return VIDEO_FPS;
}

/** The range Chromium's camera code picks (getClosestFramerateRange in its VideoCapture.java, same numbers). */
function engineRange(ranges, rate) {
  const cost = (v, limit, low, high) => (v < limit ? v * low : limit * low + (v - limit) * high);
  const total = ([min, max]) => cost(min, 8, 1, 4) + cost(Math.abs(rate - max), 5, 1, 3);
  return ranges.reduce((best, r) => (total(r) < total(best) ? r : best));
}

function videoConstraints(facing) {
  const hd = prefs.quality === '1080';
  return { facingMode: facing, width: { ideal: hd ? 1920 : 1280 }, height: { ideal: hd ? 1080 : 720 }, frameRate: { ideal: cameraRate(facing) } };
}

async function captureFor(active) {
  const tracks = {};
  const wantMic = active.some((i) => i.kind === 'microphone' && i.role === 'send');
  const wantCam = active.some((i) => i.kind === 'camera' && i.role === 'send');
  if (!wantMic && !wantCam) return { stream: null, tracks };
  const constraints = {};
  if (wantMic) constraints.audio = { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true };
  if (wantCam) constraints.video = videoConstraints($('facing').value);
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia(constraints);
  } catch (e) {
    throw new Error(`The phone would not give access to the ${[wantMic && 'microphone', wantCam && 'camera'].filter(Boolean).join(' / ')} (${e.name}). Allow it in the phone's settings for this app.`);
  }
  tracks.audio = stream.getAudioTracks()[0];
  tracks.video = stream.getVideoTracks()[0];
  return { stream, tracks };
}

function preferH264(transceiver) {
  try {
    const caps = RTCRtpReceiver.getCapabilities('video');
    const h264 = caps.codecs.filter((c) => /h264/i.test(c.mimeType));
    // "rtx" carries packets that are sent again. Without it in the list, a lost packet damages the picture until the
    // next keyframe, because the PC cannot ask for it.
    const again = caps.codecs.filter((c) => /\/rtx$/i.test(c.mimeType));
    if (h264.length) transceiver.setCodecPreferences([...h264, ...again]);
  } catch { /* browser without codec preferences: negotiate whatever matches */ }
}

/**
 * Each packet of the microphone also holds the one before it (RED, RFC 2198): one that gets lost is there 10 ms later,
 * without asking for it. PCs that do not know this leave it out of their answer.
 */
function preferRedundantSound(transceiver) {
  try {
    const { codecs } = RTCRtpSender.getCapabilities('audio');
    const red = codecs.filter((c) => /\/red$/i.test(c.mimeType));
    const opus = codecs.filter((c) => /\/opus$/i.test(c.mimeType));
    if (red.length && opus.length) transceiver.setCodecPreferences([...red, ...opus]);
  } catch { /* browser without codec preferences */ }
}

/** Highest video bitrate, and the one to begin with (WebRTC would start at 0.3 Mbps, with a small picture). */
function videoRate() {
  return prefs.quality === '1080' ? { max: 10_000_000, start: 4_000_000 } : { max: 6_000_000, start: 2_500_000 };
}

/**
 * What the phone should send, written into the PC's answer: that is where WebRTC takes it from.
 *
 * WebRTC's own estimate of what the network carries gives way to all other traffic, down to a few kbit/s next to a long
 * download. A PC that works this out better (`byPc`, see limitVideo) switches it off: without the "transport-cc"
 * reports it does not look at delays, and it has a lower limit.
 */
function tuneAnswer(sdp, byPc) {
  const [start, max] = [videoRate().start, videoRate().max].map((bps) => Math.round(bps / 1000));
  const rates = `x-google-start-bitrate=${start}` + (byPc ? `;x-google-min-bitrate=${start};x-google-max-bitrate=${max}` : '');
  if (byPc) sdp = sdp.replace(/^a=(rtcp-fb:\S+ transport-cc|extmap:\S+ \S+transport-wide-cc\S*)\r\n/gm, '');
  return sdp.split(/(?=^m=)/m).map((part) => {
    // Sound in packets of 10 ms instead of 20: a packet can only leave once all of it is recorded.
    if (part.startsWith('m=audio')) return part.replace(/\r\n$/, '\r\na=ptime:10\r\n');
    if (part.startsWith('m=video')) return part.replace(/^(a=fmtp:\d+ .*profile-level-id=[^\r]*)/gm, `$1;${rates}`);
    return part;
  }).join('');
}

/** Change how a track is sent. Returns whether the browser takes it: older ones do not know every setting. */
async function setSending(sender, change) {
  try {
    const p = sender.getParameters();
    p.encodings = p.encodings?.length ? p.encodings : [{}];
    change(p, p.encodings[0]);
    await sender.setParameters(p);
    return true;
  } catch { return false; }
}

/** Picture heights, and the bitrate from which each looks better than the next smaller one. */
const SIZES = [[1080, 3_600_000], [720, 1_600_000], [540, 900_000], [360, 350_000], [240, 0]];

/**
 * The PC says how much video the network carries (phone_rate.rs): hold the encoder to that, with a picture size to
 * match. WebRTC would choose the size too, but it starts small, takes long to go up, and goes back and forth, and every
 * change costs a keyframe and, on many phones, a new start of the encoder.
 */
function limitVideo(s, bps) {
  if (!(bps > 0)) return;
  s.allowed = Math.min(Math.round(bps), videoRate().max);
  tuneVideo(s);
}

/** Runs when the PC sends a new bitrate, and once a second. */
function tuneVideo(s) {
  const sender = s.pc.getSenders().find((x) => x.track?.kind === 'video');
  if (!sender || !s.allowed) return;
  s.tuning = (s.tuning || Promise.resolve()).then(() => {
    const { width, height } = sender.track.getSettings();
    const full = Math.min(width, height) || 720;
    const was = Math.min(s.size || full, full);
    const best = (room) => SIZES.find(([h, needs]) => h <= full && needs * room <= s.allowed)?.[0] ?? full;
    // Larger with some room to spare. Smaller when this has been too much for a while (the PC sometimes asks for less
    // for just a second), or is far too much.
    const [smaller, larger] = [best(1) < was, best(1.25) > was];
    s.sizeOffSince = smaller || larger ? s.sizeOffSince || performance.now() : null;
    const long = s.sizeOffSince && performance.now() - s.sizeOffSince > (smaller ? 1500 : 4000);
    const farTooMuch = s.allowed * 3 < (SIZES.find(([h]) => h <= was)?.[1] ?? 0);
    if (long || farTooMuch) {
      s.size = smaller ? best(1) : best(1.25);
      s.sizeOffSince = null;
    }
    if (s.sent === `${s.allowed} ${s.size} ${full}`) return null;
    s.sent = `${s.allowed} ${s.size} ${full}`;
    return setSending(sender, (p, encoding) => {
      encoding.maxBitrate = s.allowed;
      if (s.ownSize) encoding.scaleResolutionDownBy = full / Math.min(s.size || full, full);
    });
  });
}

function gatheringDone(pc, ms = 2000) {
  return new Promise((resolve) => {
    if (pc.iceGatheringState === 'complete') return resolve();
    const t = setTimeout(resolve, ms);
    pc.addEventListener('icegatheringstatechange', () => {
      if (pc.iceGatheringState === 'complete') { clearTimeout(t); resolve(); }
    });
  });
}

/** A PC often has several addresses (Wi-Fi, Ethernet, virtual adapters): try each until one answers. */
async function openControlAny(hosts, port, code) {
  if (hosts.length === 1) return openControl(hosts[0], port, code);
  let last;
  for (const h of hosts) {
    setState('Connecting...', '', `${h}:${port}`);
    try { return await openControl(h, port, code, 3000); } catch (e) { last = e; }
  }
  throw last;
}

async function startSession(hosts, port, code) {
  const local = wantedIntents();
  if (local.length === 0) throw new Error('Choose at least one thing for the phone to do.');

  setState('Connecting...', '', `${hosts[0]}:${port}`);
  const ctl = await openControlAny(hosts, port, code);
  const name = (android && android.deviceName && android.deviceName()) || 'Android phone';
  await ctl.send({ type: 'hello', version: PROTOCOL_VERSION, name, streams: local, features: ['bitrate', 'encrypted'] });

  let reply;
  try {
    reply = await ctl.recv(10000);
  } catch (e) {
    ctl.close();
    throw new Error(e.message === 'connection closed' ? 'The PC closed the connection - most likely the pairing code is wrong.' : e.message);
  }
  if (reply.type === 'error') { ctl.close(); throw new Error(reply.message); }
  if (reply.type !== 'hello') { ctl.close(); throw new Error('Unexpected reply from the PC.'); }
  if (reply.version !== PROTOCOL_VERSION) { ctl.close(); throw new Error('The PC app and this app are different versions. Update both.'); }
  const active = negotiate(local, reply.streams);
  if (active.length === 0) {
    ctl.close();
    throw new Error(`Nothing to stream: the phone wants to ${describe(local)}, the PC wants to ${describe(reply.streams)}. On the PC pick the "Phone" setup (or matching Send/Receive settings).`);
  }
  setState('Pairing...', '', `${reply.name}: ${describe(active)}`);

  const { stream, tracks } = await captureFor(active);
  const pc = new RTCPeerConnection({ iceServers: [], bundlePolicy: 'max-bundle' });
  const s = { ctl, pc, stream, tracks, statsTimer: null, stopped: false, active, peerName: reply.name, hosts, port, code, features: reply.features || [] };

  const remoteAudio = $('remoteAudio');
  pc.ontrack = (ev) => {
    remoteAudio.srcObject = ev.streams[0] || new MediaStream([ev.track]);
    remoteAudio.play().catch(() => log('Tap the screen to start the PC sound.', 'warn'));
  };

  for (const intent of active) {
    const isVideo = intent.kind === 'camera';
    if (intent.role === 'send') {
      const track = isVideo ? tracks.video : tracks.audio;
      const t = pc.addTransceiver(track, { direction: 'sendonly', streams: [stream] });
      // Marks the packets as live sound and video. Wi-Fi sends those before downloads (WMM), and so do some routers.
      await setSending(t.sender, (p, encoding) => { encoding.networkPriority = 'high'; });
      if (isVideo) {
        preferH264(t);
        await setSending(t.sender, (p, encoding) => {
          encoding.maxBitrate = videoRate().max;
          encoding.maxFramerate = VIDEO_FPS;
          p.degradationPreference = 'maintain-framerate';
        });
        // Where the PC says how much may be sent, the size is chosen here as well (see tuneVideo).
        s.ownSize = s.features.includes('bitrate')
          && await setSending(t.sender, (p) => { p.degradationPreference = 'maintain-framerate-and-resolution'; });
      } else {
        preferRedundantSound(t);
        // Twice what the browser gives a voice.
        await setSending(t.sender, (p, encoding) => { encoding.maxBitrate = 64_000; });
      }
    } else {
      const t = pc.addTransceiver(isVideo ? 'video' : 'audio', { direction: 'recvonly' });
      if (isVideo) preferH264(t);
    }
  }

  if (tracks.video) {
    showSelf(tracks.video);
  }

  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await gatheringDone(pc);
  await ctl.send({ type: 'offer', sdp: pc.localDescription.sdp, kinds: active.map((i) => i.kind) });

  const answer = await ctl.recv(10000);
  if (answer.type === 'error') throw new Error(answer.message);
  if (answer.type !== 'answer') throw new Error('Unexpected reply from the PC.');
  await pc.setRemoteDescription({ type: 'answer', sdp: tuneAnswer(answer.sdp, s.features.includes('bitrate')) });

  return s;
}

function watch(s) {
  const done = new Promise((resolve) => {
    const finish = (why) => { if (!s.ended) { s.ended = true; resolve(why); } };
    // 'disconnected' is often momentary (a Wi-Fi hiccup, the screen waking up) and recovers by itself;
    // only give up on it after a while. 'failed' and 'closed' are final.
    let graceTimer = null;
    s.pc.onconnectionstatechange = () => {
      const st = s.pc.connectionState;
      if (st === 'connected') {
        clearTimeout(graceTimer);
        graceTimer = null;
        setState('Streaming', 'ok', 'Connected to ' + s.peerName);
        if (!s.since) s.since = Date.now();
        android?.setStreaming?.(true);
        android?.setRotation?.(true); // stays on while reconnecting, so the screen does not flip back and forth
        rememberPc(s);
      } else if (st === 'disconnected') {
        setState('Connection interrupted...', 'warn', 'Waiting for it to recover');
        graceTimer ??= setTimeout(() => finish('connection disconnected'), 8000);
      } else if (st === 'failed' || st === 'closed') {
        clearTimeout(graceTimer);
        finish('connection ' + st);
      }
    };
    // The control channel stays open for the whole session; the PC says goodbye through it.
    (async () => {
      for (;;) {
        try {
          const m = await s.ctl.recv(60 * 60 * 1000);
          if (m.type === 'bitrate' && m.kind === 'camera') limitVideo(s, m.bps);
          if (m.type === 'bye') { s.byed = true; finish('The PC ended the session.'); return; }
        } catch { finish('connection closed'); return; }
      }
    })();
    s.stop = () => { s.stopped = true; finish('stopped'); };
  });

  // Live numbers for the user.
  let last = { t: performance.now(), sent: 0, recv: 0 };
  s.statsTimer = setInterval(async () => {
    if (s.since) $('liveTime').textContent = fmtDuration(Date.now() - s.since);
    try {
      const rep = await s.pc.getStats();
      let sent = 0, recv = 0, rtt = null, fps = null, w = 0, h = 0;
      rep.forEach((r) => {
        if (r.type === 'outbound-rtp') { sent += r.bytesSent || 0; if (r.kind === 'video') { fps = r.framesPerSecond ?? fps; w = r.frameWidth || w; h = r.frameHeight || h; } }
        if (r.type === 'inbound-rtp') recv += r.bytesReceived || 0;
        if (r.type === 'candidate-pair' && r.state === 'succeeded' && r.nominated) rtt = r.currentRoundTripTime ?? rtt;
      });
      reportDelay(s, rep);
      watchLight(s, rep);
      tuneVideo(s);
      const now = performance.now();
      const dt = (now - last.t) / 1000;
      const kbps = (a, b) => Math.max(0, Math.round(((a - b) * 8) / dt / 1000));
      const items = [['Sending', kbps(sent, last.sent) + ' kbps'], ['Receiving', kbps(recv, last.recv) + ' kbps']];
      if (rtt !== null) items.push(['Round trip', Math.round(rtt * 1000) + ' ms']);
      if (fps) items.push(['Camera', `${w}x${h} @ ${Math.round(fps)} fps`]);
      $('stats').innerHTML = items.map(([k, v]) => `<div><dt>${k}</dt><dd>${v}</dd></div>`).join('');
      last = { t: now, sent, recv };
    } catch { /* connection going away */ }
  }, 1000);
  return done;
}

/** Say so, once, when the camera itself is slow for a while: that is dim light, and only the person can change it. */
function watchLight(s, rep) {
  if (!android?.cameraRates || s.toldDark || !s.tracks.video?.enabled) return;
  let fps = null;
  rep.forEach((r) => { if (r.type === 'media-source' && r.kind === 'video') fps = r.framesPerSecond ?? fps; });
  s.slowFor = fps && fps < 20 ? (s.slowFor || 0) + 1 : 0;
  if (s.slowFor < 8) return;
  s.toldDark = true;
  const light = $('torchBtn').hidden ? 'More light' : 'More light (or the Light button)';
  log(`The camera only takes ${Math.round(fps)} pictures a second, probably because it is dark here. ${light} may help.`);
  toast(`The camera is slow, probably because it is dark here. ${light} may help.`);
}

/** Tell the PC how long the phone's own part takes, for its delay readout (only PCs that know the message). */
function reportDelay(s, rep) {
  if (!s.features.includes('latency')) return;
  const send = (kind, ms, atLeast) => {
    if (ms > 0 && ms < 2000) s.ctl.send({ type: 'latency', kind, capture_ms: Math.round(ms), at_least: atLeast }).catch(() => {});
  };
  // One packet of sound plus what the Opus encoder looks ahead. The phone does not say how long its microphone and
  // echo cancelling take beyond the buffer it reports, so this is a lower limit.
  if (s.tracks.audio) send('microphone', (s.tracks.audio.getSettings().latency || 0) * 1000 + 10 + 6.5, true);
  if (s.tracks.video && s.cameraAge != null) {
    let encode = 0;
    rep.forEach((r) => {
      if (r.type !== 'outbound-rtp' || r.kind !== 'video') return;
      const was = s.encoded || { time: 0, frames: 0 };
      const frames = r.framesEncoded - was.frames;
      if (frames > 0) encode = ((r.totalEncodeTime - was.time) / frames) * 1000;
      s.encoded = { time: r.totalEncodeTime, frames: r.framesEncoded };
    });
    send('camera', s.cameraAge + encode, false);
  }
}

/** Keep `s.cameraAge`: how old the camera's frames are when they reach the page, in ms. */
function watchCameraAge(s) {
  const view = $('selfView');
  if (!view.requestVideoFrameCallback) return;
  const next = () => view.requestVideoFrameCallback((now, frame) => {
    if (s.ended) return;
    if (frame.captureTime) {
      const age = Math.max(0, performance.now() - frame.captureTime);
      s.cameraAge = s.cameraAge == null ? age : s.cameraAge + (age - s.cameraAge) / 10;
    }
    next();
  });
  next();
}

async function teardown(s, sayBye) {
  clearInterval(s.statsTimer);
  stopViz();
  if (sayBye) { try { await s.ctl.send({ type: 'bye' }); } catch { /* already gone */ } }
  s.ctl.close();
  s.pc.close();
  s.stream?.getTracks().forEach((t) => t.stop());
  $('selfView').srcObject = null;
  $('selfView').hidden = true;
  $('remoteAudio').srcObject = null;
  $('stats').innerHTML = '';
  android?.setStreaming?.(false);
}

function fmtDuration(ms) {
  const t = Math.floor(ms / 1000);
  const h = Math.floor(t / 3600);
  const m = Math.floor((t % 3600) / 60);
  const ss = String(t % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

// ---------------------------------------------------------------------------------------------
// Live controls
// ---------------------------------------------------------------------------------------------

function setCtl(id, off, iconOn, iconOff, labelOn, labelOff) {
  const b = $(id);
  b.classList.toggle('off', off);
  b.querySelector('use').setAttribute('href', '#i-' + (off ? iconOff : iconOn));
  b.querySelector('span:last-child').textContent = off ? labelOff : labelOn;
}

/** The phone's own picture. A new source pauses the element, so it has to be played again each time. */
function showSelf(track) {
  const view = $('selfView');
  view.srcObject = new MediaStream([track]);
  view.classList.toggle('mirror', $('facing').value === 'user');
  view.hidden = false;
  view.play().catch(() => {});
}

function showLive(s) {
  const has = (kind, role) => s.active.some((i) => i.kind === kind && i.role === role);
  const video = s.tracks.video;
  $('micBtn').hidden = !s.tracks.audio;
  $('camBtn').hidden = $('flipBtn').hidden = !video;
  $('soundBtn').hidden = !has('system_audio', 'play');
  // Document camera: a still photo for the PC's clipboard (PCs that understand it say so in their hello).
  const photos = video && s.features.includes('photo');
  $('photoBtn').hidden = !photos || !s.ctl.encrypted;
  if (photos && !s.ctl.encrypted) log('Photo is off, because the Crosswire on the PC is too old to encrypt it. Update it to send photos.');
  android?.setMicState?.(!!s.tracks.audio, false);
  setCtl('micBtn', false, 'mic', 'mic-off', 'Mute', 'Unmute');
  setCtl('camBtn', false, 'video', 'video-off', 'Camera', 'Camera off');
  setCtl('soundBtn', $('remoteAudio').muted, 'volume', 'volume-off', 'Sound', 'Muted');
  $('camOff').hidden = true;
  $('stage').classList.toggle('has-video', !!video);
  if (video) {
    showSelf(video);
    watchCameraAge(s);
  }
  updateTorch(s);
  $('liveTime').textContent = '0:00';
  startViz(s);
}

function updateTorch(s) {
  const v = s.tracks.video;
  let can = false;
  try { can = !!(v && v.getCapabilities && v.getCapabilities().torch); } catch { /* not supported */ }
  $('torchBtn').hidden = !can;
  s.torch = false;
  setCtl('torchBtn', false, 'torch', 'torch', 'Light', 'Light on');
}

$('micBtn').onclick = () => {
  const a = session?.tracks.audio;
  if (!a) return;
  a.enabled = !a.enabled;
  setCtl('micBtn', !a.enabled, 'mic', 'mic-off', 'Mute', 'Unmute');
  android?.setMicState?.(true, !a.enabled);
};
// Notification and Quick Settings buttons.
window.onNativeAction = (action) => {
  if (action === 'mute') $('micBtn').click();
  else if (action === 'stop') $('stopBtn').click();
};

// Photo: the camera's full resolution where the phone offers it, else the current video frame. Drawn on a canvas
// so the picture is upright, then sent as a JPEG in pieces.
const PHOTO_PIECE = 192 * 1024;
async function takePhoto(track) {
  let source = null;
  if ('ImageCapture' in window) {
    const ic = new ImageCapture(track);
    try { source = await createImageBitmap(await ic.takePhoto()); } catch { /* not offered: use a video frame */ }
    if (!source) { try { source = await ic.grabFrame(); } catch { /* fall back to the preview */ } }
  }
  const canvas = document.createElement('canvas');
  const view = $('selfView');
  const w = source ? source.width : view.videoWidth;
  const h = source ? source.height : view.videoHeight;
  if (!w || !h) throw new Error('the camera has no picture yet');
  canvas.width = w;
  canvas.height = h;
  canvas.getContext('2d').drawImage(source || view, 0, 0, w, h);
  source?.close?.();
  return new Promise((resolve, reject) => canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('could not make the picture'))), 'image/jpeg', 0.92));
}
$('photoBtn').onclick = async () => {
  const s = session;
  const v = s?.tracks.video;
  if (!v || $('photoBtn').disabled) return;
  $('photoBtn').disabled = true;
  try {
    const blob = await takePhoto(v);
    const bytes = new Uint8Array(await blob.arrayBuffer());
    const count = Math.ceil(bytes.length / PHOTO_PIECE);
    for (let i = 0; i < count; i++) {
      const piece = bytes.subarray(i * PHOTO_PIECE, (i + 1) * PHOTO_PIECE);
      let bin = '';
      for (let j = 0; j < piece.length; j += 0x8000) bin += String.fromCharCode(...piece.subarray(j, j + 0x8000));
      await s.ctl.send({ type: 'photo_chunk', index: i, count, data: btoa(bin) });
    }
    toast("Photo sent: it is on the PC's clipboard.", '');
  } catch (e) {
    log(`Could not take the photo (${e.message || e}).`, 'warn');
  } finally {
    $('photoBtn').disabled = false;
  }
};
$('camBtn').onclick = () => {
  const v = session?.tracks.video;
  if (!v) return;
  v.enabled = !v.enabled; // a disabled track sends black frames: the PC keeps its camera
  setCtl('camBtn', !v.enabled, 'video', 'video-off', 'Camera', 'Camera off');
  $('camOff').hidden = v.enabled;
};
$('soundBtn').onclick = () => {
  const a = $('remoteAudio');
  a.muted = !a.muted;
  setCtl('soundBtn', a.muted, 'volume', 'volume-off', 'Sound', 'Muted');
};
$('torchBtn').onclick = async () => {
  const s = session;
  if (!s?.tracks.video) return;
  try {
    await s.tracks.video.applyConstraints({ advanced: [{ torch: !s.torch }] });
    s.torch = !s.torch;
    $('torchBtn').classList.toggle('off', s.torch);
    $('torchBtn').querySelector('span:last-child').textContent = s.torch ? 'Light on' : 'Light';
  } catch { log('This camera has no light.', 'warn'); }
};
async function openCamera(facing) {
  return (await navigator.mediaDevices.getUserMedia({ video: videoConstraints(facing) })).getVideoTracks()[0];
}
$('flipBtn').onclick = async () => {
  const s = session;
  const old = s?.tracks.video;
  if (!old) return;
  const facing = $('facing').value === 'user' ? 'environment' : 'user';
  $('flipBtn').disabled = true;
  try {
    old.stop(); // many phones can only open one camera at a time
    let now = facing;
    let fresh;
    try {
      fresh = await openCamera(facing);
    } catch (e) {
      log(`Could not switch camera (${e.name || e}).`, 'warn');
      now = $('facing').value; // the old one is closed by now: open it again
      fresh = await openCamera(now);
    }
    if (session !== s) { fresh.stop(); return; } // stopped in the meantime
    fresh.enabled = old.enabled;
    const sender = s.pc.getSenders().find((x) => x.track === old || x.track?.kind === 'video');
    await sender?.replaceTrack(fresh);
    s.stream?.removeTrack(old);
    s.stream?.addTrack(fresh);
    s.tracks.video = fresh;
    setFacing(now);
    showSelf(fresh);
    updateTorch(s);
  } catch (e) {
    log(`The camera did not start again (${e.name || e}). Stop and connect again.`, 'warn');
  } finally {
    $('flipBtn').disabled = false;
  }
};

// Sound visualiser: a plain scope trace of the microphone (or the PC's sound), with a level readout.
let viz = null;
function startViz(s) {
  stopViz();
  const canvas = $('viz');
  const ctx2d = canvas.getContext('2d');
  let src = s.tracks.audio ? new MediaStream([s.tracks.audio]) : null;
  let analyser = null, ac = null;
  const connect = (stream) => {
    try {
      ac = new AudioContext();
      analyser = ac.createAnalyser();
      analyser.fftSize = 1024;
      ac.createMediaStreamSource(stream).connect(analyser);
    } catch { analyser = null; }
  };
  if (src) connect(src);
  const wave = new Uint8Array(1024);
  const css = getComputedStyle($('stage')); // the stage sets its own (always dark) colours
  const color = (name) => css.getPropertyValue(name).trim();
  let peak = 0;
  const draw = () => {
    if (!viz) return;
    if (!analyser && $('remoteAudio').srcObject) connect($('remoteAudio').srcObject);
    // Match the canvas to its box so lines stay crisp.
    const dpr = window.devicePixelRatio || 1;
    const W = Math.round(canvas.clientWidth * dpr), H = Math.round(canvas.clientHeight * dpr);
    if (W && H && (canvas.width !== W || canvas.height !== H)) { canvas.width = W; canvas.height = H; }
    const mid = H / 2;
    ctx2d.clearRect(0, 0, W, H);
    const muted = s.tracks.audio && !s.tracks.audio.enabled;
    const live = analyser && !muted;
    if (live) analyser.getByteTimeDomainData(wave); else wave.fill(128);
    // graticule
    ctx2d.strokeStyle = color('--line'); ctx2d.lineWidth = dpr;
    ctx2d.beginPath();
    for (let i = 1; i < 4; i++) { const y = Math.round((H * i) / 4) + 0.5; ctx2d.moveTo(0, y); ctx2d.lineTo(W, y); }
    for (let i = 1; i < 8; i++) { const x = Math.round((W * i) / 8) + 0.5; ctx2d.moveTo(x, 0); ctx2d.lineTo(x, H); }
    ctx2d.stroke();
    // trace
    let sum = 0;
    ctx2d.strokeStyle = muted ? color('--fg-3') : color('--send');
    ctx2d.lineWidth = 2 * dpr; ctx2d.lineJoin = 'round';
    ctx2d.beginPath();
    const n = wave.length;
    for (let i = 0; i < n; i++) {
      const v = (wave[i] - 128) / 128;
      sum += v * v;
      const x = (i / (n - 1)) * W, y = mid - v * mid * 0.9;
      if (i) ctx2d.lineTo(x, y); else ctx2d.moveTo(x, y);
    }
    ctx2d.stroke();
    // level readout (dBFS, held peak decays slowly)
    const rms = Math.sqrt(sum / n);
    const db = rms > 0 ? Math.max(-60, 20 * Math.log10(rms)) : -60;
    peak = Math.max(db, peak - 0.4);
    ctx2d.fillStyle = color('--fg-2');
    ctx2d.font = `${Math.round(13 * dpr)}px ${color('--mono')}`;
    ctx2d.textAlign = 'right'; ctx2d.textBaseline = 'bottom';
    const name = muted ? 'muted' : s.tracks.audio ? 'mic' : 'sound';
    ctx2d.fillText(`${name}  ${peak <= -59.5 ? '-inf' : peak.toFixed(0)} dB`, W - 10 * dpr, H - 8 * dpr);
    viz.raf = requestAnimationFrame(draw);
  };
  viz = { raf: 0, close: () => { try { ac?.close(); } catch { /* ignore */ } } };
  viz.raf = requestAnimationFrame(draw);
}
function stopViz() {
  if (!viz) return;
  cancelAnimationFrame(viz.raf);
  viz.close();
  viz = null;
}

// ---------------------------------------------------------------------------------------------
// Preferences and the remembered PC
// ---------------------------------------------------------------------------------------------

const PREFS_KEY = 'crosswire-phone-v1';
const prefs = { mic: true, cam: false, hear: false, facing: 'user', quality: '720', pc: null };
function loadPrefs() {
  try { Object.assign(prefs, JSON.parse(localStorage.getItem(PREFS_KEY) || '{}')); } catch { /* fresh */ }
  try { if (!prefs.pc && localStorage.getItem('crosswire-host')) prefs.lastHost = localStorage.getItem('crosswire-host'); } catch { /* ignore */ }
}
function savePrefs() { try { localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* ignore */ } }

function rememberPc(s) {
  prefs.pc = { hosts: s.hosts, port: s.port, code: s.code, name: s.peerName };
  savePrefs();
}
function renderSaved() {
  const pc = prefs.pc;
  $('saved').hidden = $('reconnectBtn').hidden = !pc;
  if (pc) $('savedName').textContent = pc.name;
  $('manualHint').textContent = android?.scanQr ? 'Type the code instead' : 'Enter the address and code';
  if (!android?.scanQr && !pc) $('manual').open = true;
}
$('forgetBtn').onclick = () => { prefs.pc = null; savePrefs(); renderSaved(); };
$('reconnectBtn').onclick = () => { const pc = prefs.pc; if (pc) run(pc.hosts, pc.port, pc.code, true); };

function setFacing(v) {
  $('facing').value = v;
  prefs.facing = v; savePrefs();
  document.querySelectorAll('#facingSeg button').forEach((b) => b.classList.toggle('on', b.dataset.v === v));
}
function setQuality(v) {
  prefs.quality = v; savePrefs();
  document.querySelectorAll('#qualitySeg button').forEach((b) => b.classList.toggle('on', b.dataset.v === v));
}
document.querySelectorAll('#facingSeg button').forEach((b) => (b.onclick = () => setFacing(b.dataset.v)));
document.querySelectorAll('#qualitySeg button').forEach((b) => (b.onclick = () => setQuality(b.dataset.v)));

// ---------------------------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------------------------

let userStopped = false;
let running = false;

function setRunning(on) {
  running = on;
  for (const id of ['connectBtn', 'scanBtn', 'reconnectBtn', 'host', 'code', 'micSend', 'camSend', 'hear']) {
    const el = $(id); if (el) el.disabled = on;
  }
  $('stopBtn').disabled = !on;
  document.body.classList.toggle('live', on);
  if (!on) android?.setRotation?.(false);
  $('setupView').hidden = on;
  $('status').hidden = !on;
  $('topChip').hidden = !on;
  if (!on) { stopViz(); renderSaved(); }
}

async function run(hosts, port, code, fromSaved = false) {
  userStopped = false;
  setRunning(true);
  $('stage').classList.toggle('has-video', $('camSend').checked);
  $('liveTime').textContent = '--:--';
  for (const id of ['micBtn', 'camBtn', 'flipBtn', 'torchBtn', 'soundBtn', 'photoBtn']) $(id).hidden = true;
  let attempt = 0;
  let everConnected = false;
  let problem = null;
  while (!userStopped) {
    let s;
    try {
      s = await startSession(hosts, port, code);
    } catch (e) {
      if (userStopped) break;
      if (!everConnected || attempt >= RECONNECT_TRIES) {
        problem = fromSaved && /pairing code is wrong/.test(e.message)
          ? `${prefs.pc?.name || 'The PC'} has a new pairing code. Scan its QR code again (or turn on "Keep the same phone code" on the PC).`
          : e.message;
        break;
      }
      attempt++;
      setState(`Reconnecting (try ${attempt})...`, 'warn', 'The connection dropped');
      await new Promise((r) => setTimeout(r, Math.min(attempt, 5) * 1000));
      continue;
    }
    session = s;
    everConnected = true;
    attempt = 0;
    showLive(s);
    const why = await watch(s);
    session = null;
    await teardown(s, s.stopped);
    if (userStopped || s.byed) { log(s.byed ? 'The PC ended the session.' : 'Stopped.'); break; }
    log(`Connection lost (${why}). Reconnecting...`, 'warn');
    setState('Reconnecting...', 'warn', 'The connection dropped');
    await new Promise((r) => setTimeout(r, 1000));
    attempt = 1;
  }
  setRunning(false);
  if (problem) { log(problem, 'error'); setState('Problem', 'err', problem); }
  else setState('Stopped');
}

$('stopBtn').onclick = () => { userStopped = true; session?.stop?.(); };

$('connectBtn').onclick = () => {
  let host = $('host').value.trim();
  let port = 47801;
  const m = host.match(/^(.*):(\d+)$/);
  if (m) { host = m[1]; port = Number(m[2]); }
  const code = normalizeCode($('code').value);
  if (!host) { $('manual').open = true; log('Enter the PC address (shown under the QR code).', 'warn'); return; }
  if (code.length !== 16) { $('manual').open = true; log('The pairing code has 16 letters and digits.', 'warn'); return; }
  try { localStorage.setItem('crosswire-host', host); } catch { /* ignore */ }
  // Addresses from a scanned QR code: use them all, in order, as long as the user didn't type another one.
  const scanned = window.pairHosts && window.pairHosts[0] === host ? window.pairHosts : [host];
  run(scanned, port, code);
};

function syncRoles() {
  $('camField').hidden = $('camHint').hidden = !$('camSend').checked;
  prefs.mic = $('micSend').checked; prefs.cam = $('camSend').checked; prefs.hear = $('hear').checked;
  savePrefs();
}
for (const id of ['micSend', 'hear']) $(id).addEventListener('change', syncRoles);
$('camSend').onchange = syncRoles;
$('activity').addEventListener('toggle', () => { if ($('activity').open) $('activityDot').hidden = true; });

/** `crosswire://pair?h=ip1,ip2&p=47801&c=CODE&n=Name`: fill in the form. */
function applyPairingUrl(text) {
  let u;
  try { u = new URL(text.trim()); } catch { return false; }
  if (u.protocol !== 'crosswire:') return false;
  const hosts = (u.searchParams.get('h') || '').split(',').filter(Boolean);
  const port = u.searchParams.get('p') || '47801';
  const code = u.searchParams.get('c') || '';
  if (!hosts.length || !code) return false;
  window.pairHosts = hosts;
  $('host').value = `${hosts[0]}:${port}`;
  $('code').value = code;
  return true;
}

window.onQrScanned = (text) => {
  if (applyPairingUrl(text)) { log('QR code read. Connecting...'); $('connectBtn').click(); }
  else log('That QR code is not from Crosswire.', 'warn');
};

// A crosswire:// link opened from outside (the camera app's QR reader, but also any web page): only fills in the form.
// Connecting sends this phone's microphone and camera, so that takes a press on Connect.
window.onPairingLink = (text) => {
  if (session) { log('A pairing link was opened. Stop this session first to use it.', 'warn'); return; }
  if (applyPairingUrl(text)) log('Pairing link read. Check the address, then press Connect.');
  else log('That link is not from Crosswire.', 'warn');
};

// Pasting a whole pairing link into the code box also works.
$('code').addEventListener('input', () => { if ($('code').value.startsWith('crosswire://')) applyPairingUrl($('code').value); });

(function init() {
  loadPrefs();
  $('micSend').checked = prefs.mic;
  $('camSend').checked = prefs.cam;
  $('hear').checked = prefs.hear;
  setFacing(prefs.facing);
  setQuality(prefs.quality);
  setRunning(false);
  if (android && android.scanQr) {
    $('scanBtn').hidden = false;
    $('scanBtn').onclick = () => android.scanQr();
  }
  try { $('host').value = localStorage.getItem('crosswire-host') || ''; } catch { /* ignore */ }
  // Test / deep-link convenience: ?link=crosswire%3A%2F%2Fpair%3F...
  const link = new URLSearchParams(location.search).get('link');
  if (link) window.onPairingLink(link);
  const q = new URLSearchParams(location.search);
  if (q.has('mic')) $('micSend').checked = q.get('mic') === '1';
  if (q.has('cam')) $('camSend').checked = q.get('cam') === '1';
  if (q.has('hear')) $('hear').checked = q.get('hear') === '1';
  syncRoles();
  renderSaved();
})();
