// Measures the phone page against the real PC side over a deliberately poor network: a UDP relay between the two
// loses packets, limits the bandwidth and adds delay. Prints one line of results as JSON.
//   node scripts/measure-phone.mjs <cli.exe> <phone-web> <output folder> <msedge.exe>
// Environment: LOSS (percent), BURST (ms without any packet, every 3 s), KBPS (limit, 0 for none), DELAY (ms each way),
// TIME (seconds measured, default 20), QUALITY (720 or 1080).
import { spawn } from 'node:child_process';
import dgram from 'node:dgram';
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';

const [cliExe, webDir, outDir, edgeExe] = process.argv.slice(2);
const num = (name, or) => Number(process.env[name] ?? or);
const [LOSS, BURST, KBPS, DELAY, SECONDS] = [num('LOSS', 0), num('BURST', 0), num('KBPS', 0), num('DELAY', 0), num('TIME', 20)];
const QUEUE_MS = 250; // how much a full link holds before it drops, like a Wi-Fi access point
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
fs.mkdirSync(outDir, { recursive: true });

// The relay: the browser only knows its address, the PC side sees its packets come from it.
const relay = dgram.createSocket('udp4');
let pc = null, phone = null, dropped = 0;
const queues = { up: [], down: [] };
const freeAt = { up: 0, down: 0 };
let pumping = false;
relay.on('message', (data, from) => {
  const up = !(pc && from.port === pc.port && from.address === pc.address);
  if (up) phone = from;
  const now = performance.now();
  const start = Math.max(now, freeAt[up ? 'up' : 'down']);
  const inBurst = BURST && now % 3000 < BURST;
  if (Math.random() * 100 < LOSS || inBurst || start - now > QUEUE_MS) { dropped++; return; }
  const sent = start + (KBPS ? (data.length * 8) / KBPS : 0);
  freeAt[up ? 'up' : 'down'] = sent;
  queues[up ? 'up' : 'down'].push({ data, at: sent + DELAY });
  if (!pumping) { pumping = true; pump(); }
});
// Node's timers are far too coarse for this, so it polls while packets are on their way.
function pump() {
  const now = performance.now();
  for (const [name, q] of Object.entries(queues)) {
    while (q.length && q[0].at <= now) {
      const { data } = q.shift();
      const to = name === 'up' ? pc : phone;
      if (to) relay.send(data, to.port, to.address);
    }
  }
  if (queues.up.length || queues.down.length) setImmediate(pump); else pumping = false;
}
await new Promise((r) => relay.bind(0, '0.0.0.0', r));

const CODE = 'ABCDEFGHIJKLMNOP';
const cli = spawn(cliExe, ['phone', '--mic', 'play', '--mic-wav', path.join(outDir, 'mic.wav'), '--camera', 'play',
  '--camera-file', path.join(outDir, 'cam.nv12'), '--code', CODE, '--port', '47812', '--loopback', '--seconds', String(SECONDS + 25)],
{ stdio: ['ignore', 'pipe', 'pipe'] });
let cliOut = '';
cli.stdout.on('data', (d) => (cliOut += d));
cli.stderr.on('data', (d) => (cliOut += d));

const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' };
const server = http.createServer((req, res) => {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname === '/relay') {
    pc = { address: url.searchParams.get('ip'), port: Number(url.searchParams.get('port')) };
    res.end(String(relay.address().port));
    return;
  }
  const f = path.join(webDir, url.pathname === '/' ? 'index.html' : url.pathname);
  fs.readFile(f, (err, data) => {
    if (err) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'content-type': types[path.extname(f)] || 'application/octet-stream' });
    res.end(data);
  });
}).listen(8766);

// In the page: hide the browser's own addresses from the PC, and give it the relay's instead of the PC's.
const patch = `(() => {
  const P = RTCPeerConnection.prototype;
  const local = Object.getOwnPropertyDescriptor(P, 'localDescription').get;
  Object.defineProperty(P, 'localDescription', { get() {
    const d = local.call(this);
    return d && { type: d.type, sdp: d.sdp.replace(/^a=candidate:.*\\r\\n/gm, '') };
  } });
  const set = P.setRemoteDescription;
  P.setRemoteDescription = async function (d) {
    window.testPc = this;
    const all = [...d.sdp.matchAll(/^a=candidate:\\S+ 1 udp \\d+ (\\S+) (\\d+) typ host.*$/gmi)];
    const c = all.find((m) => !m[1].startsWith('127.')) || all[0];
    const port = await (await fetch('/relay?ip=' + c[1] + '&port=' + c[2])).text();
    let first = true;
    const sdp = d.sdp.replace(/^a=candidate:.*\\r\\n/gm, () => {
      if (!first) return '';
      first = false;
      return 'a=candidate:1 1 udp 2130706431 ' + c[1] + ' ' + port + ' typ host\\r\\n';
    });
    return set.call(this, { type: d.type, sdp });
  };
})()`;

