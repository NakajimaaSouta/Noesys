// Drives a headless Chrome or Edge over the DevTools protocol, with its own
// empty profile. No npm packages needed.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export function findBrowser() {
  const { NOESYS_TEST_BROWSER, ProgramFiles, LOCALAPPDATA, PATH } = process.env;
  const roots = [ProgramFiles, process.env['ProgramFiles(x86)'], LOCALAPPDATA].filter(Boolean);
  const linux = process.platform === 'win32' ? [] : ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser', 'microsoft-edge'];
  const found = [
    NOESYS_TEST_BROWSER,
    ...linux.flatMap((name) => PATH.split(':').map((dir) => path.join(dir, name))),
    ...roots.map((r) => path.join(r, 'Google/Chrome/Application/chrome.exe')),
    ...roots.map((r) => path.join(r, 'Microsoft/Edge/Application/msedge.exe')),
  ].find((p) => p && fs.existsSync(p));
  if (!found) throw new Error('Chrome or Edge not found. Set NOESYS_TEST_BROWSER to the full path of one.');
  return found;
}

/// Runs inside the page: helpers the checks use as `T`.
function helpers(ws) {
  const realFetch = window.fetch;
  const T = window.T = {
    rules: [], // [regex on "METHOD url", { delay, status }]: slow down or fail requests
    sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
    async until(test, what, ms = 8000) {
      for (const t0 = Date.now(); Date.now() - t0 < ms;) {
        if (test()) return;
        await T.sleep(30);
      }
      throw new Error('waited too long for: ' + what);
    },
    /// Make a chat; with `text`, send it and wait for the reply.
    async chat(text, settings = {}) {
      const body = { model: 'mock/m1', mode: 'agent', cwd: ws, permission_mode: 'ask', ...settings };
      const c = await api('/api/chats', { method: 'POST', body });
      if (text) {
        const r = await realFetch(`/api/chats/${c.id}/send`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ text, rewind_to: null, images: [] }) });
        await r.text();
      }
      return c.id;
    },
    async open(id) {
      location.hash = '#/c/' + id;
      await T.until(() => S.chat && S.chat.id === id, 'the chat to open');
      await T.sleep(80);
    },
    /// Type into the composer and send, like a user would.
    submit(text) {
      $('#input').value = text;
      $('#composer').requestSubmit();
    },
    button: (root, label) => [...document.querySelectorAll(root + ' button')].find((b) => b.innerText.trim() === label),
    thread: () => $('#thread').innerText,
    html(markdown) {
      const t = document.createElement('template');
      t.innerHTML = md(markdown);
      return t.content;
    },
  };
  window.fetch = async (url, o = {}) => {
    const rule = T.rules.find(([re]) => re.test(`${o.method || 'GET'} ${url}`))?.[1];
    if (rule?.delay) await T.sleep(rule.delay);
    if (rule?.status) return new Response(JSON.stringify({ error: { message: 'forced ' + rule.status } }), { status: rule.status, headers: { 'content-type': 'application/json' } });
    return realFetch(url, o);
  };
}

export async function openBrowser(exe, profile, origin, ws) {
  fs.mkdirSync(profile, { recursive: true });
  const proc = spawn(exe, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run', '--no-default-browser-check', '--window-size=1280,800', 'about:blank'], { stdio: 'ignore' });
  proc.on('error', () => {}); // reported below as "did not start"
  const portFile = path.join(profile, 'DevToolsActivePort');
  let target;
  for (let i = 0; i < 100 && !target; i++) {
    await sleep(100);
    try {
      const port = fs.readFileSync(portFile, 'utf8').split('\n')[0];
      target = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === 'page');
    } catch { /* still starting */ }
  }
  if (!target) { proc.kill(); throw new Error(`${exe} did not start`); }

  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = () => reject(new Error('no connection to the browser')); });
  const waiting = new Map();
  let nextId = 0;
  const errors = []; // uncaught errors of the page
  socket.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    if (m.id) {
      waiting.get(m.id)?.(m);
      waiting.delete(m.id);
    } else if (m.method === 'Runtime.exceptionThrown') {
      const d = m.params.exceptionDetails;
      errors.push((d.exception?.description || d.text).split('\n')[0]);
    }
  };
  const cdp = (method, params = {}) => new Promise((resolve) => {
    waiting.set(++nextId, resolve);
    socket.send(JSON.stringify({ id: nextId, method, params }));
  });
  await cdp('Runtime.enable');
  await cdp('Page.enable');
  await cdp('Emulation.setFocusEmulationEnabled', { enabled: true }); // or leaving a field sends no blur

  const evaluate = async (expression) => {
    const { result, error } = await cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (error) throw new Error(error.message);
    if (result.exceptionDetails) throw new Error((result.exceptionDetails.exception?.description || result.exceptionDetails.text).split('\n')[0]);
    return result.result.value;
  };

  return {
    errors,
    cdp, // for what has no function here
    /// Run a function inside the page and return its (JSON) result.
    run: (fn, ...args) => evaluate(`(${fn})(...${JSON.stringify(args)})`),
    /// Open the app afresh; what it stored in the browser stays unless `clear`.
    async load(hash = '#/', { clear = false } = {}) {
      await cdp('Page.navigate', { url: 'about:blank' });
      if (clear) await cdp('Storage.clearDataForOrigin', { origin, storageTypes: 'local_storage' });
      await cdp('Page.navigate', { url: `${origin}/${hash}` });
      for (const t0 = Date.now(); ;) {
        if (await evaluate('typeof S !== "undefined" && !!S.info && !!S.draft.model').catch(() => false)) break;
        if (Date.now() - t0 > 8000) throw new Error('the page did not start');
        await sleep(50);
      }
      await sleep(120);
      await evaluate(`(${helpers})(${JSON.stringify(ws)})`);
    },
    /// Give the page another size; without one it gets its own back.
    size: (width, height) => (width ? cdp('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false }) : cdp('Emulation.clearDeviceMetricsOverride')),
    /// Click with the real mouse, held down for `ms`, in the middle of what `find` (a function of the page) returns.
    async click(find, ms = 120) {
      const [x, y] = await evaluate(`(() => { const r = (${find})().getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
      const mouse = (type) => cdp('Input.dispatchMouseEvent', { type, x, y, button: 'left', buttons: type === 'mousePressed' ? 1 : 0, clickCount: 1 });
      await mouse('mousePressed');
      await sleep(ms);
      await mouse('mouseReleased');
      await sleep(100);
    },
    async close() {
      const gone = new Promise((r) => proc.once('exit', r));
      cdp('Browser.close');
      await Promise.race([gone, sleep(3000)]);
      proc.kill();
    },
  };
}
