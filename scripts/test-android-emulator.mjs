// Installs the debug APK on the running emulator, pairs it with the real PC side (cli phone) and checks media flows.
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const [cliExe, apk, adb, outDir] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
fs.mkdirSync(outDir, { recursive: true });
const wav = path.join(outDir, 'android_mic.wav');
const nv12 = path.join(outDir, 'android_cam.nv12');
for (const f of [wav, nv12]) { try { fs.rmSync(f); } catch {} }
const sh = (...a) => execFileSync(adb, a, { encoding: 'utf8' });
const PKG = 'dev.keyerrorfinn.crosswire.phone';

const CODE = 'ABCDEFGHIJKLMNOP';
const cli = spawn(cliExe, ['phone', '--system', 'send', '--system-tone', '--mic', 'play', '--mic-wav', wav,
  '--camera', 'play', '--camera-file', nv12, '--code', CODE, '--port', '47811', '--seconds', '70'], { stdio: ['ignore', 'pipe', 'pipe'] });
let cliOut = '';
cli.stdout.on('data', (d) => (cliOut += d));
cli.stderr.on('data', (d) => (cliOut += d));

const out = {};
let ws;
try {
  out.install = sh('install', '-r', apk).trim();
  for (const p of ['RECORD_AUDIO', 'CAMERA', 'POST_NOTIFICATIONS']) {
    try { sh('shell', 'pm', 'grant', PKG, `android.permission.${p}`); } catch (e) { out['grant_' + p] = 'failed'; }
  }
  sh('shell', 'am', 'force-stop', PKG);
  for (let i = 0; i < 40 && !/CODE:/.test(cliOut); i++) await sleep(250);
  out.pcListening = /CODE:/.test(cliOut);

  const link = `crosswire://pair?h=10.0.2.2&p=47811&c=${CODE}&n=test`;
  sh('shell', 'am', 'start', '-a', 'android.intent.action.VIEW', '-d', `'${link}'`, PKG);
  await sleep(4000);

  // find the WebView devtools socket
  const unix = sh('shell', 'cat', '/proc/net/unix');
  const m = unix.match(/@(webview_devtools_remote_\d+)/);
  out.devtoolsSocket = m && m[1];
  sh('forward', 'tcp:9555', `localabstract:${m[1]}`);
  let page;
  for (let i = 0; i < 20 && !page; i++) {
    try { page = (await (await fetch('http://127.0.0.1:9555/json')).json()).find((x) => x.type === 'page'); } catch {}
    await sleep(500);
  }
  out.pageUrl = page && page.url;
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0;
  const pending = new Map();
  ws.onmessage = (mm) => { const d = JSON.parse(mm.data); if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); } };
  const send = (method, params = {}) => new Promise((resolve) => { const i = ++id; pending.set(i, resolve); ws.send(JSON.stringify({ id: i, method, params })); });
  const evalJS = async (expression) => { const d = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }); return d.result?.result?.value ?? d.result?.exceptionDetails?.exception?.description ?? d.result?.exceptionDetails?.text; };

  out.secure = await evalJS('window.isSecureContext + " " + location.origin');
  out.hostField = await evalJS("document.getElementById('host').value");
  out.androidBridge = await evalJS('typeof window.Android');
  await evalJS("document.getElementById('camSend').checked = true; document.getElementById('hear').checked = true; document.getElementById('camSend').onchange()");
  // Held sideways (gravity along the long side): the set-up screen has to stay upright.
  const hold = async (gravity) => { sh('emu', 'sensor', 'set', 'acceleration', gravity); await sleep(3000); return evalJS("innerWidth > innerHeight ? 'sideways' : 'upright'"); };
  out.setupHeldSideways = await hold('9.81:0:0');
  out.cameraRates = await evalJS('Android.cameraRates()');
  await evalJS("document.getElementById('connectBtn').click()");

  let state = '';
  for (let i = 0; i < 40; i++) {
    state = await evalJS("document.getElementById('state').textContent + ' | ' + document.getElementById('detail').textContent");
    if (/^Streaming/.test(state) || /^Problem/.test(state)) break;
    await sleep(500);
  }
  out.stateAfterConnect = state;
  await sleep(8000);
  out.phoneStats = await evalJS("[...document.querySelectorAll('#stats div')].map(d => d.textContent).join(' ; ')");
  out.phoneLog = await evalJS("[...document.querySelectorAll('#log div')].map(d => d.textContent).join(' || ')");
  out.encrypted = await evalJS('session.ctl.encrypted');
  await evalJS("document.getElementById('photoBtn').click()");
  await sleep(3000);
  out.photo = (cliOut.match(/PHOTO: \d+ bytes/) || ['none arrived'])[0];
  out.service = sh('shell', 'dumpsys', 'activity', 'services', PKG).split('\n').filter((l) => /isForeground|foregroundServiceType|ServiceRecord/.test(l)).slice(0, 4).join(' / ');
  out.liveHeldSideways = await hold('9.81:0:0');
  fs.writeFileSync(path.join(outDir, 'sideways.png'), execFileSync(adb, ['exec-out', 'screencap', '-p'], { maxBuffer: 1 << 26 }));
  out.liveHeldUpright = await hold('0:9.81:0');
  await hold('9.81:0:0');
  // put the app in the background and make sure the stream carries on (foreground service)
  sh('shell', 'input', 'keyevent', 'KEYCODE_HOME');
  await sleep(6000);
  out.stateInBackground = await evalJS("document.getElementById('state').textContent");
  await evalJS("document.getElementById('stopBtn').click()");
  await sleep(1500);
  out.stateAfterStop = await evalJS("document.getElementById('state').textContent");
  sh('shell', 'am', 'start', '-n', `${PKG}/.MainActivity`); // back on screen
  await sleep(2000);
  out.stoppedHeldSideways = await hold('9.81:0:0');
  await hold('0:9.81:0');
} catch (e) {
  out.error = String(e && e.stack || e);
} finally {
  await sleep(1000);
  out.cliTail = cliOut.split('\n').filter((l) => l.trim()).slice(-14);
  out.wavBytes = fs.existsSync(wav) ? fs.statSync(wav).size : 0;
  out.nv12Bytes = fs.existsSync(nv12) ? fs.statSync(nv12).size : 0;
  console.log(JSON.stringify(out, null, 2));
  try { ws?.close(); } catch {}
  cli.kill();
  process.exit(0);
}
