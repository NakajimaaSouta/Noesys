// Runs the web UI tests: node tests/ui/run.mjs <noesys.exe> [part of a test name]
// Normally started by test-ui.ps1. Everything happens in a new temporary folder
// with a pretend model provider: your chats, settings and keys are never used.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { findBrowser, openBrowser } from './browser.mjs';
import { startMock } from './mock.mjs';
import { pageChecks } from './page-checks.mjs';
import { client, damageChecks, serverChecks } from './server-checks.mjs';
import { sessionChecks } from './session-checks.mjs';
import { terminalChecks } from './terminal-checks.mjs';
import { workspaceChecks } from './workspace-checks.mjs';

const WINDOWS = 3; // page checks run in this many browsers at once
const TOGETHER = 6; // server checks at the same time. Many start programs: with all of them at once, the clock decides who passes
const LIMIT = 30000; // ms per check

const [program = '', filter = ''] = process.argv.slice(2);
const exe = path.resolve(program);
if (!program || !fs.existsSync(exe)) {
  console.error('usage: node tests/ui/run.mjs <noesys.exe> [part of a test name]');
  process.exit(2);
}
if (typeof WebSocket === 'undefined') {
  console.error(`Node.js 22 or newer is needed (this is ${process.version}).`);
  process.exit(2);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const root = fs.mkdtempSync(path.join(fs.realpathSync.native(os.tmpdir()), 'noesys-ui-'));
const cleanups = []; // run in reverse order
const t0 = Date.now();
let passed = 0;
const failed = [];

async function cleanup() {
  for (const f of cleanups.splice(0).reverse()) await Promise.resolve(f()).catch(() => {});
  try {
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  } catch (e) {
    console.log(`Could not remove ${root}: ${e.message}`);
  }
}
process.on('SIGINT', () => cleanup().then(() => process.exit(130)));

const freePort = () => new Promise((resolve) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); });
});

/// A Noesys server with its own empty home and workspace.
async function startNoesys(name, mock) {
  const home = path.join(root, name, 'home');
  const ws = path.join(root, name, 'ws');
  fs.mkdirSync(home, { recursive: true });
  fs.mkdirSync(ws);
  fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\nfast_model = "mock/m1"\nretries = 1\n[providers.mock]\nkind = "openai"\nbase_url = "${mock.url}"\nmodels = ["m1", "m2"]\n[fallbacks]\n"mock/gone" = ["mock/m2"]\n[climb]\nmodels = ["mock/m1", "mock/m2"]\n[prices."mock/m1"]\ninput = 1\noutput = 2\n[prices."mock/m2"]\ninput = 10\noutput = 20\n`);
  // No real keys: nothing here may reach a real provider.
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/_(API_KEY|TOKEN)$/i.test(k)));
  env.NOESYS_HOME = home;
  env.NOESYS_REMINDERS_TO = path.join(home, 'reminders.txt'); // not on the screen of who runs this
  const port = await freePort();
  const proc = spawn(exe, ['serve', '--port', String(port)], { cwd: ws, env, stdio: 'ignore', windowsHide: true });
  let dead = false;
  const gone = new Promise((r) => { for (const e of ['exit', 'error']) proc.once(e, () => { dead = true; r(); }); });
  cleanups.push(async () => { proc.kill(); await Promise.race([gone, sleep(3000)]); });

  const base = `http://127.0.0.1:${port}`;
  let info;
  for (let i = 0; i < 100 && !info && !dead; i++) {
    await sleep(100);
    info = await fetch(base + '/api/info').then((r) => r.json()).catch(() => null);
  }
  if (!info) throw new Error(`${exe} did not start`);
  // A build that doesn't know NOESYS_HOME would be using the real data folder.
  if (info.default_model !== 'mock/m1') throw new Error('this Noesys is not using the test folder; stopped before changing anything');
  return { base, home, ws, root: path.join(root, name), exe, env, mock, api: client(base, ws) };
}

async function check(name, run) {
  const start = Date.now();
  let timer;
  try {
    await Promise.race([run(), new Promise((_, no) => { timer = setTimeout(() => no(new Error(`no result after ${LIMIT / 1000} s`)), LIMIT); })]);
    passed++;
    console.log(`  ok    ${name} (${Date.now() - start} ms)`);
  } catch (e) {
    failed.push(name);
    console.log(`  FAIL  ${name}\n        ${String(e.message || e).replace(/\n/g, '\n        ')}`);
  } finally {
    clearTimeout(timer);
  }
}

const pick = (checks) => Object.entries(checks).filter(([name]) => name.toLowerCase().includes(filter.toLowerCase()));

async function checkServer(mock) {
  const parallel = pick({ ...serverChecks, ...sessionChecks }), serial = pick(damageChecks);
  if (!parallel.length && !serial.length) return;
  const t = await startNoesys('server', mock);
  await Promise.all(Array.from({ length: TOGETHER }, async () => {
    for (let next; (next = parallel.shift());) {
      const [name, f] = next;
      await check(name, () => f(t));
    }
  }));
  for (const [name, f] of serial) await check(name, () => f(t));
}

async function checkPage(n, queue, browser, mock) {
  const t = await startNoesys('page' + n, mock);
  const page = await openBrowser(browser, path.join(root, 'browser' + n), t.base, t.ws);
  cleanups.push(() => page.close());
  for (let next; (next = queue.shift());) {
    const [name, f] = next;
    await check(name, async () => {
      await t.api.call('/api/settings', 'PUT', { model: 'mock/m1', permission_mode: 'ask' });
      await t.api.call('/api/ui-settings', 'PUT', { name: 'Tester', profile_done: true, title_generation: false, theme: 'dark', ui_scale: 1, images: { enabled: true, connection: 'mock', model: 'img', size: '', quality: '' } });
      await page.load('#/', { clear: true });
      page.errors.length = 0;
      await f({ ...t, page });
      if (page.errors.length) throw new Error('error in the page: ' + page.errors.join(' | '));
    });
  }
}

let broken;
try {
  const mock = await startMock();
  cleanups.push(() => mock.close());
  const queue = pick({ ...pageChecks, ...workspaceChecks, ...terminalChecks });
  const browser = queue.length ? findBrowser() : null;
  const windows = Array.from({ length: Math.min(WINDOWS, queue.length) }, (_, i) => checkPage(i + 1, queue, browser, mock));
  const results = await Promise.allSettled([checkServer(mock), ...windows]);
  broken = results.find((r) => r.status === 'rejected')?.reason;
} catch (e) {
  broken = e;
}
await cleanup();

if (broken) console.log(`\nThe tests could not run: ${broken.message}`);
else if (!passed && !failed.length) console.log(`No test name contains "${filter}".`);
else console.log(`\n${passed} passed, ${failed.length} failed in ${((Date.now() - t0) / 1000).toFixed(0)} s`);
process.exit(broken || failed.length || !passed ? 1 : 0);
