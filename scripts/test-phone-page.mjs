// Runs the phone page (phone-web) in Edge with fake mic/camera against the real PC side (cli phone).
import { spawn } from 'node:child_process';
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';

const [cliExe, webDir, outDir, edgeExe] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
fs.mkdirSync(outDir, { recursive: true });
const wav = path.join(outDir, 'phone_mic.wav');
const nv12 = path.join(outDir, 'phone_cam.nv12');
try { fs.rmSync(wav); } catch {}
try { fs.rmSync(nv12); } catch {}

// 1. PC side
const CODE = 'ABCDEFGHIJKLMNOP';
const cli = spawn(cliExe, ['phone', '--system', 'send', '--system-tone', '--mic', 'play', '--mic-wav', wav,
  '--camera', 'play', '--camera-file', nv12, '--code', CODE, '--port', '47811', '--loopback', '--seconds', '25'], { stdio: ['ignore', 'pipe', 'pipe'] });
let cliOut = '';
cli.stdout.on('data', (d) => (cliOut += d));
cli.stderr.on('data', (d) => (cliOut += d));

// 2. static server for the phone page
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' };
const server = http.createServer((req, res) => {
  const f = path.join(webDir, req.url.split('?')[0] === '/' ? 'index.html' : req.url.split('?')[0]);
  fs.readFile(f, (err, data) => {
    if (err) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'content-type': types[path.extname(f)] || 'application/octet-stream' });
    res.end(data);
  });
}).listen(8765);

// 3. Edge with fake devices
const profile = path.join(outDir, 'edge-profile');
fs.rmSync(profile, { recursive: true, force: true });
const edge = spawn(edgeExe, [`--remote-debugging-port=9444`, `--user-data-dir=${profile}`, '--use-fake-device-for-media-stream',
  '--use-fake-ui-for-media-stream', '--no-first-run', '--autoplay-policy=no-user-gesture-required', '--headless=new', 'about:blank'], { stdio: 'ignore' });

async function targets() {
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch('http://127.0.0.1:9444/json');
      const t = (await r.json()).filter((x) => x.type === 'page');
      if (t.length) return t;
    } catch {}
    await sleep(500);
  }
  throw new Error('edge devtools never came up');
}

const out = {};
let ws;
try {
  const [page] = await targets();
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0;
  const pending = new Map();
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); } };
  const send = (method, params = {}) => new Promise((resolve) => { const i = ++id; pending.set(i, resolve); ws.send(JSON.stringify({ id: i, method, params })); });
  const evalJS = async (expression) => { const d = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }); return d.result?.result?.value ?? d.result?.exceptionDetails?.exception?.description ?? d.result?.exceptionDetails?.text; };

  // wait for the PC side to listen
  for (let i = 0; i < 40 && !/CODE:/.test(cliOut); i++) await sleep(250);
  out.pcListening = /CODE:/.test(cliOut);

  const link = `crosswire://pair?h=${process.env.HOSTS || "127.0.0.1"}&p=47811&c=${process.env.PHONE_CODE || CODE}&n=test`;
  await send('Page.navigate', { url: `http://localhost:8765/?link=${encodeURIComponent(link)}&mic=${process.env.MIC ?? 1}&cam=${process.env.CAM ?? 1}&hear=${process.env.HEAR ?? 1}` });
  await sleep(1500);
  out.title = await evalJS('document.title');
  out.hostField = await evalJS("document.getElementById('host').value");
  await evalJS("document.getElementById('connectBtn').click()");

  let state = '';
  for (let i = 0; i < 40; i++) {
    state = await evalJS("document.getElementById('state').textContent + ' | ' + document.getElementById('detail').textContent");
    if (/^Streaming/.test(state) || /^Problem/.test(state)) break;
    await sleep(500);
  }
  out.stateAfterConnect = state;
  await sleep(7000);
  out.stateLater = await evalJS("document.getElementById('state').textContent");
  out.phoneStats = await evalJS("[...document.querySelectorAll('#stats div')].map(d => d.textContent).join(' ; ')");
  out.phoneLog = await evalJS("[...document.querySelectorAll('#log div')].map(d => d.textContent).join(' || ')");
  out.remoteAudioPlaying = await evalJS("(() => { const a = document.getElementById('remoteAudio'); return !!a.srcObject && !a.paused; })()");
  await evalJS("document.getElementById('stopBtn').click()");
  await sleep(1500);
  out.stateAfterStop = await evalJS("document.getElementById('state').textContent");
} catch (e) {
  out.error = String(e && e.stack || e);
} finally {
  await sleep(1500);
  out.cliTail = cliOut.split('\n').filter((l) => l.trim()).slice(-25);
  out.wavBytes = fs.existsSync(wav) ? fs.statSync(wav).size : 0;
  out.nv12Bytes = fs.existsSync(nv12) ? fs.statSync(nv12).size : 0;
  console.log(JSON.stringify(out, null, 2));
  try { ws?.close(); } catch {}
  edge.kill();
  cli.kill();
  server.close();
  process.exit(0);
}