const profile = path.join(outDir, 'edge-profile');
fs.rmSync(profile, { recursive: true, force: true });
const edge = spawn(edgeExe, ['--remote-debugging-port=9445', `--user-data-dir=${profile}`,
  '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--no-first-run',
  '--autoplay-policy=no-user-gesture-required', '--headless=new', 'about:blank'], { stdio: 'ignore' });

const out = { LOSS, BURST, KBPS, DELAY };
let ws;
try {
  let page;
  for (let i = 0; i < 60 && !page; i++) {
    try { page = (await (await fetch('http://127.0.0.1:9445/json')).json()).find((x) => x.type === 'page'); } catch {}
    if (!page) await sleep(500);
  }
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0;
  const pending = new Map();
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (pending.has(d.id)) { pending.get(d.id)(d.result); pending.delete(d.id); } };
  const send = (method, params = {}) => new Promise((resolve) => { pending.set(++id, resolve); ws.send(JSON.stringify({ id, method, params })); });
  const evalJS = async (expression) => {
    const r = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    return r?.result?.value ?? r?.exceptionDetails?.exception?.description;
  };
  for (let i = 0; i < 40 && !/CODE:/.test(cliOut); i++) await sleep(250);
  await send('Page.enable');
  await send('Page.addScriptToEvaluateOnNewDocument', { source: patch });
  const link = `crosswire://pair?h=127.0.0.1&p=47812&c=${CODE}&n=test`;
  await send('Page.navigate', { url: `http://localhost:8766/?link=${encodeURIComponent(link)}&mic=1&cam=1&hear=0` });
  await sleep(1500);
  if (process.env.QUALITY) await evalJS(`prefs.quality = '${process.env.QUALITY}'`);
  await evalJS("document.getElementById('connectBtn').click()");
  let state = '';
  for (let i = 0; i < 40 && !/^(Streaming|Problem)/.test(state); i++) {
    await sleep(500);
    state = await evalJS("document.getElementById('state').textContent + ' | ' + document.getElementById('detail').textContent");
  }
  out.state = state;
  const from = cliOut.length;
  await sleep(SECONDS * 1000);
  const lines = cliOut.slice(from).split('\n');
  const list = (kind, re) => lines.filter((l) => l.includes(`[${kind} Play]`)).map((l) => Number(re.exec(l)?.[1]));
  const sorted = (a) => [...a].sort((x, y) => x - y);
  const at = (a, q) => sorted(a)[Math.min(a.length - 1, Math.floor(a.length * q))];
  const fps = list('Camera', /([\d.]+) fps/);
  const mic = list('Microphone', /buffer +([\d.]+)/);
  const pkts = list('Microphone', /pkts (\d+)/);
  const under = list('Microphone', /under\/over (\d+)/);
  out.fps = { median: at(fps, 0.5), p10: at(fps, 0.1), min: at(fps, 0), firstFive: fps.slice(0, 10) };
  out.size = [...new Set(lines.map((l) => /\] (\d+x\d+)/.exec(l)?.[1]).filter(Boolean))];
  out.kbps = { median: at(list('Camera', /([\d.]+) kbps/), 0.5), firstFive: list('Camera', /([\d.]+) kbps/).slice(0, 10) };
  out.cameraMs = { median: at(list('Camera', /  delay (\d+) ms/), 0.5), whole: at(list('Camera', /whole delay (\d+)/), 0.5) };
  out.micMs = { buffer: at(mic, 0.5), whole: at(list('Microphone', /whole delay (\d+)/), 0.5), p90: at(list('Microphone', /whole delay (\d+)/), 0.9) };
  out.micPacketsPerSecond = Math.round((pkts.at(-1) - pkts[0]) / ((pkts.length - 1) / 2));
  out.micUnderruns = under.at(-1) - under[0];
  out.keyframesAsked = await evalJS("testPc.getStats().then((r) => [...r.values()].filter((s) => s.type === 'outbound-rtp' && s.kind === 'video').map((s) => ({ pli: s.pliCount, nack: s.nackCount, key: s.keyFramesEncoded, frames: s.framesEncoded, limited: s.qualityLimitationReason, encoder: s.encoderImplementation, qp: Math.round(s.qpSum / s.framesEncoded) }))[0])");
  out.dropped = dropped;
} catch (e) {
  out.error = String((e && e.stack) || e);
  out.cli = cliOut.slice(-1500);
} finally {
  console.log(JSON.stringify(out));
  try { ws?.close(); } catch {}
  edge.kill();
  cli.kill();
  server.close();
  process.exit(out.error ? 1 : 0);
}
