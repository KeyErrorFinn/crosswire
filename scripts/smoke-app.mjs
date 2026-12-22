// Starts the built PC app and checks its page under the app's real Content Security Policy: it opens, its commands go
// through, and nothing from the internet can be loaded. Usage: node scripts/smoke-app.mjs <crosswire.exe>
//
// It reads the page over WebView2's debugging port (this PC only). Build the app with src-tauri/smoke.conf.json, which
// opens that port; the environment variable below does the same where the runtime honours it (GitHub's runners don't),
// which is enough to try an ordinary build locally. Quit Crosswire first: only one copy runs at a time.
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const exe = process.argv[2];
if (!exe) throw new Error('usage: node scripts/smoke-app.mjs <crosswire.exe>');
const profile = mkdtempSync(join(tmpdir(), 'crosswire-smoke-'));
const env = {
  ...process.env,
  WEBVIEW2_USER_DATA_FOLDER: profile,
  // Port 0: the browser picks a free one and writes it to DevToolsActivePort in its profile folder.
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: '--remote-debugging-port=0',
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const app = spawn(exe, [], { env, stdio: ['ignore', 'inherit', 'inherit'] });

function debuggingPort() {
  try {
    const file = readdirSync(profile, { recursive: true }).find((f) => /DevToolsActivePort$/.test(String(f)));
    return file ? Number.parseInt(readFileSync(join(profile, String(file)), 'utf8'), 10) : 0;
  } catch {
    return 0; // not written yet
  }
}

async function findPages() {
  let last = 'no debugging port';
  for (let i = 0; i < 90; i++) {
    if (app.exitCode !== null) throw new Error(`the app left early (code ${app.exitCode}); is another copy running?`);
    const port = debuggingPort();
    if (port) {
      try {
        const reply = await fetch(`http://127.0.0.1:${port}/json`, { signal: AbortSignal.timeout(3000) });
        const pages = (await reply.json()).filter((t) => t.type === 'page' && /tauri\.localhost/.test(t.url));
        const main = pages.find((t) => !/mini\.html/.test(t.url));
        const mini = pages.find((t) => /mini\.html/.test(t.url));
        if (main && mini) return { main, mini };
        last = `pages: ${pages.map((t) => t.url).join(' ') || 'none'}`;
      } catch (e) {
        last = String(e);
      }
    }
    await sleep(1000);
  }
  throw new Error(`the app's two windows did not appear (${last})`);
}

// A page, with the policy violations and uncaught errors it reports.
async function attach(target) {
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = no; });
  const waiting = new Map();
  const complaints = [];
  let id = 0;
  ws.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    if (m.id) {
      waiting.get(m.id)?.(m);
      waiting.delete(m.id);
    } else if (m.method === 'Log.entryAdded' && /Content Security Policy|Refused to/i.test(m.params.entry.text)) {
      complaints.push(m.params.entry.text);
    } else if (m.method === 'Runtime.consoleAPICalled' && /IPC custom protocol failed/.test(JSON.stringify(m.params.args))) {
      complaints.push('commands take the slow fallback (IPC custom protocol failed)');
    } else if (m.method === 'Runtime.exceptionThrown') {
      const d = m.params.exceptionDetails;
      complaints.push(`uncaught: ${d.exception?.description ?? d.text}`);
    }
  };
  const send = (method, params = {}) => new Promise((ok) => {
    waiting.set(++id, ok);
    ws.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) =>
    (await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })).result?.result?.value;
  await send('Log.enable');
  await send('Runtime.enable');
  return { evaluate, complaints, close: () => ws.close() };
}

const failures = [];
try {
  const targets = await findPages();
  const main = await attach(targets.main);
  const mini = await attach(targets.mini);

  let text = '';
  for (let i = 0; i < 30 && !text; i++) {
    text = ((await main.evaluate('document.body?.innerText ?? ""')) ?? '').trim();
    if (!text) await sleep(1000);
  }
  if (!text) failures.push('the page stayed empty');

  const conf = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
  const version = await main.evaluate('window.__TAURI__.app.getVersion()');
  if (version !== conf.version) failures.push(`the app says version ${version}, expected ${conf.version}`);

  // Commands that need neither sound hardware nor a permission prompt.
  for (const command of ['device_name', 'firewall_status', 'service_status', 'follow_state']) {
    const outcome = await main.evaluate(`window.__TAURI__.core.invoke('${command}').then(() => 'ok', (e) => 'failed: ' + e)`);
    if (outcome !== 'ok') failures.push(`${command} ${outcome}`);
  }

  await sleep(1000); // late complaints
  for (const [name, page] of [['main window', main], ['mini window', mini]]) {
    for (const c of new Set(page.complaints)) failures.push(`${name}: ${c}`);
  }

  // The other way round: something from the internet must be refused, which shows that the policy is in force.
  const before = main.complaints.length;
  await main.evaluate(`fetch('https://example.invalid/').catch(() => 0)`);
  await sleep(500);
  if (main.complaints.length === before) failures.push('a request to the internet was not refused by the policy');
  main.close();
  mini.close();
} catch (e) {
  failures.push(String(e));
} finally {
  // Only the copy started here, with its browser processes.
  spawnSync('taskkill', ['/PID', String(app.pid), '/T', '/F'], { stdio: 'ignore' });
  await sleep(1000);
  try { rmSync(profile, { recursive: true, force: true }); } catch { /* the browser still holds a file: Windows cleans up */ }
}
if (failures.length) {
  console.error('Smoke test failed:\n - ' + failures.join('\n - '));
  process.exit(1);
}
console.log('Smoke test passed: both windows open, commands go through, and the policy refuses the internet.');
