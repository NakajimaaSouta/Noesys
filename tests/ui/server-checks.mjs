// Checks of the API behind the page: approvals, Stop, retries, damaged files.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { docx, endlessPdf, hugePdf, lockedPdf, page, pdf, recursivePdf } from './documents.mjs';
import { LIMIT, NO_CREDIT, PIXEL } from './mock.mjs';

const { deepEqual, equal, ok, match } = assert;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// What the checks use to talk to the server at `base`.
export function client(base, ws) {
  const call = async (url, method = 'GET', body) => {
    const r = await fetch(base + url, { method, headers: { 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) });
    const text = await r.text();
    let value = text;
    try { value = JSON.parse(text); } catch { /* not JSON */ }
    return { status: r.status, value };
  };
  return {
    call,
    chat: async (settings = {}) => (await call('/api/chats', 'POST', { model: 'mock/m1', mode: 'agent', cwd: ws, permission_mode: 'ask', ...settings })).value.id,
    /// Send a message and collect the events; `answer` replies to approval requests,
    /// or is a function called with every event.
    async turn(id, text, answer, rewind_to = null) {
      const r = await fetch(`${base}/api/chats/${id}/send`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ text, rewind_to }) });
      assert(r.ok, `send: HTTP ${r.status}`);
      const events = [];
      const decoder = new TextDecoder();
      let buffer = '';
      for await (const chunk of r.body) {
        buffer += decoder.decode(chunk, { stream: true });
        for (let end; (end = buffer.indexOf('\n\n')) >= 0; buffer = buffer.slice(end + 2)) {
          if (!buffer.startsWith('data:')) continue;
          const e = JSON.parse(buffer.slice(5, end));
          events.push(e);
          if (typeof answer === 'function') await answer(e);
          else if (e.type === 'permission') call('/api/approvals/' + e.id, 'POST', answer ?? { answer: 'n' });
        }
      }
      return events;
    },
  };
}

const tool = (name, input) => `#tool ${name} ${JSON.stringify(input)}`;
/// A command in the syntax of the shell that Noesys uses on this system.
const shell = (powershell, bash) => (process.platform === 'win32' ? powershell : bash);
const asked = (events) => events.some((e) => e.type === 'permission');
const result = (events) => String(events.find((e) => e.type === 'tool_result')?.content);

/// A command that waits until a file is there, and then runs `then`.
export const once = (file, then) => shell(`while (-not (Test-Path ${file})) { Start-Sleep -Milliseconds 50 }; ${then}`, `while [ ! -e ${file} ]; do sleep 0.05; done; ${then}`);
/// A command that writes something into a file.
export const put = (file) => shell(`Set-Content ${file} 1`, `echo 1 > ${file}`);
export const there = async (file) => { while (!fs.existsSync(file)) await sleep(50); };

/// Stop what a chat is doing, once it does something: an earlier Stop has nothing to stop.
async function stopOnceBusy(api, id) {
  while (!(await api.call('/api/chats/' + id)).value.busy) await sleep(50);
  await sleep(200);
  await api.call(`/api/chats/${id}/stop`, 'POST');
}

/// The file changes listed in a chat, oldest first.
const changes = async (api, id) => (await api.call('/api/chats/' + id)).value.items.flatMap((i) => i.changes || []);

/// Everything in a backup .zip, as one piece.
function unzipped(root, name, bytes) {
  const zip = path.join(root, name);
  fs.writeFileSync(zip, Buffer.from(bytes));
  if (process.platform !== 'win32') return execFileSync('unzip', ['-p', zip], { maxBuffer: 1e9 });
  return execFileSync(path.join(process.env.SystemRoot, 'System32', 'tar.exe'), ['-xOf', zip], { maxBuffer: 1e9 });
}

export const steps = (list, text) => `#steps ${JSON.stringify(list)} #then ${text}`;

/// A folder with a small program that adds wrongly.
function calcProject(ws, name) {
  // Beside `ws`, not in it: there the chats of other checks run commands at the same time, and
  // what one of them may have changed can't be reverted here.
  const cwd = path.join(path.dirname(ws), 'projects', name);
  fs.mkdirSync(cwd, { recursive: true });
  fs.writeFileSync(path.join(cwd, 'calc.mjs'), 'export const add = (a, b) => a - b;\n');
  return cwd;
}
const FIX = [['Read', { file_path: 'calc.mjs' }], ['Edit', { file_path: 'calc.mjs', old_string: 'a - b', new_string: 'a + b' }]];
const calcTest = (a, b, sum) => ['Write', { file_path: 'calc.test.mjs', content:
  `import test from 'node:test';\nimport assert from 'node:assert';\nimport { add } from './calc.mjs';\ntest('adds', () => {\n  assert.equal(add(${a}, ${b}), ${sum});\n});\n` }];
const RUN = ['Bash', { command: 'node --test' }];
/// The same folder with a test that fails, and the command that runs it.
function climbProject(ws, name, test = 'node --test') {
  const cwd = calcProject(ws, name);
  fs.writeFileSync(path.join(cwd, 'package.json'), JSON.stringify({ scripts: { test } }));
  fs.writeFileSync(path.join(cwd, 'calc.test.mjs'), calcTest(2, 3, 5)[1].content);
  return cwd;
}
const by = (m1, m2) => '#by ' + JSON.stringify({ m1, m2 });
const BAD_FIX = [FIX[0], ['Edit', { file_path: 'calc.mjs', old_string: 'a - b', new_string: 'a * b' }]];
const climbs = async (api, id) => (await api.call('/api/chats/' + id)).value.items.flatMap((i) => i.climb || []);
const calc = (cwd) => fs.readFileSync(path.join(cwd, 'calc.mjs'), 'utf8');
/// The text of a PDF or Word file, or the error, with the HTTP status.
async function textOf(base, file, signal) {
  const r = await fetch(base + '/api/extract-text', { method: 'POST', body: file, signal });
  const v = await r.json();
  return [r.status, v.error?.message ?? v.text, v.note];
}
const proofs = async (api, id) => (await changes(api, id)).map((c) => c.proof);

/// This month's lines of the spending ledger, those of chat `id` only when given.
function ledger(home, id) {
  const dir = path.join(home, 'usage');
  const file = fs.readdirSync(dir).filter((f) => f.endsWith('.jsonl')).sort().at(-1);
  return fs.readFileSync(path.join(dir, file), 'utf8').trim().split('\n').map((l) => JSON.parse(l)).filter((e) => !id || e.chat === id);
}
/// "model: millionths of a dollar" of each call.
const booked = (home, id) => ledger(home, id).map((e) => `${e.model}: ${e.usd == null ? 'unknown' : Math.round(e.usd * 1e6)}`);

/// What went wrong in a turn; '' when nothing did.
const errors = (events) => events.filter((e) => e.type === 'error').map((e) => e.message).join();

/// What a call costs here: 10 tokens in and 5 out.
const m1 = 'mock/m1: 20', m2 = 'mock/m2: 200';

/// These run at the same time.
/// For long texts: says where they part instead of showing both.
const sameText = (a, b) => {
  let i = 0;
  while (i < a.length && a[i] === b[i]) i++;
  const near = (s) => JSON.stringify(s.slice(Math.max(0, i - 80), i + 160));
  ok(a === b, `different from character ${i} on: ${near(a)} instead of ${near(b)}`);
};

/// Another Noesys on `home`: a function that starts it and gives { other: its API, stop }.
async function anotherNoesys({ exe, env, home, ws }) {
  const port = await new Promise((r) => { const s = net.createServer().listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)); }); });
  return async () => {
    const proc = spawn(exe, ['serve', '--port', String(port)], { cwd: ws, env: { ...env, NOESYS_HOME: home }, stdio: 'ignore', windowsHide: true });
    const other = client(`http://127.0.0.1:${port}`, ws);
    while (!(await other.call('/api/info').catch(() => null))) await sleep(100);
    return { other, stop: () => new Promise((r) => { proc.once('exit', r); proc.kill(); }) };
  };
}

/// A Noesys with a home of its own, for checks that change what every chat uses. Its
/// config.toml is `config` with the connection "mock" added; `body` gets its API.
async function ownNoesys(t, name, config, body) {
  const home = path.join(t.root, name);
  fs.mkdirSync(home);
  fs.writeFileSync(path.join(home, 'config.toml'), `${config}\n[providers.mock]\nkind = "openai"\nbase_url = "${t.mock.url}"\nmodels = ["m1", "m2"]\n`);
  const { other, stop } = await (await anotherNoesys({ ...t, home }))();
  try {
    return await body(other, home);
  } finally {
    await stop();
  }
}
const noticed = (events) => events.filter((e) => e.type === 'notice').map((e) => e.text);
const saidBy = (events) => events.filter((e) => e.type === 'text').map((e) => e.text).join('');
/// The models that were asked with a prompt that contains `tag`.
const askedFor = (mock, tag) => mock.asked.filter(([, text]) => text.includes(tag)).map(([model]) => model);

export const serverChecks = {
  // ---- Agents, and models that stand in for each other

  async 'A task goes on with a backup when the credit runs out in the middle'(t) {
    const { mock } = t;
    await ownNoesys(t, 'backups', 'model = "mock/purse"\nfast_model = "mock/m1"\nbackup_models = ["mock/m2"]', async (api, home) => {
      const id = await api.chat({ model: 'mock/purse', permission_mode: 'bypass' });
      const task = steps([['Write', { file_path: 'half.txt', content: 'one' }], ['Read', { file_path: 'half.txt' }]], 'All done.');
      // The account is empty after the first step.
      mock.refusing.set('purse', { ...NO_CREDIT, after: 1 });
      const events = await api.turn(id, task);
      deepEqual(events.filter((e) => e.type === 'tool_call').map((e) => e.name), ['Write', 'Read'], 'nothing is done twice');
      deepEqual([saidBy(events), noticed(events)], ['All done.', ['mock/purse is out of credit (Insufficient Balance) - falling back to mock/m2']]);
      deepEqual([events.some((e) => e.type === 'error'), booked(home, id).map((l) => l.split(':')[0])], [false, ['mock/purse', 'mock/m2', 'mock/m2', 'mock/m1']]);

      // From then on it isn't asked in vain, also after settings were saved.
      const state = async () => (await api.call('/api/agents?model=mock/purse')).value.chat;
      await api.call('/api/settings', 'PUT', { permission_mode: 'ask' });
      const { line, now } = await state();
      deepEqual([now, line.map((m) => [m.model, m.rest?.why, m.rest?.said])], ['mock/m2', [['mock/purse', 'credit', 'Insufficient Balance'], ['mock/m2', undefined, undefined]]]);
      deepEqual(noticed(await api.turn(id, 'again PURSE')), ['mock/purse is out of credit - falling back to mock/m2']);
      deepEqual(askedFor(mock, 'again PURSE'), ['m2']);

      // Topped up: "Try again now", and the chat's own model answers as before.
      mock.refusing.delete('purse');
      equal((await api.call('/api/agents-wake', 'POST', { model: 'mock/purse' })).status, 200);
      equal((await state()).now, 'mock/purse');
      deepEqual([noticed(await api.turn(id, 'topped up')), askedFor(mock, 'topped up')], [[], ['purse']]);
      equal((await api.call('/api/chats/' + id)).value.meta.model, 'mock/purse');

      // A changed connection gets a new chance by itself.
      mock.refusing.set('purse', NO_CREDIT);
      await api.turn(id, 'empty again');
      equal((await state()).now, 'mock/m2');
      await api.call('/api/connections/mock', 'PUT', { kind: 'openai', base_url: mock.url, api_key: 'another' });
      equal((await state()).now, 'mock/purse');

      // Without backups the reply ends, and says what would have helped.
      await api.call('/api/settings', 'PUT', { backup_models: [] });
      const failed = (await api.turn(id, 'nobody left')).find((e) => e.type === 'error').message;
      match(failed, /^mock\/purse is out of credit: Insufficient Balance\n\nAnother model can go on when this happens: add one under Agents/);
    });
  },

  async 'An agent uses its own model, and goes on with the next one at a limit'(t) {
    const { mock } = t;
    const agents = '[agents.builder]\nmodels = ["mock/coder", "mock/coder2"]\n[agents.explorer]\nmodels = ["mock/scout"]';
    await ownNoesys(t, 'agents', `model = "mock/m1"\nfast_model = "mock/m2"\n${agents}`, async (api) => {
      const id = await api.chat({ permission_mode: 'bypass' });
      const hand = (agent, prompt) => tool('Agent', { agent, description: 'a piece', prompt });
      const first = await api.turn(id, hand('builder', steps([['Write', { file_path: 'built.txt', content: 'x' }]], 'Built it.')));
      deepEqual([result(first), noticed(first)], ['Built it.\n\n[builder: mock/coder]', []]);
      equal(first.find((e) => e.type === 'tool_call').summary, 'Agent(builder: a piece)');
      mock.refusing.set('coder', LIMIT);
      const second = await api.turn(id, hand('builder', 'and more BUILDER'));
      deepEqual([result(second), noticed(second)], [
        'echo: and more BUILDER\n\n[builder: mock/coder2]',
        ['builder: mock/coder is at its limit (Rate limit reached for this model) - falling back to mock/coder2'],
      ]);
      // When all of its own are used up, the Task Model does it.
      mock.refusing.set('coder2', NO_CREDIT);
      match(result(await api.turn(id, hand('builder', 'the rest BUILDER'))), /\[builder: mock\/m2\]$/);
      deepEqual([askedFor(mock, 'and more BUILDER').slice(1), askedFor(mock, 'the rest BUILDER').slice(1, -1)], [['coder', 'coder2', 'm1'], ['coder2', 'm2']]);
      // One that only reads has nothing to write with, and nobody else is there.
      const reader = await api.turn(id, hand('explorer', tool('Write', { file_path: 'no.txt', content: 'x' })));
      match(result(reader), /the tool `Write` is not available[\s\S]*\[explorer: mock\/scout\]$/);
      match(result(await api.turn(id, hand('reviewer', 'x'))), /there is no agent `reviewer` here; choose one of: explorer, researcher, helper, builder/);

      const { agents, fast_model } = (await api.call('/api/agents?model=mock/m1')).value;
      const show = (name) => { const a = agents.find((x) => x.name === name); return [a.enabled, a.now, a.line.map((m) => m.rest?.why ?? 'ok')]; };
      deepEqual([show('builder'), show('explorer'), show('advisor'), fast_model], [
        [true, 'mock/m2', ['limit', 'credit', 'ok', 'ok']], [true, 'mock/scout', ['ok', 'ok', 'ok']], [false, 'mock/m2', ['ok', 'ok']], 'mock/m2',
      ]);
      const wait = agents.find((a) => a.name === 'builder').line[0].rest.until - Date.now();
      ok(wait > 1100e3 && wait <= 1200e3, `it says for how long: ${wait} ms`);
    });
  },

  async 'An agent can answer a chat, with its models and only its tools'(t) {
    const { mock, ws } = t;
    await ownNoesys(t, 'role', 'model = "mock/m1"\nfast_model = "mock/m1"\n[agents.advisor]\nmodels = ["mock/deep"]\n[climb]\nmodels = ["mock/m1", "mock/m2"]', async (api) => {
      equal((await api.call('/api/chats', 'POST', { agent: 'reviewer', cwd: ws })).status, 400, 'it is turned off');
      const id = await api.chat({ agent: 'advisor', permission_mode: 'bypass' });
      const meta = async () => (await api.call('/api/chats/' + id)).value.meta;
      match(result(await api.turn(id, tool('Write', { file_path: 'advice.txt', content: 'x' }))), /the tool `Write` is not available/);
      deepEqual([(await meta()).agent, (await meta()).model], ['advisor', 'mock/m1']);
      await api.turn(id, 'ADVICE please');
      deepEqual(askedFor(mock, 'ADVICE please'), ['deep']);
      match(mock.systems.get('ADVICE please'), /# Your job\nThe user has chosen the agent `advisor`/);
      ok(!/Prefer Edit|Run the tests/.test(mock.systems.get('ADVICE please')), 'nothing about tools that it does not have');

      // Climb is a model of the chat, not of the agent. A plain chat has no agents.
      await api.call('/api/chats/' + id, 'PATCH', { model: 'climb' });
      ok(!(await api.turn(id, 'ADVICE again')).some((e) => e.type === 'climb'));
      await api.call('/api/chats/' + id, 'PATCH', { model: 'mock/m2', mode: 'chat' });
      await api.turn(id, 'just chat ROLE');
      await api.call('/api/chats/' + id, 'PATCH', { mode: 'agent' });
      await api.turn(id, 'work again ROLE');
      // Turned off meanwhile, then on again, then not wanted any more.
      await api.call('/api/agents/advisor', 'PUT', { enabled: false });
      await api.turn(id, 'off ROLE');
      await api.call('/api/agents/advisor', 'PUT', { enabled: true });
      await api.turn(id, 'on ROLE');
      equal((await api.call('/api/chats/' + id, 'PATCH', { agent: '' })).value.agent, undefined);
      await api.turn(id, 'main ROLE');
      deepEqual(mock.asked.filter(([, text]) => / ROLE$/.test(text)).map(([m, text]) => `${text.split(' ')[0]} ${m}`), ['just m2', 'work deep', 'off m2', 'on deep', 'main m2']);
    });
  },

  async 'Agents and backup models are saved, checked and deleted'(t) {
    await ownNoesys(t, 'agents-saved', 'model = "mock/m1"\n[agents.docs]\ndescription = "Writes the manual"', async (api, home) => {
      const list = async () => (await api.call('/api/agents')).value;
      const one = async (name) => (await list()).agents.find((a) => a.name === name);
      const put = (name, body) => api.call('/api/agents/' + name, 'PUT', body);
      const refused = async (name, body, why) => { const r = await put(name, body); equal(r.status, 400); match(r.value.error.message, why); };
      const saved = () => (fs.existsSync(path.join(home, 'webui.toml')) ? fs.readFileSync(path.join(home, 'webui.toml'), 'utf8') : '');
      deepEqual((await list()).agents.map((a) => a.name), ['explorer', 'researcher', 'helper', 'builder', 'reviewer', 'advisor', 'docs']);

      await refused('Tester', { description: 'x' }, /small letters/);
      await refused('tester', { instructions: 'x' }, /say in a few words what the agent is for/);
      await refused('tester', { description: 'Tests', models: ['nowhere/x'] }, /unknown provider/);
      await refused('tester', { description: 'Tests', models: ['climb'] }, /Climb can't be used here/);
      await refused('tester', { description: 'Tests', models: ['mock/m1', 'mock/m1'] }, /twice/);
      await refused('tester', { description: 'x'.repeat(301) }, /300 characters/);
      equal(saved(), '', 'nothing was saved');

      equal((await put('tester', { description: 'Tests', instructions: 'Test it.', tools: 'run', models: ['mock/m2'] })).status, 200);
      const { line, now, called, ...tester } = await one('tester');
      deepEqual(tester, { name: 'tester', description: 'Tests', instructions: 'Test it.', tools: 'run', models: ['mock/m2'], enabled: true, builtin: false, edited_in_ui: true });
      // Only what was changed is written down, so the rest can get better with an update.
      await put('builder', { models: ['mock/m2'] });
      match(saved(), /\[agents\.builder\]\nmodels = \["mock\/m2"\]\n/);
      deepEqual([(await one('builder')).enabled, (await one('builder')).tools], [true, 'all']);
      await put('docs', { enabled: false });

      const gone = async (name) => { const r = await api.call('/api/agents/' + name, 'DELETE'); return [r.status, r.value.left]; };
      deepEqual([await gone('tester'), await gone('builder'), await gone('docs'), (await gone('docs'))[0]], [[200, false], [200, true], [200, true], 404]);
      deepEqual([await one('tester'), (await one('builder')).models, (await one('docs')).enabled, saved().includes('agents')], [undefined, [], true, false]);

      equal((await api.call('/api/settings', 'PUT', { backup_models: ['climb'] })).status, 400);
      deepEqual((await api.call('/api/settings', 'PUT', { backup_models: ['mock/m2'] })).value.backup_models, ['mock/m2']);
      deepEqual((await list()).backups, [{ model: 'mock/m2', target: 'mock/m2', rest: null }]);
      // The default model's connection is turned off: a backup of another one takes its place.
      await api.call('/api/connections/spare', 'PUT', { kind: 'openai', base_url: t.mock.url, models: ['a', 'b'] });
      await api.call('/api/settings', 'PUT', { backup_models: ['spare/b'] });
      await api.call('/api/connections/mock/enabled', 'POST', { enabled: false });
      equal((await api.call('/api/settings')).value.model, 'spare/b');
    });
  },

  async 'Climb goes on with its next model when one is out of credit'(t) {
    const { mock, ws } = t;
    await ownNoesys(t, 'climb-credit', 'model = "climb"\nfast_model = "mock/m1"\nbackup_models = ["mock/m2"]\n[climb]\nmodels = ["mock/climb-a", "mock/climb-b"]', async (api) => {
      const cwd = climbProject(ws, 'climb-credit');
      const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
      mock.refusing.set('climb-a', LIMIT).set('climb-b', NO_CREDIT);
      const events = await api.turn(id, '#by ' + JSON.stringify({ m2: steps(FIX, 'Fixed.') }));
      match(calc(cwd), /a \+ b/);
      const [c] = await climbs(api, id);
      deepEqual(c.attempts.map((a) => [a.model, a.ended]), [['mock/climb-a', 'error'], ['mock/climb-b', 'passed']]);
      match(c.attempts[0].why, /^mock\/climb-a is at its limit/);
      // Only the last one has the backups behind it.
      deepEqual(noticed(events), ['mock/climb-b is out of credit (Insufficient Balance) - falling back to mock/m2']);
    });
  },

  async 'PortScan finds an open port on this machine'({ api }) {
    // A listener of our own: nothing outside this test is touched.
    const server = net.createServer((s) => s.end('NOESYS-TEST\r\n'));
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    const port = server.address().port;
    try {
      const id = await api.chat({ permission_mode: 'bypass' });
      const events = await api.turn(id, tool('PortScan', { host: '127.0.0.1', ports: String(port) }));
      const out = result(events);
      ok(out.includes(`${port}/tcp  open`), out);
      ok(out.includes('NOESYS-TEST'), 'no banner:\n' + out);
    } finally {
      server.close();
    }
  },

  async 'PortScan refuses a URL and reports closed ports'({ api }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    const bad = result(await api.turn(id, tool('PortScan', { host: 'http://example.com' })));
    match(bad, /hostname or IP/);
    // Port 1 is all but always closed; a closed scan is an ok answer, not an error.
    const closed = await api.turn(id, tool('PortScan', { host: '127.0.0.1', ports: '1', timeout_ms: '300' }));
    ok(!closed.some((e) => e.type === 'error'), JSON.stringify(closed));
    match(result(closed), /No open TCP ports/);
  },

  async 'PortScan asks before it scans'({ api }) {
    const events = await api.turn(await api.chat(), tool('PortScan', { host: '127.0.0.1', ports: '1' }));
    ok(asked(events), 'it did not ask');
  },

  async 'WebAudit finds security header issues'({ api }) {
    // A minimal server that returns no security headers. It also returns 200 for
    // any path, so the tool finds "accessible paths" too.
    // Only when asked: an answer before the request is an error to an HTTP client.
    const server = net.createServer((s) => {
      s.on('error', () => {}).once('data', () => s.end('HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><head><title>Test</title></head><body>Hi</body></html>'));
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    const port = server.address().port;
    try {
      const id = await api.chat({ permission_mode: 'bypass' });
      const events = await api.turn(id, tool('WebAudit', { url: `http://127.0.0.1:${port}/` }));
      const out = result(events);
      // The server returns 200 for everything, so we get both headers and paths.
      ok(out.includes('Missing security headers') || out.includes('Found accessible paths'), out);
    } finally {
      server.close();
    }
  },

  async 'WebAudit asks before it audits'({ api }) {
    const events = await api.turn(await api.chat(), tool('WebAudit', { url: 'http://127.0.0.1:1/' }));
    ok(asked(events), 'it did not ask');
  },

  async 'Reading outside the workspace asks first'({ api, root }) {
    const file = path.join(root, 'outside.txt');
    fs.writeFileSync(file, 'SECRET');
    const events = await api.turn(await api.chat(), tool('Read', { file_path: file }));
    ok(asked(events), 'it did not ask');
    ok(!result(events).includes('SECRET'), 'the file was read anyway');
  },

  async 'An allowed command cannot bring another one along'({ api, ws }) {
    const events = await api.turn(await api.chat(), tool('Bash', { command: 'git diff --stat; ' + shell('Set-Content chain.txt hi', 'touch chain.txt') }));
    deepEqual([asked(events), fs.existsSync(path.join(ws, 'chain.txt'))], [true, false]);
  },

  async 'Deny means no, whatever the feedback says'({ api, ws }) {
    const id = await api.chat();
    await api.turn(id, tool('Write', { file_path: 'deny.txt', content: 'x' }), { answer: 'n', feedback: 'yes' });
    await api.turn(id, tool('Write', { file_path: 'deny.txt', content: 'x' }), { answer: '' });
    equal(fs.existsSync(path.join(ws, 'deny.txt')), false);
  },

  async 'Allow runs the tool'({ api, ws }) {
    await api.turn(await api.chat(), tool('Write', { file_path: 'allow.txt', content: 'x' }), { answer: 'y' });
    equal(fs.existsSync(path.join(ws, 'allow.txt')), true);
  },

  async '"Always allow" counts for one chat only'({ api }) {
    const a = await api.chat(), b = await api.chat();
    await api.turn(a, tool('Bash', { command: 'echo one' }), { answer: 'a' });
    const again = await api.turn(a, tool('Bash', { command: 'echo two' }));
    const other = await api.turn(b, tool('Bash', { command: 'echo three' }));
    deepEqual([asked(again), asked(other)], [false, true]);
  },

  async 'Chat mode cannot run tools'({ api }) {
    const id = await api.chat({ mode: 'chat', permission_mode: 'bypass' });
    match(result(await api.turn(id, tool('Bash', { command: 'echo RAN' }))), /not available/);
  },

  async 'Stop works while the model hangs'({ api }) {
    const id = await api.chat();
    const turn = api.turn(id, '#hang').then(() => true);
    // All checks start at once, so it can take a while until the reply has begun.
    while (!(await api.call('/api/chats/' + id)).value.busy) await sleep(50);
    await sleep(500);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    ok(await Promise.race([turn, sleep(5000)]), 'still running 5 s after Stop');
  },

  async 'Stop keeps the partial reply in the chat file'({ api }) {
    const id = await api.chat();
    await api.turn(id, '#slow 60', async (e) => {
      if (e.type === 'text' && e.text.includes('w2')) await api.call(`/api/chats/${id}/stop`, 'POST');
    });
    match(JSON.stringify((await api.call('/api/chats/' + id)).value.items), /w0 w1 w2/);
  },

  async 'A retry starts the reply over'({ api }) {
    let text = '';
    for (const e of await api.turn(await api.chat(), '#flaky server ' + Date.now())) {
      if (e.type === 'restart') text = '';
      if (e.type === 'text') text += e.text;
    }
    equal(text, 'ONCE OK');
  },

  async 'A chat goes on after an empty reply'({ api }) {
    const id = await api.chat();
    await api.turn(id, '#empty');
    const events = await api.turn(id, 'hello');
    deepEqual(events.filter((e) => e.type === 'error'), []);
  },

  async 'Renaming does not wait for the reply'({ api }) {
    const id = await api.chat();
    const turn = api.turn(id, '#slow 30');
    await sleep(500);
    const t0 = Date.now();
    await api.call('/api/chats/' + id, 'PATCH', { title: 'Mine' });
    const ms = Date.now() - t0;
    await turn;
    ok(ms < 1500, `took ${ms} ms`);
    equal((await api.call('/api/chats/' + id)).value.meta.title, 'Mine');
  },

  async 'A background process does not hold up the reply'({ api }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    const command = shell("$p = Start-Process -NoNewWindow -PassThru ping -ArgumentList '-n','15','127.0.0.1'; \"pid=$($p.Id)\"", 'sleep 15 & echo "pid=$!"');
    const t0 = Date.now();
    const events = await api.turn(id, tool('Bash', { command }));
    const ms = Date.now() - t0;
    const pid = /pid=(\d+)/.exec(result(events))?.[1];
    ok(pid, result(events));
    try { process.kill(+pid); } catch { /* already gone */ }
    ok(ms < 10000, `took ${ms} ms`);
  },

  async 'A command that needs longer than its time goes on in the background'({ api, ws }) {
    const cwd = path.join(ws, 'slow-command');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'slow.mjs'), "console.log('first');\nsetTimeout(() => { console.log('last'); process.exitCode = 3; }, 4000);\n");
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    match(result(await api.turn(id, tool('Bash', { command: 'node slow.mjs', timeout_ms: 2000 }))), /^first\s[\s\S]*goes on in the background as number 1/);
    match(result(await api.turn(id, tool('BashOutput', { id: 1, wait_ms: 20000 }))), /^last\s+\[ended after .* with exit code [13]\]/);
  },

  async 'A tool call that the model writes as text is made'({ api, ws }) {
    const cwd = path.join(ws, 'written-call');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'a.txt'), 'number 4711');
    const id = await api.chat({ cwd });
    const call = JSON.stringify({ name: 'Read', arguments: { file_path: 'a.txt' } });
    const events = await api.turn(id, `#md I will look.\n<tool_call>\n${call}\n</tool_call>`);
    match(result(events), /number 4711/);
    match(saidBy(events), /^I will look\.\s*TOOLSAID/);
    // An example in an answer is text.
    const shown = await api.turn(id, `#md Like this:\n\`\`\`json\n${call}\n\`\`\`\nThen it reads the file.`);
    ok(!shown.some((e) => e.type === 'tool_result'));
    ok(saidBy(shown).includes(call) && saidBy(shown).endsWith('Then it reads the file.'), saidBy(shown));
  },

  async 'An edit that breaks a file says so at once'({ api, ws }) {
    const cwd = path.join(ws, 'broken-edit');
    fs.mkdirSync(cwd);
    const id = await api.chat({ cwd, permission_mode: 'accept-edits' });
    const write = async (file_path, content) => result(await api.turn(id, tool('Write', { file_path, content })));
    match(await write('a.json', '{"a": 1'), /This file has a syntax error\./);
    ok(!/syntax/.test(await write('a.json', '{"a": 1}')));
    match(await write('a.json', '{"a": 1'), /This file has a syntax error now, which it didn't have before/);
    match(await write('b.mjs', 'export const b = { c: 1;\n'), /This file has a syntax error[\s\S]*SyntaxError/);
    ok(!/syntax/.test(await write('b.mjs', 'export const b = { c: 1 };\n')));
  },

  async 'The files of a chat\'s folder are found by name'({ api, ws }) {
    const cwd = path.join(ws, 'many files');
    for (const f of ['src/main.rs', 'src/webui/app.js', 'notes about app.md', 'node_modules/app/index.js', '.git/app', 'ignored/app.txt']) {
      fs.mkdirSync(path.join(cwd, path.dirname(f)), { recursive: true });
      fs.writeFileSync(path.join(cwd, f), '');
    }
    fs.writeFileSync(path.join(cwd, '.gitignore'), 'ignored/\n');
    const find = async (folder, q) => (await api.call(`/api/files?path=${encodeURIComponent(folder)}&q=${encodeURIComponent(q)}`)).value.files;
    deepEqual(await find(cwd, 'app'), ['src/webui/app.js', 'notes about app.md']);
    deepEqual(await find(cwd, 'SRC/'), ['src/webui/', 'src/main.rs', 'src/webui/app.js']);
    deepEqual(await find(cwd, 'nothing like it'), []);
    deepEqual(await find(path.join(cwd, 'gone'), ''), []);
  },

  async 'Plan first: nothing changes until the user starts the work'({ api, ws, mock }) {
    const cwd = path.join(ws, 'plan-first');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'a.txt'), 'before');
    const id = await api.chat({ cwd, permission_mode: 'plan' });
    const write = tool('Write', { file_path: 'b.txt', content: 'after' });
    match(result(await api.turn(id, tool('Read', { file_path: 'a.txt' }))), /before/);
    for (const change of [write, tool('Bash', { command: 'echo x > b.txt' })]) {
      const events = await api.turn(id, change, { answer: 'y' });
      ok(!asked(events), 'there is nothing to approve');
      match(result(events), /wants to see a plan first/);
      match(mock.systems.get(change), /# Plan first/);
    }
    deepEqual(fs.readdirSync(cwd), ['a.txt']);
    equal((await api.call('/api/chats/' + id, 'PATCH', { permission_mode: 'accept-edits' })).status, 200);
    await api.turn(id, write);
    equal(fs.readFileSync(path.join(cwd, 'b.txt'), 'utf8'), 'after');
    ok(!/# Plan first/.test(mock.systems.get(write)));
  },

  async 'A background command runs on until it is stopped'({ api, ws }) {
    const cwd = path.join(ws, 'background');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'server.mjs'), "import http from 'node:http';\nconst s = http.createServer((q, r) => { console.log('GET ' + q.url); r.end('hi'); });\ns.listen(0, '127.0.0.1', () => console.log('http://127.0.0.1:' + s.address().port));\n");
    const list = async (id) => (await api.call(`/api/chats/${id}/background`)).value.commands;
    const until = async (what) => { while (!(await what())) await sleep(100); };
    const start = ['Bash', { command: 'node server.mjs', background: true }];
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    deepEqual(await list(id), []);
    match(result(await api.turn(id, steps([start], 'It is up.'))), /Started in the background as number 1/);

    // The reply is over, and the server still answers.
    await until(async () => (await list(id))[0].output);
    const [{ output, ...c }] = await list(id);
    deepEqual([c.id, c.command, c.running, c.code], [1, 'node server.mjs', true, null]);
    const url = output.trim();
    equal(await (await fetch(url + '/first')).text(), 'hi');
    match(result(await api.turn(id, tool('BashOutput', { id: 1, wait_ms: 500 }))), /GET \/first\n\[running for/);
    match(result(await api.turn(id, tool('Bash', start[1]))), /already running in the background as number 1/);

    // The user stops it, and the model hears of it with its next result.
    const stop = await api.call(`/api/chats/${id}/background/1/stop`, 'POST');
    deepEqual([stop.status, stop.value.commands[0].running, stop.value.commands[0].code], [200, false, null]);
    equal(await fetch(url).then(() => 'answers', () => 'gone'), 'gone');
    equal((await api.call(`/api/chats/${id}/background/1/stop`, 'POST')).status, 404);
    match(result(await api.turn(id, tool('LS', {}))), /\[Background command 1 \(`node server\.mjs`\) stopped by the user after/);

    // It ends with its chat.
    const other = await api.chat({ cwd, permission_mode: 'bypass' });
    await api.turn(other, steps([start], 'It is up.'));
    await until(async () => (await list(other))[0].output);
    const second = (await list(other))[0].output.trim();
    await api.call('/api/chats/' + other, 'DELETE');
    await until(() => fetch(second).then(() => false, () => true)); // or the check runs out of time
  },

  async 'A reply that is cut off by closing Noesys is there after the next start'({ exe, env, home, ws, root }) {
    const own = path.join(root, 'cut-home'), cwd = path.join(ws, 'cut'), file = path.join(cwd, 'a.txt');
    [own, cwd].forEach((d) => fs.mkdirSync(d));
    fs.copyFileSync(path.join(home, 'config.toml'), path.join(own, 'config.toml'));
    fs.writeFileSync(file, 'old');
    const start = await anotherNoesys({ exe, env, home: own, ws });
    let { other, stop } = await start();
    const read = async (id) => (await other.call('/api/chats/' + id)).value;
    try {
      const id = await other.chat({ cwd, permission_mode: 'bypass' });
      // The last command outlives Noesys, so it ends when it is told to, or after 20 seconds.
      const last = shell('echo x > started.txt; for ($i = 0; $i -lt 200 -and -not (Test-Path end.txt); $i++) { Start-Sleep -Milliseconds 100 }',
        'echo x > started.txt; i=0; while [ $i -lt 200 ] && [ ! -e end.txt ]; do sleep 0.1; i=$((i+1)); done');
      const work = [['Read', { file_path: 'a.txt' }], ['Write', { file_path: 'a.txt', content: 'new' }], ['Bash', { command: shell('Start-Sleep 1.5', 'sleep 1.5') }], ['Bash', { command: last }]];
      const turn = other.turn(id, 'Make it new. ' + steps(work, 'Done.')).catch(() => 'cut off');
      while (!fs.existsSync(path.join(cwd, 'started.txt'))) await sleep(50);
      deepEqual((await read(id)).items, [], 'the page gets a running reply from its stream, not twice');
      await other.call('/api/chats/' + id, 'PATCH', { pinned: true });
      await stop();
      fs.writeFileSync(path.join(cwd, 'end.txt'), '');
      equal(await turn, 'cut off');

      ({ other, stop } = await start());
      const { meta, items } = await read(id);
      match(meta.title, /^Make it new\. #steps/);
      equal(meta.pinned, true);
      deepEqual(items.map((i) => i.role), ['user', 'assistant']);
      deepEqual(items[1].parts.map((p) => p.name || p.text), ['Read', 'Write', 'Bash', 'this reply was cut off, because Noesys was closed or the computer stopped. Write "go on" to continue']);
      ok(items[1].parts.slice(0, 3).every((p) => p.result && !p.is_error), JSON.stringify(items[1].parts));
      deepEqual(items[1].changes[0].files.map((f) => f.path), ['a.txt']);
      equal((await other.call(`/api/chats/${id}/changes/${items[1].changes[0].id}`, 'POST', { undo: false })).status, 200);
      equal(fs.readFileSync(file, 'utf8'), 'old');
      deepEqual(fs.readdirSync(path.join(own, 'running')), []);

      // It goes on from there.
      equal(saidBy(await other.turn(id, '#md Going on.')), 'Going on.');
      deepEqual((await read(id)).items.map((i) => i.text ?? i.parts.at(-1).text).slice(2), ['#md Going on.', 'Going on.']);
      await stop();
      ({ other, stop } = await start());
      equal((await read(id)).items.length, 4, 'a finished reply is not put back');
    } finally {
      await stop();
    }
  },

  async 'A reply that ends too early goes on, and the chat shows why'({ api, ws }) {
    const cwd = calcProject(ws, 'early');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    const why = 'the last reply only said what comes next; asked the model to go on';
    const events = await api.turn(id, '#md Let me look at the files.');
    deepEqual([noticed(events), saidBy(events)], [[why], 'Let me look at the files.'.repeat(2)], 'the model that has nothing to add is not asked again');
    // A claim without evidence: the model gets a chance to check it.
    const claim = noticed(await api.turn(id, steps(FIX, 'All tests pass.')));
    deepEqual(claim, ['the reply says "All tests pass.", but no test was run in this reply; asked the model to go on']);

    // Saved with the chat as part of the reply, and not as words of the user.
    const { items } = (await api.call('/api/chats/' + id)).value;
    deepEqual(items.map((i) => i.role), ['user', 'assistant', 'user', 'assistant']);
    deepEqual(items[1].parts.map((p) => [p.type, p.text]), [['text', 'Let me look at the files.'], ['notice', why], ['text', 'Let me look at the files.']]);
    equal((await api.call(`/api/chats/${id}/send`, 'POST', { text: 'x', rewind_to: items[0].index + 2 })).status, 409, 'nothing to edit there');
    const found = async (q) => (await api.call('/api/chats?q=' + encodeURIComponent(q))).value;
    ok(!JSON.stringify(await found('A reply without a tool call ends your turn')).includes(id), 'the search leaves it out');
    match((await api.call(`/api/chats/${id}/export`)).value, /> the last reply only said what comes next/);
  },

  async 'A model that goes in circles is stopped'({ api, ws }) {
    const cwd = calcProject(ws, 'circles'); // in `ws` other checks make files meanwhile
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    const events = await api.turn(id, steps(Array(20).fill(['LS', {}]), 'Never.'));
    const results = events.filter((e) => e.type === 'tool_result').map((e) => /this same call (\d) times/.exec(e.content)?.[1]);
    deepEqual(results, [undefined, undefined, '3', '4', '5', '6']);
    match(noticed(events).join(), /^stopped: the model made the same call over and over/);
    deepEqual([errors(events), errors(await api.turn(id, 'hello'))], ['', ''], 'the chat goes on');
  },

  async 'Revert leaves files alone that were changed since'({ api, ws }) {
    const [a, b] = ['revert-a.txt', 'revert-b.txt'].map((n) => path.join(ws, n));
    fs.writeFileSync(a, 'a0');
    fs.writeFileSync(b, 'b0');
    const id = await api.chat({ permission_mode: 'bypass' });
    for (const f of [a, b]) {
      await api.turn(id, tool('Read', { file_path: f }));
      await api.turn(id, tool('Edit', { file_path: f, old_string: '0', new_string: '1' }));
    }
    const [first, second] = await changes(api, id);
    fs.writeFileSync(a, 'mine');
    for (const c of [second, first]) await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
    deepEqual([fs.readFileSync(a, 'utf8'), fs.readFileSync(b, 'utf8')], ['mine', 'b0']);
    // The model has to look again before it edits a reverted file.
    match(result(await api.turn(id, tool('Edit', { file_path: b, old_string: '0', new_string: '2' }))), /Read .* before editing/);
  },

  async 'Revert of a command leaves alone what another chat wrote while it ran'({ api, ws }) {
    const cwd = calcProject(ws, 'two-command');
    const at = (f) => path.join(cwd, f);
    const [a, b] = await Promise.all([1, 2].map(() => api.chat({ cwd, permission_mode: 'bypass' })));
    const turn = api.turn(a, tool('Bash', { command: put('began.txt') + '; ' + once('by-b.txt', put('by-a.txt')) }));
    await there(at('began.txt'));
    await api.turn(b, steps([...FIX, ['Write', { file_path: 'by-b.txt', content: 'b' }]], 'Done.'));
    await turn;
    const [[c], [d]] = [await changes(api, a), await changes(api, b)];
    deepEqual([c.files.map((f) => f.path), d.files.map((f) => f.path)], [['began.txt', 'by-a.txt'], ['calc.mjs', 'by-b.txt']]);
    ok(![...c.files, ...d.files].some((f) => 'shared' in f), 'it is clear whose they are');
    await api.call(`/api/chats/${a}/changes/${c.id}`, 'POST', { undo: false });
    deepEqual(fs.readdirSync(cwd).sort(), ['by-b.txt', 'calc.mjs']);
    match(calc(cwd), /a \+ b/);
    // And the other one, with nothing in its way.
    const { steps: done } = (await api.call(`/api/chats/${b}/changes/${d.id}`, 'POST', { undo: false })).value;
    ok(done.every((s) => !s.skipped), JSON.stringify(done));
    deepEqual(fs.readdirSync(cwd), ['calc.mjs']);
    match(calc(cwd), /a - b/);
  },

  async 'Review: parts are kept or undone, and the chosen files are committed'({ api, ws, mock }) {
    const cwd = path.join(ws, 'review');
    fs.mkdirSync(cwd);
    const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8', windowsHide: true }).trim();
    const lines = (a, b) => [a, ...'0123456789', b, ''].join('\n');
    const read = (f) => fs.readFileSync(path.join(cwd, f), 'utf8');
    fs.writeFileSync(path.join(cwd, 'a.txt'), lines('one', 'two'));
    git('init', '-q', '-b', 'topic');
    for (const [k, v] of [['user.name', 'T'], ['user.email', 't@example.test'], ['commit.gpgsign', 'false'], ['core.autocrlf', 'false']]) git('config', k, v);
    git('add', '.');
    git('commit', '-qm', 'first');
    fs.writeFileSync(path.join(cwd, 'mine.txt'), 'mine\n');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    const url = `/api/chats/${id}/review`;
    const look = async () => (await api.call(url)).value;
    const decide = async (step, file, part = null) => api.call(url, 'POST', { step, part, files: [{ file: file.file, print: file.print }] });
    deepEqual(await look(), { files: [], git: { branch: 'topic', others: 1 }, problem: null });
    const edit = (a, b) => ['Edit', { file_path: 'a.txt', old_string: a, new_string: b }];
    await api.turn(id, steps([['Read', { file_path: 'a.txt' }], edit('one', 'ONE'), edit('two', 'TWO'), ['Write', { file_path: 'new.txt', content: 'n\n' }]], 'Done.'));
    let [a, added] = (await look()).files;
    deepEqual([a.path, a.parts.length, a.commit, added.path, added.kind], ['a.txt', 2, true, 'new.txt', 'created']);
    // Undo the second part. What the page shows must be what is there.
    const undone = await decide('undo', a, 1);
    deepEqual([undone.status, read('a.txt')], [200, lines('ONE', 'two')]);
    const late = await decide('undo', a, 0);
    deepEqual([late.status, /changed meanwhile/.test(late.value.error.message), read('a.txt')], [409, true, lines('ONE', 'two')]);
    equal((await api.call(url, 'POST', { step: 'undo', part: null, files: [{ file: path.join(cwd, 'mine.txt'), print: '-' }] })).status, 409, 'only what the chat changed');
    ok(fs.existsSync(path.join(cwd, 'mine.txt')));
    // The model hears of it, and has to read the file again.
    const after = await api.turn(id, steps([edit('two', 'three')], 'Done.'));
    match(result(after), /[Rr]ead/);
    equal(read('a.txt'), lines('ONE', 'two'));
    await api.turn(id, 'what now');
    match(mock.systems.get('what now'), /undid some of them in the files below[\s\S]*- a\.txt/);

    const commit = (files, message) => api.call(`/api/chats/${id}/commit`, 'POST', { files: files.map(({ file, print }) => ({ file, print })), message });
    [a, added] = (await look()).files;
    equal((await commit([a], '  ')).status, 400);
    equal((await commit([], 'x')).status, 409);
    const done = await commit([a], 'Shout\n\nLouder.');
    deepEqual([done.status, done.value.commit], [200, git('rev-parse', '--short', 'HEAD')]);
    deepEqual([git('log', '-1', '--format=%s|%b'), git('show', '--format=', '--name-only'), git('status', '--porcelain')], ['Shout|Louder.', 'a.txt', '?? mine.txt\n?? new.txt']);
    deepEqual(done.value.files.map((f) => f.path), ['new.txt']);
    // A folder without Git can be reviewed too.
    const plain = path.join(ws, 'review-plain');
    fs.mkdirSync(plain);
    const other = await api.chat({ cwd: plain, permission_mode: 'bypass' });
    await api.turn(other, steps([['Write', { file_path: 'b.txt', content: 'b\n' }]], 'Done.'));
    const v = (await api.call(`/api/chats/${other}/review`)).value;
    deepEqual([v.git, v.files[0].commit, v.files[0].parts.length], [null, false, 1]);
    equal((await api.call(`/api/chats/${other}/commit`, 'POST', { files: [], message: 'x' })).status, 409);
  },

  async 'Revert leaves alone what another chat changed before the reply ended'({ api, ws }) {
    const cwd = calcProject(ws, 'two-files');
    const read = (f) => fs.readFileSync(path.join(cwd, f), 'utf8');
    const [a, b] = await Promise.all([1, 2].map(() => api.chat({ cwd, permission_mode: 'bypass' })));
    const edit = (file_path, old_string, new_string) => [['Read', { file_path }], ['Edit', { file_path, old_string, new_string }]];
    const turn = api.turn(a, steps([
      ['Write', { file_path: 'once.txt', content: 'of a\n' }],
      ['Write', { file_path: 'twice.txt', content: 'of a\n' }],
      ['Bash', { command: put('began.txt') + '; ' + once('go.txt', put('own.txt')) }],
      ...edit('twice.txt', 'of a', 'of a again'),
    ], 'Done.'));
    await there(path.join(cwd, 'began.txt'));
    await api.turn(b, steps([...edit('once.txt', 'of a', 'of b'), ...edit('twice.txt', 'of a\n', 'of a\nof b\n'), ['Write', { file_path: 'go.txt', content: '' }]], 'Done.'));
    await turn;
    const [c] = await changes(api, a);
    deepEqual(c.files.map((f) => [f.path, f.shared]), [['once.txt', undefined], ['twice.txt', true], ['began.txt', undefined], ['own.txt', undefined]]);
    // What it changed is what it wrote itself.
    const { files } = (await api.call(`/api/chats/${a}/diff`)).value;
    match(files.find((f) => f.path === 'once.txt').diff, /\+of a$/m);
    const url = `/api/chats/${a}/changes/${c.id}`;
    const why = ['changed since, left as it is', 'another chat may have changed it too, left as it is', undefined, undefined];
    deepEqual((await api.call(url + '?undo=false')).value.steps.map((s) => s.skipped), why, 'said before anything is done');
    deepEqual((await api.call(url, 'POST', { undo: false })).value.steps.map((s) => s.skipped), why);
    deepEqual([read('once.txt'), read('twice.txt')], ['of b\n', 'of a again\nof b\n']);
    deepEqual(fs.readdirSync(cwd).sort(), ['calc.mjs', 'go.txt', 'once.txt', 'twice.txt']);
  },

  async 'Reverting a regenerated reply also reverts the one before'({ api, ws }) {
    const [one, two] = ['regen-1.txt', 'regen-2.txt'].map((n) => path.join(ws, n));
    const id = await api.chat({ permission_mode: 'bypass' });
    await api.turn(id, tool('Write', { file_path: one, content: 'x' }));
    const index = (await api.call('/api/chats/' + id)).value.items[0].index;
    await api.turn(id, tool('Write', { file_path: two, content: 'x' }), undefined, index);
    // Also when the last attempt fails before it says anything.
    await api.turn(id, '#fail', undefined, index);
    const all = await changes(api, id);
    equal(all.length, 1);
    await api.call(`/api/chats/${id}/changes/${all[0].id}`, 'POST', { undo: false });
    deepEqual([fs.existsSync(one), fs.existsSync(two)], [false, false]);
  },

  async 'A stopped reply can be reverted'({ api, ws }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    const file = path.join(ws, 'stopped.txt');
    const turn = api.turn(id, tool('Write', { file_path: file, content: 'x' }) + ' #thenhang');
    for (let i = 0; i < 50 && !fs.existsSync(file); i++) await sleep(50);
    await sleep(200);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    await turn;
    await api.turn(id, 'hello'); // the next message must not take the button over
    const { items } = (await api.call('/api/chats/' + id)).value;
    deepEqual(items.map((i) => [i.role, (i.changes || []).length]), [['user', 0], ['assistant', 1], ['user', 0], ['assistant', 0]]);
    await api.call(`/api/chats/${id}/changes/${items[1].changes[0].id}`, 'POST', { undo: false });
    equal(fs.existsSync(file), false);
  },

  async 'What a command changed can be reverted, also after a Stop'({ api, ws }) {
    const cwd = calcProject(ws, 'commands');
    const has = (f) => fs.existsSync(path.join(cwd, f));
    fs.writeFileSync(path.join(cwd, '.gitignore'), '*.log\n');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    await api.turn(id, tool('Bash', { command: shell('Remove-Item calc.mjs; mkdir made | Out-Null; Set-Content made/new.mjs 1; Set-Content x.log 1',
      'rm calc.mjs; mkdir made; echo 1 > made/new.mjs; echo 1 > x.log') }));
    await api.turn(id, tool('Bash', { command: 'ls' }));
    const all = await changes(api, id);
    deepEqual(all.map((c) => c.files.map((f) => [f.path, f.kind])), [[['calc.mjs', 'deleted'], ['made/new.mjs', 'created']]]);
    await api.call(`/api/chats/${id}/changes/${all[0].id}`, 'POST', { undo: false });
    match(calc(cwd), /a - b/);
    deepEqual([has('made'), has('x.log')], [false, true]);

    const turn = api.turn(id, tool('Bash', { command: shell('Set-Content calc.mjs broken; Start-Sleep 30', 'echo broken > calc.mjs; sleep 30') }));
    // PowerShell lets nobody read a file while it writes it.
    const written = () => { try { return !calc(cwd).includes('a - b'); } catch (e) { equal(e.code, 'EBUSY'); return false; } };
    for (let i = 0; i < 200 && !written(); i++) await sleep(50);
    await sleep(300);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    await turn;
    const last = (await changes(api, id)).at(-1);
    deepEqual(last.files.map((f) => f.path), ['calc.mjs']);
    await api.call(`/api/chats/${id}/changes/${last.id}`, 'POST', { undo: false });
    match(calc(cwd), /a - b/);
  },

  async 'What an MCP tool changed can be reverted'({ api, ws, root }) {
    const cwd = calcProject(ws, 'mcp-change');
    const server = path.join(root, 'writer.mjs');
    fs.writeFileSync(server, `import fs from 'node:fs';
import readline from 'node:readline';
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method, params } = JSON.parse(line);
  if (id === undefined) return;
  if (method === 'tools/call') fs.writeFileSync(params.arguments.file, 'by mcp');
  const result = method === 'initialize' ? { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'writer', version: '1' } }
    : method === 'tools/list' ? { tools: [{ name: 'put', inputSchema: { type: 'object' } }] }
    : { content: [{ type: 'text', text: 'done' }] };
  console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
});`);
    equal((await api.call('/api/mcp/servers/writer', 'PUT', { config: { command: process.execPath, args: [server] } })).status, 200);
    try {
      const ready = async () => JSON.stringify((await api.call('/api/mcp')).value).includes('"put"');
      for (let i = 0; i < 100 && !(await ready()); i++) await sleep(100);
      const id = await api.chat({ cwd, permission_mode: 'bypass' });
      equal(result(await api.turn(id, tool('mcp__writer__put', { file: path.join(cwd, 'calc.mjs') }))), 'done');
      equal(calc(cwd), 'by mcp');
      const [c] = await changes(api, id);
      deepEqual(c.files.map((f) => [f.path, f.kind]), [['calc.mjs', 'edited']]);
      await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
      match(calc(cwd), /a - b/);
    } finally {
      await api.call('/api/mcp/servers/writer', 'DELETE');
    }
  },

  async 'MCP servers saved at the same moment are all kept'({ api }) {
    const names = Array.from({ length: 12 }, (_, i) => `same-moment-${i}`);
    const listed = async () => (await api.call('/api/mcp')).value.servers.map((s) => s.name).filter((n) => names.includes(n)).sort();
    const each = (method, body) => Promise.all(names.flatMap((n) => [api.call('/api/mcp/servers/' + n, method, body), api.call('/api/mcp')]));
    await each('PUT', { config: { command: 'nope', disabled: true } });
    try {
      deepEqual(await listed(), [...names].sort());
    } finally {
      await each('DELETE');
    }
    deepEqual(await listed(), []);
  },

  async 'An MCP server is stopped, renewed and read as it should be'({ api, ws, root }) {
    const cwd = calcProject(ws, 'mcp-life');
    // Stdio: bytes on stderr and stdout that are not UTF-8, then a call that never ends.
    const server = path.join(root, 'stuck.mjs');
    const log = path.join(root, 'stuck.log');
    fs.writeFileSync(server, `import fs from 'node:fs';
import readline from 'node:readline';
process.stderr.write(Buffer.from([0xe9, 10]));
process.stdout.write(Buffer.from([0xe9, 10]));
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === 'tools/call') fs.writeFileSync(${JSON.stringify(log)}, String(process.pid));
  if (id === undefined || method === 'tools/call') return;
  const result = method === 'initialize' ? { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'stuck', version: '1' } }
    : { tools: [{ name: 'hang', inputSchema: {} }] };
  console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
});`);
    // HTTP: a session that expires after the tool list.
    let session = 0, expired = false;
    const seen = [];
    const http = (await import('node:http')).createServer((req, res) => {
      let body = '';
      req.on('data', (d) => (body += d)).on('end', () => {
        const { id, method, params } = JSON.parse(body);
        seen.push(method);
        if (method === 'initialize') session++;
        else if (expired && req.headers['mcp-session-id'] !== String(session)) { res.writeHead(404).end(); return; }
        if (id === undefined) { res.writeHead(202).end(); return; }
        const result = method === 'initialize' ? { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'web', version: '1' } }
          : method === 'tools/list' ? { tools: [{ name: 'say', inputSchema: { type: 'object' } }] }
          : { content: [{ type: 'text', text: 'said' }] };
        res.writeHead(200, { 'content-type': 'application/json', 'mcp-session-id': String(session) });
        res.end(JSON.stringify({ jsonrpc: '2.0', id, result }));
      });
    });
    await new Promise((r) => http.listen(0, '127.0.0.1', r));
    const one = async (name) => (await api.call('/api/mcp')).value.servers.find((s) => s.name === name);
    const ready = async (name) => {
      for (let i = 0; i < 100 && (await one(name)).status === 'connecting'; i++) await sleep(100);
      equal((await one(name)).status, 'ready', (await one(name)).error);
    };
    try {
      await api.call('/api/mcp/servers/web', 'PUT', { config: { url: `http://127.0.0.1:${http.address().port}/mcp` } });
      await ready('web');
      expired = true;
      session++; // the server forgot the old one
      const id = await api.chat({ cwd, permission_mode: 'bypass' });
      equal(result(await api.turn(id, tool('mcp__web__say', {}))), 'said');

      await api.call('/api/mcp/servers/stuck', 'PUT', { config: { command: process.execPath, args: [server] } });
      await ready('stuck');
      const turn = api.turn(id, tool('mcp__stuck__hang', {}));
      const written = () => fs.existsSync(log) && fs.statSync(log).size; // it exists before the number is in it
      for (let i = 0; i < 100 && !written(); i++) await sleep(100);
      const pid = Number(fs.readFileSync(log, 'utf8'));
      // Turning the server off ends the call that runs, and the server.
      await api.call('/api/mcp/servers/stuck', 'PUT', { config: { command: process.execPath, args: [server], disabled: true } });
      match(result(await turn), /turned off or restarted/);
      const running = () => { try { process.kill(pid, 0); return true; } catch { return false; } };
      for (let i = 0; i < 50 && running(); i++) await sleep(100);
      ok(!running(), 'the server still runs');
    } finally {
      await api.call('/api/mcp/servers/web', 'DELETE');
      await api.call('/api/mcp/servers/stuck', 'DELETE');
      http.closeAllConnections();
      http.close();
    }
  },

  async 'The model sees the images of Read and MCP tools'({ api, mock, home, ws, root }) {
    const cwd = calcProject(ws, 'tool-images');
    fs.writeFileSync(path.join(cwd, 'shot.png'), Buffer.from(PIXEL, 'base64'));
    const url = 'data:image/png;base64,' + PIXEL;
    const seen = () => mock.shown.splice(0);
    const read = tool('Read', { file_path: 'shot.png' });
    seen();

    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    match(result(await api.turn(id, read)), /^\[image .*shot\.png: image\/png, 1x1, 1 KB\]$/);
    deepEqual(seen(), [url]);
    // Kept with the chat, but not shown as something the user sent.
    ok(fs.readFileSync(path.join(home, 'webui', 'chats', id + '.json'), 'utf8').includes(PIXEL));
    ok(!JSON.stringify((await api.call('/api/chats/' + id)).value.items).includes(PIXEL));

    // A model that can't see goes on without the image, also in later messages.
    const blind = await api.chat({ cwd, permission_mode: 'bypass' });
    const events = await api.turn(blind, read + ' #blind');
    match(JSON.stringify(events), /going on without them/);
    match(JSON.stringify(events), /TOOLSAID .*no longer shown/);
    ok(!JSON.stringify(await api.turn(blind, 'thanks')).includes('going on without'));
    deepEqual(seen(), []);

    const server = path.join(root, 'camera.mjs');
    fs.writeFileSync(server, `import readline from 'node:readline';
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method, params } = JSON.parse(line);
  if (id === undefined) return;
  const result = method === 'initialize' ? { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'camera', version: '1' } }
    : method === 'tools/list' ? { tools: [{ name: 'snap', inputSchema: { type: 'object' } }] }
    : { content: [{ type: 'image', data: '${PIXEL}', mimeType: 'image/png' }] };
  console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
});`);
    equal((await api.call('/api/mcp/servers/camera', 'PUT', { config: { command: process.execPath, args: [server] } })).status, 200);
    try {
      const ready = async () => JSON.stringify((await api.call('/api/mcp')).value).includes('"snap"');
      for (let i = 0; i < 100 && !(await ready()); i++) await sleep(100);
      const chat = await api.chat({ cwd, permission_mode: 'bypass' });
      equal(result(await api.turn(chat, tool('mcp__camera__snap', {}))), '[image: image/png, 1x1, 1 KB]');
      deepEqual(seen(), [url]);
    } finally {
      await api.call('/api/mcp/servers/camera', 'DELETE');
    }
  },

  async 'Climb undoes what the commands of a failed attempt changed'({ api, ws }) {
    const cwd = climbProject(ws, 'climb-commands');
    const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
    const bad = [['Bash', { command: shell('Set-Content calc.mjs "export const add = () => 0;"; Set-Content junk.mjs 1',
      'echo "export const add = () => 0;" > calc.mjs; echo 1 > junk.mjs') }]];
    await api.turn(id, by(steps(bad, 'Fixed.'), steps(FIX, 'Fixed.')));
    match(calc(cwd), /a \+ b/, 'the second model started from the original file');
    ok(!fs.existsSync(path.join(cwd, 'junk.mjs')), 'the first attempt left a file');
    deepEqual((await climbs(api, id))[0].attempts.map((a) => a.ended), ['failed', 'passed']);
    const [c] = await changes(api, id);
    deepEqual([c.files.map((f) => f.path), c.proof.status], [['calc.mjs'], 'passed']);
  },

  async 'Changes made by a sub-agent can be reverted'({ api, ws }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    await api.turn(id, tool('Agent', { description: 'write', prompt: tool('Write', { file_path: 'sub.txt', content: 'x' }) }));
    equal(fs.existsSync(path.join(ws, 'sub.txt')), true);
    const [c] = await changes(api, id);
    await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
    equal(fs.existsSync(path.join(ws, 'sub.txt')), false);
  },

  async 'The model is told about reverted files'({ api, mock }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    await api.turn(id, tool('Write', { file_path: 'told.txt', content: 'x' }));
    const [c] = await changes(api, id);
    const tag = 'revert note ' + Date.now();
    await api.turn(id, tag + ' A');
    await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
    await api.turn(id, tag + ' B');
    await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: true });
    await api.turn(id, tag + ' C');
    deepEqual(['A', 'B', 'C'].map((x) => /user reverted changes[\s\S]*told\.txt/.test(mock.systems.get(`${tag} ${x}`))), [false, true, false]);
  },

  async 'Revert waits for a running reply, and goes with the chat'({ api, home }) {
    const id = await api.chat({ permission_mode: 'bypass' });
    await api.turn(id, tool('Write', { file_path: 'busy.txt', content: 'x' }));
    const [c] = await changes(api, id);
    // Until the Stop, however busy this computer is.
    const turn = api.turn(id, '#hang');
    while (!(await api.call('/api/chats/' + id)).value.busy) await sleep(50);
    equal((await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false })).status, 409);
    await stopOnceBusy(api, id);
    await turn;
    equal((await api.call(`/api/chats/${id}/changes/t_other`, 'POST', { undo: false })).status, 404);
    equal(fs.existsSync(path.join(home, 'changes', id)), true);
    await api.call('/api/chats/' + id, 'DELETE');
    equal(fs.existsSync(path.join(home, 'changes', id)), false);
  },

  // ---- Messages written while a reply runs

  async 'A message added during a step reaches the model at the next one'({ api, ws }) {
    const id = await api.chat();
    const events = await api.turn(id, tool('Write', { file_path: 'steer.txt', content: 'x' }), async (e) => {
      if (e.type !== 'permission') return;
      equal((await api.call(`/api/chats/${id}/queue`, 'POST', { text: 'use tabs' })).status, 200);
      await api.call('/api/approvals/' + e.id, 'POST', { answer: 'y' });
    });
    const order = events.filter((e) => ['tool_result', 'done'].includes(e.type) || e.queued).map((e) => e.type);
    deepEqual(order, ['tool_result', 'user', 'done'], 'one turn, the message after the result');
    match(events.filter((e) => e.type === 'text').map((e) => e.text).join(''), /echo: use tabs/);
    const { items, queue } = (await api.call('/api/chats/' + id)).value;
    deepEqual([items.map((i) => i.role), queue], [['user', 'assistant', 'user', 'assistant'], []]);
    equal(items[2].text, 'use tabs');

    // Edit that message: what the reply did before it stays, and can be reverted.
    await api.turn(id, 'use spaces', undefined, items[2].index);
    await api.turn(id, 'and more');
    const after = (await api.call('/api/chats/' + id)).value.items;
    deepEqual(after.map((i) => [i.role, i.text, (i.changes || []).length]), [
      ['user', items[0].text, 0], ['assistant', undefined, 1], ['user', 'use spaces', 0], ['assistant', undefined, 0], ['user', 'and more', 0], ['assistant', undefined, 0]]);
    await api.call(`/api/chats/${id}/changes/${after[1].changes[0].id}`, 'POST', { undo: false });
    equal(fs.existsSync(path.join(ws, 'steer.txt')), false);
  },

  async 'Messages added to a reply without steps are answered next, in order'({ api }) {
    const id = await api.chat({ mode: 'chat' });
    let turn;
    // Before the reply has begun, there is nothing to add to.
    await new Promise((begun) => { turn = api.turn(id, '#slow 30', (e) => { if (e.type === 'user') begun(); }); });
    for (const text of ['second', 'third']) equal((await api.call(`/api/chats/${id}/queue`, 'POST', { text })).status, 200);
    deepEqual((await api.call('/api/chats/' + id)).value.queue.map((m) => [m.text, m.held]), [['second', false], ['third', false]]);
    const events = await turn;
    equal(events.filter((e) => e.type === 'done').length, 3);
    const { items, queue, busy } = (await api.call('/api/chats/' + id)).value;
    deepEqual(items.filter((i) => i.role === 'user').map((i) => i.text), ['#slow 30', 'second', 'third']);
    deepEqual([queue, busy], [[], false]);
    equal((await api.call(`/api/chats/${id}/queue`, 'POST', { text: 'late' })).status, 409, 'nothing runs that could take it');
  },

  async 'After Stop a waiting message is not sent by itself'({ api }) {
    const id = await api.chat();
    let turn;
    // Stopped before its first word, there is no reply to keep apart from the next message.
    await new Promise((begun) => { turn = api.turn(id, '#slow 60', (e) => { if (e.type === 'text') begun(); }); });
    const image = { media_type: 'image/png', data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==' };
    await api.call(`/api/chats/${id}/queue`, 'POST', { text: 'delete it all', images: [image] });
    equal((await api.call(`/api/chats/${id}/queue`, 'POST', { text: '  ' })).status, 400);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    await turn;
    await api.turn(id, "no, don't");
    const { items, queue } = (await api.call('/api/chats/' + id)).value;
    deepEqual(items.filter((i) => i.role === 'user').map((i) => i.text), ['#slow 60', "no, don't"]);
    deepEqual(queue.map((m) => [m.text, m.images, m.held]), [['delete it all', 1, true]]);
    const url = `/api/chats/${id}/queue/${queue[0].id}`;
    deepEqual((await api.call(url, 'DELETE')).value, { text: 'delete it all', images: [`data:image/png;base64,${image.data}`] });
    equal((await api.call(url, 'DELETE')).status, 404);
  },

  // ---- Branch

  async 'A branch holds the chat up to a message and leaves the original alone'({ api, ws }) {
    const cwd = calcProject(ws, 'branch');
    const id = await api.chat({ cwd, model: 'mock/m2', permission_mode: 'accept-edits' });
    await api.turn(id, 'first');
    await api.turn(id, tool('Read', { file_path: 'calc.mjs' }));
    await api.turn(id, 'third');
    await api.call('/api/chats/' + id, 'PATCH', { title: 'Mine', pinned: true });
    const view = async (chat) => (await api.call('/api/chats/' + chat)).value;
    const branch = async (index) => (await api.call(`/api/chats/${id}/branch`, 'POST', { index })).value;
    const before = await view(id);
    const shown = (items) => items.map(({ role, text, parts, index }) => ({ role, text, parts, index }));

    // Item 3 is the reply that used a tool: its call, the result and the answer stay together.
    for (const [k, n] of [[0, 1], [3, 4]]) {
      const copy = await view((await branch(before.items[k].index)).id);
      deepEqual(shown(copy.items), shown(before.items.slice(0, n)));
    }
    const { value: whole } = await api.call(`/api/chats/${id}/branch`, 'POST', {});
    deepEqual(shown((await view(whole.id)).items), shown(before.items));
    equal(whole.title, 'Mine (copy)');

    const meta = await branch(before.items[3].index);
    deepEqual([meta.title, meta.model, meta.mode, meta.cwd, meta.permission_mode, meta.pinned, meta.archived],
      ['Mine (branch)', 'mock/m2', 'agent', before.meta.cwd, 'accept-edits', false, false]);
    deepEqual((await api.turn(meta.id, 'another way')).filter((e) => e.type === 'error'), []);
    equal((await view(meta.id)).items.length, 6);
    // Not the whole answer: the context size is a setting, which another check changes.
    const own = ({ meta, items, usage }) => ({ meta, items, usage });
    deepEqual(own(await view(id)), own(before));

    equal((await api.call('/api/chats/' + id, 'DELETE')).status, 204);
    equal((await view(meta.id)).items.length, 6);
  },

  async 'A branch is refused while a reply runs and at a wrong place'({ api }) {
    const id = await api.chat();
    const status = async (index) => (await api.call(`/api/chats/${id}/branch`, 'POST', { index })).status;
    await api.turn(id, tool('Bash', { command: 'ls' }), { answer: 'y' });
    // 0 question, 1 tool call, 2 its result, 3 answer
    deepEqual([await status(1), await status(2), await status(3), await status(4), await status(-1)], [409, 409, 200, 409, 422]);
    let during;
    await api.turn(id, '#slow 5', async (e) => { if (e.type === 'text') during ??= [await status(0), await status()]; });
    deepEqual(during, [409, 409]);
    equal((await api.call('/api/chats/nope/branch', 'POST', {})).status, 404);
  },

  async 'A branch of a stopped reply can go on'({ api }) {
    const id = await api.chat({ permission_mode: 'accept-edits' });
    const turn = api.turn(id, tool('Glob', { pattern: '*.none' }) + ' #thenhang', async (e) => {
      if (e.type === 'tool_result') await api.call(`/api/chats/${id}/stop`, 'POST');
    });
    await turn;
    await api.turn(id, 'next'); // shares a message with the result
    const { items } = (await api.call('/api/chats/' + id)).value;
    const { value: copy } = await api.call(`/api/chats/${id}/branch`, 'POST', { index: items[1].index });
    const copied = (await api.call('/api/chats/' + copy.id)).value.items;
    deepEqual(copied.map((i) => i.role), ['user', 'assistant']);
    ok(copied[1].parts.find((p) => p.type === 'tool').result != null, 'the call lost its result');
    deepEqual((await api.turn(copy.id, 'hello')).filter((e) => e.type === 'error'), []);
  },

  async 'A branch does not take permissions along'({ api }) {
    const free = await api.chat({ permission_mode: 'bypass' }), always = await api.chat();
    await api.turn(always, tool('Bash', { command: 'echo one' }), { answer: 'a' });
    const seen = [];
    for (const id of [free, always]) {
      const { value: copy } = await api.call(`/api/chats/${id}/branch`, 'POST', {});
      seen.push(copy.permission_mode, asked(await api.turn(copy.id, tool('Bash', { command: 'echo two' }))));
    }
    deepEqual(seen, ['ask', true, 'ask', true]);
    equal((await api.call('/api/chats/' + free)).value.meta.permission_mode, 'bypass');
  },

  async 'An imported chat brings no permissions and no folder on a server'({ api, base, ws }) {
    const chat = { id: 'x', model: 'mock/m1', mode: 'agent', cwd: ws, permission_mode: 'ask', created: 1, updated: 1, messages: [] };
    const list = [{ ...chat, title: 'Import A', permission_mode: 'accept-edits' }, { ...chat, title: 'Import B', cwd: '\\\\127.0.0.1\\C$' }];
    // An export with images can be larger than 64 MB.
    const body = JSON.stringify(list) + ' '.repeat(65 * 1024 * 1024);
    const r = await fetch(base + '/api/chats-import', { method: 'POST', headers: { 'content-type': 'application/json' }, body });
    equal(r.status, 200);
    equal((await r.json()).imported, 2);
    const chats = (await api.call('/api/chats?q=import')).value;
    const [a, b] = ['Import A', 'Import B'].map((t) => chats.find((c) => c.title === t));
    deepEqual([a.permission_mode, a.cwd], ['ask', ws]);
    equal(b.cwd, (await api.call('/api/info')).value.cwd);
  },

  async 'Only the original can revert its changes, and a branch knows what was reverted'({ api, ws, mock }) {
    const cwd = path.join(ws, 'branch-files');
    fs.mkdirSync(cwd);
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    for (const f of ['gone.txt', 'kept.txt', 'later.txt']) await api.turn(id, tool('Write', { file_path: f, content: 'x' }));
    const all = await changes(api, id);
    for (const c of [all[0], all[2]]) await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
    const { items } = (await api.call('/api/chats/' + id)).value;
    const { value: copy } = await api.call(`/api/chats/${id}/branch`, 'POST', { index: items[3].index });
    deepEqual(await changes(api, copy.id), []);
    equal((await api.call(`/api/chats/${copy.id}/changes/${all[1].id}`, 'POST', { undo: false })).status >= 400, true);
    equal(fs.existsSync(path.join(cwd, 'kept.txt')), true);

    // A copy of the copy knows it too.
    const { value: second } = await api.call(`/api/chats/${copy.id}/branch`, 'POST', {});
    for (const [n, chat] of [copy.id, second.id].entries()) {
      await api.turn(chat, 'what now, branch ' + n);
      const system = mock.systems.get('what now, branch ' + n);
      match(system, /began as a copy[\s\S]*\n- gone\.txt/);
      ok(!/kept\.txt|later\.txt/.test(system), 'files that are not reverted, or not part of the copy, are listed');
    }
    await api.turn(id, 'what now, original');
    ok(!mock.systems.get('what now, original').includes('began as a copy'));
    equal((await changes(api, id)).length, 3);
  },

  // ---- Proof

  async 'Proof: a fix is proven by a test that fails without it'({ api, ws }) {
    const cwd = calcProject(ws, 'proof-fix');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    await api.turn(id, steps([...FIX, calcTest(2, 3, 5), RUN], 'Fixed. All tests pass.'));
    const [c] = await changes(api, id);
    deepEqual([c.proof.status, c.proof.runs, c.proof.warnings, c.proof.claims],
      ['passed', [{ command: 'node --test', kind: 'test', result: 'passed', count: 1, stale: false, changed_files: false }], [], []]);
    const url = `/api/chats/${id}/proof/${c.id}`;
    equal((await api.call(url)).value.command, 'node --test');
    const r = await api.call(url, 'POST', { command: 'node --test' });
    equal(r.status, 200, JSON.stringify(r.value));
    const { status, comparison } = r.value.changes.proof;
    deepEqual([status, comparison.verdict, comparison.with, comparison.without], ['proven', 'proven', 'passed', 'failed']);
    match(comparison.output, /-1 == 5/);
    match(fs.readFileSync(path.join(cwd, 'calc.mjs'), 'utf8'), /a \+ b/, 'the folder keeps the fix');
    equal((await proofs(api, id))[0].status, 'proven', 'it is kept');

    // A change by someone else: this reply's own change can't be told apart any more.
    fs.appendFileSync(path.join(cwd, 'calc.mjs'), '// mine\n');
    const later = await api.call(url, 'POST', { command: 'node --test' });
    equal(later.status, 400);
    match(JSON.stringify(later.value), /changed after this reply/);
    equal((await api.call('/api/chats/' + id)).value.busy, false);
  },

  async 'Proof: a test that passes either way proves nothing'({ api, ws }) {
    const id = await api.chat({ cwd: calcProject(ws, 'proof-same'), permission_mode: 'bypass' });
    await api.turn(id, steps([...FIX, calcTest(0, 0, 0), RUN], 'Done.'));
    const [c] = await changes(api, id);
    const r = await api.call(`/api/chats/${id}/proof/${c.id}`, 'POST', { command: 'node --test' });
    deepEqual([r.value.changes.proof.status, r.value.changes.proof.comparison.verdict], ['passed', 'same']);
  },

  async 'Proof: words without evidence are called out'({ api, ws }) {
    const cwd = calcProject(ws, 'proof-words');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    const said = 'All tests pass.';
    const break_ = ['Edit', { file_path: 'calc.mjs', old_string: 'a + b', new_string: 'a + b + 1' }];
    await api.turn(id, steps([...FIX, calcTest(2, 3, 5)], said)); // never ran them
    await api.turn(id, steps([RUN, break_], said)); // changed the code afterwards
    await api.turn(id, steps([calcTest(2, 3, 5), RUN, ['Write', { file_path: 'note.txt', content: 'x' }]], said)); // failed
    await api.turn(id, steps([['Read', { file_path: 'calc.test.mjs' }], calcTest(2, 3, 6), RUN], said)); // made the test agree
    const p = await proofs(api, id);
    deepEqual(p.map((x) => x.status), ['none', 'stale', 'none', 'passed']);
    deepEqual(p.map((x) => x.claims[0]?.why), [
      'no test was run in this reply', 'files were changed after the last test run', 'the last test run failed, and nothing was run after the next change', undefined]);
    equal(p[0].claims[0].said, said);
    deepEqual(p[3].warnings, ['1 existing assertion was changed or removed']);
  },

  async 'Climb: a failed attempt is undone and the next model fixes it'({ api, ws, mock }) {
    const cwd = climbProject(ws, 'climb-up');
    const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
    const text = by(steps([...BAD_FIX, ['Write', { file_path: 'new/junk.mjs', content: '1' }]], 'Fixed. All tests pass.'), steps(FIX, 'Really fixed.'));
    const events = await api.turn(id, text);
    deepEqual(events.filter((e) => /^climb/.test(e.type)).map((e) => e.command || `${e.model} after ${e.attempts.length}`),
      ['mock/m1 after 0', 'npm test', 'mock/m2 after 1', 'npm test']);
    match(calc(cwd), /a \+ b/);
    ok(!fs.existsSync(path.join(cwd, 'new')), 'the first attempt left a file');
    match(mock.systems.get(text), /\(mock\/m1\) already worked on[\s\S]*`npm test` failed:[\s\S]*6 == 5/);

    const { items, meta } = (await api.call('/api/chats/' + id)).value;
    equal(meta.model, 'climb');
    deepEqual(items.map((i) => i.role), ['user', 'assistant'], 'only the attempt that was kept');
    const { attempts, saved } = items[1].climb;
    deepEqual(attempts.map((a) => [a.model, a.ended, a.why]), [['mock/m1', 'failed', 'npm test'], ['mock/m2', 'passed', undefined]]);
    deepEqual(attempts.map((a) => Math.round(a.cost * 1e6)), [80, 600]); // 4 calls and 3
    equal(saved, undefined);
    const [c] = items[1].changes;
    deepEqual([c.files.map((f) => f.path), c.proof.status], [['calc.mjs'], 'passed']);
    await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false });
    match(calc(cwd), /a - b/);

    // The next message starts at the bottom again, without the note.
    await api.turn(id, 'hello');
    ok(!mock.systems.get('hello').includes('already worked on'));
    deepEqual((await climbs(api, id)).at(-1).attempts.map((a) => [a.model, a.ended]), [['mock/m1', 'answered']]);
  },

  async 'Climb: what another chat did during a failed attempt stays'({ api, ws, mock }) {
    const cwd = climbProject(ws, 'climb-two');
    const a = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
    const b = await api.chat({ cwd, permission_mode: 'bypass' });
    const bad = [...BAD_FIX, ['Write', { file_path: 'notes.txt', content: 'of a\n' }], ['Bash', { command: put('junk.txt') + '; ' + once('by-b.txt', put('more-junk.txt')) }]];
    const text = by(steps(bad, 'Fixed.'), steps(FIX, 'Really fixed.'));
    const turn = api.turn(a, text);
    await there(path.join(cwd, 'junk.txt'));
    await api.turn(b, steps([['Read', { file_path: 'notes.txt' }], ['Edit', { file_path: 'notes.txt', old_string: 'of a', new_string: 'of a and b' }], ['Write', { file_path: 'by-b.txt', content: 'b' }]], 'Done.'));
    const events = await turn;
    deepEqual((await climbs(api, a))[0].attempts.map((x) => x.ended), ['failed', 'passed']);
    match(calc(cwd), /a \+ b/, 'its own change was undone for the second model');
    deepEqual(fs.readdirSync(cwd).sort(), ['by-b.txt', 'calc.mjs', 'calc.test.mjs', 'notes.txt', 'package.json']);
    equal(fs.readFileSync(path.join(cwd, 'notes.txt'), 'utf8'), 'of a and b\n');
    // The user and the next model hear that something is left.
    const left = /notes\.txt was left as it is: another chat may have changed it since/;
    match(noticed(events).join(), left);
    match(mock.systems.get(text), left);
    const [c] = await changes(api, a);
    deepEqual(c.files.map((f) => f.path).sort(), ['calc.mjs', 'notes.txt']);
  },

  async 'Climb: what a failed attempt put in the planner is taken back'({ api, ws }) {
    const id = await api.chat({ model: 'climb', cwd: climbProject(ws, 'climb-planner'), permission_mode: 'bypass' });
    const plan = ['Planner', { action: 'add', title: 'Climb planner check' }];
    await api.turn(id, by(steps([plan, ...BAD_FIX], 'Fixed.'), steps([plan, ...FIX], 'Fixed.')));
    deepEqual((await climbs(api, id))[0].attempts.map((a) => a.ended), ['failed', 'passed']);
    const { items, trash } = (await api.call('/api/planner')).value;
    equal([...items, ...trash].filter((i) => i.title === plan[1].title).length, 1);
  },

  async 'Climb: good work stays with the cheap model'({ api, ws }) {
    const cwd = climbProject(ws, 'climb-cheap');
    const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
    const events = await api.turn(id, by(steps([['AskUser', { question: 'Really?', options: ['Yes', 'No'] }], ...FIX, RUN], 'Fixed.'), 'not me'));
    match(events.find((e) => e.type === 'tool_result' && e.name === 'AskUser').content, /Nobody answers questions during Climb/);
    ok(!events.some((e) => e.type === 'climb_check'), 'it had run the tests itself');
    const [{ attempts, saved }] = await climbs(api, id);
    deepEqual(attempts.map((a) => [a.model, a.ended]), [['mock/m1', 'passed']]);
    deepEqual([attempts[0].cost, saved].map((n) => Math.round(n * 1e6)), [100, 900]);
  },

  async 'Climb: no model passes, an error, and a chat'({ api, ws }) {
    const cwd = climbProject(ws, 'climb-none');
    const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
    await api.turn(id, by(steps(BAD_FIX, 'Fixed.'), steps(BAD_FIX, 'Fixed.')));
    match(calc(cwd), /a \* b/, 'the last attempt stays');
    equal((await proofs(api, id))[0].status, 'failed');
    const events = await api.turn(id, by('#fail', '#md I can.'));
    ok(!events.some((e) => e.type === 'error'));
    const chat = await api.chat({ model: 'climb', mode: 'chat' });
    ok((await api.turn(chat, by('#fail', '#fail'))).some((e) => e.type === 'error'));
    deepEqual([...await climbs(api, id), ...await climbs(api, chat)].map((c) => c.attempts.map((a) => a.ended).join()),
      ['failed,failed', 'error,answered', 'error,error']);
  },

  async 'Climb: messages that joined a failed attempt are kept'({ api, ws }) {
    const wait = ['Bash', { command: 'node -e "setTimeout(() => {}, 1500)"' }];
    const ask = async (name, second) => {
      const cwd = climbProject(ws, name);
      const id = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
      await api.turn(id, by(steps([...BAD_FIX, wait], 'x'), second), async (e) => {
        if (e.type === 'tool_call' && e.name === 'Bash') await api.call(`/api/chats/${id}/queue`, 'POST', { text: 'and this' });
      });
      const { items, queue } = (await api.call('/api/chats/' + id)).value;
      deepEqual(queue, []);
      return [items.slice(1).map((i) => (i.role === 'user' ? i.text : i.parts.at(-1).text ?? i.parts.at(-1).name)), calc(cwd)];
    };
    const [used, unused] = await Promise.all([ask('climb-queue', steps(FIX, 'x')), ask('climb-queue2', '#md No change.')]);
    // The second model gets it after its first step.
    deepEqual(used[0], ['Read', 'and this', 'echo: and this']);
    match(used[1], /a - b/);
    // The second model called no tools, so the message follows its answer.
    deepEqual(unused[0], ['No change.', 'and this', 'echo: and this']);
    match(unused[1], /a - b/);
  },

  async 'Climb: Stop, a refusal and missing tests do not move up'({ api, ws }) {
    const text = by(steps(FIX, 'Fixed.'), 'not me');
    const slow = climbProject(ws, 'climb-stop', 'node -e "setTimeout(() => {}, 60000)"');
    const a = await api.chat({ model: 'climb', cwd: slow, permission_mode: 'bypass' });
    await api.turn(a, text, async (e) => {
      if (e.type === 'climb_check') { await sleep(500); await api.call(`/api/chats/${a}/stop`, 'POST'); }
    });
    match(calc(slow), /a \+ b/);

    const asks = climbProject(ws, 'climb-ask');
    const b = await api.chat({ model: 'climb', cwd: asks, permission_mode: 'accept-edits' });
    const events = await api.turn(b, text, { answer: 'n' });
    equal(events.filter((e) => e.type === 'permission').length, 1, 'running the tests needs permission');

    const c = await api.chat({ model: 'climb', cwd: calcProject(ws, 'climb-untested'), permission_mode: 'bypass' });
    await api.turn(c, text);
    const d = await api.chat({ model: 'climb', cwd: climbProject(ws, 'climb-broken', 'no-such-program'), permission_mode: 'bypass' });
    await api.turn(d, text);
    const seen = [];
    for (const id of [a, b, c, d]) seen.push(...(await climbs(api, id)).map((x) => x.attempts.map((y) => `${y.ended} ${y.why || ''}`.trim()).join(' + ')));
    deepEqual(seen, ['stopped', 'unchecked `npm test` gave no result', 'unchecked no test command was found in this folder', 'unchecked `npm test` could not start']);
  },

  async 'Climb: its settings are checked'({ api }) {
    const put = async (body) => (await api.call('/api/settings', 'PUT', body)).status;
    deepEqual([await put({ climb: ['mock/m1', 'mock/m1'] }), await put({ climb: ['climb'] }), await put({ climb: ['nope/x'] }), await put({ prices: { 'mock/m1': { input: -1, output: 1 } } })], [400, 400, 400, 400]);
    const { climb } = (await api.call('/api/settings')).value;
    deepEqual(climb.map((m) => [m.model, m.usable, m.price.input, m.known.input]), [['mock/m1', true, 1, 0], ['mock/m2', true, 10, 0]]);
    deepEqual((await api.call('/api/models')).value[0], { id: 'climb', kind: 'climb', label: 'mock/m1 → mock/m2', provider: 'Noesys' });
  },

  async 'Proof: Stop ends the comparison, and prose needs none'({ api, ws }) {
    const id = await api.chat({ cwd: calcProject(ws, 'proof-stop'), permission_mode: 'bypass' });
    await api.turn(id, steps([['Write', { file_path: 'README.md', content: 'x' }]], 'Written.'));
    await api.turn(id, steps(FIX, 'Fixed.'));
    const [prose, fix] = await changes(api, id);
    deepEqual([prose.proof, fix.proof.status], [undefined, 'none']);
    const url = `/api/chats/${id}/proof/${fix.id}`;
    const run = api.call(url, 'POST', { command: 'node -e "setTimeout(() => {}, 60000)"' });
    await sleep(700);
    equal((await api.call(url, 'POST', { command: 'node --test' })).status, 409, 'one at a time');
    await api.call(`/api/chats/${id}/stop`, 'POST');
    equal((await run).status, 409);
    equal((await api.call(url, 'POST', { command: ' ' })).status, 400);
    equal((await api.call(`/api/chats/${id}/proof/t_other`, 'POST', { command: 'x' })).status, 404);
    await api.call(`/api/chats/${id}/changes/${fix.id}`, 'POST', { undo: false });
    equal((await api.call(url, 'POST', { command: 'node --test' })).status, 409, 'reverted');
  },

  // ---- Context size

  async 'A model with a small context is compacted in time'({ api, mock }) {
    const set = (n) => api.call('/api/settings', 'PUT', { context_windows: { 'mock/m2': n } });
    equal((await set(10)).status, 400);
    deepEqual((await set(6000)).value.context_windows, { 'mock/m2': 6000 });
    const tag = 'small context ' + Date.now();
    const long = 'x'.repeat(9000);
    const run = async (model) => {
      const id = await api.chat({ mode: 'chat', model });
      const events = [];
      for (const n of [1, 2, 3]) events.push(...await api.turn(id, `${tag} ${model} ${n} ${long}`));
      const { items, context } = (await api.call('/api/chats/' + id)).value;
      return { compacted: events.some((e) => /compacting/.test(e.text)), notice: items[0].role === 'notice', window: context.window, reply: mock.limits.get(`${tag} ${model} 1 ${long}`) };
    };
    deepEqual(await run('mock/m2'), { compacted: true, notice: true, window: 6000, reply: 1500 });
    deepEqual(await run('mock/m1'), { compacted: false, notice: false, window: 180000, reply: 32000 });
    deepEqual((await set(null)).value.context_windows, {});
  },

  async 'Compact replaces the chat with a summary'({ api }) {
    const id = await api.chat();
    await api.turn(id, 'one');
    equal((await api.call(`/api/chats/${id}/compact`, 'POST')).status, 400, 'nothing to compact yet');
    await api.turn(id, 'two ' + 'x'.repeat(20000));
    const before = (await api.call('/api/chats/' + id)).value.context.used;
    const r = await api.call(`/api/chats/${id}/compact`, 'POST');
    equal(r.status, 200);
    ok(r.value.context.used < before - 4000, `${before} -> ${r.value.context.used}`);
    deepEqual((await api.call('/api/chats/' + id)).value.items.map((i) => i.role), ['notice']);
    await api.turn(id, 'three');
    deepEqual((await api.call('/api/chats/' + id)).value.items.map((i) => i.role), ['notice', 'user', 'assistant']);
  },

  async 'Stopping Compact leaves the chat as it was'({ api }) {
    const id = await api.chat();
    await api.turn(id, 'one');
    await api.turn(id, 'two');
    // The summary request ends with the last message, so this one makes it hang.
    const turn = api.turn(id, '#hang');
    await stopOnceBusy(api, id);
    await turn;
    const before = JSON.stringify((await api.call('/api/chats/' + id)).value.items);
    const compact = api.call(`/api/chats/${id}/compact`, 'POST');
    await stopOnceBusy(api, id);
    equal((await compact).status, 409);
    const v = (await api.call('/api/chats/' + id)).value;
    deepEqual([JSON.stringify(v.items), v.busy], [before, false]);
  },

  // ---- Spending

  async 'Spending: every call is booked once, under the model that answered'({ api, home }) {
    // A first message is followed by a request for a title, by the task model m1.
    const plain = await api.chat({ model: 'mock/m2' });
    equal(errors(await api.turn(plain, 'SECRET question')), '');
    deepEqual(booked(home, plain), [m2, m1]);
    const [line] = ledger(home, plain);
    deepEqual([line.input_tokens, line.output_tokens, line.cache_read_tokens, line.cache_write_tokens], [10, 5, 0, 0]);
    ok(!JSON.stringify(ledger(home, plain)).includes('SECRET'), 'no message text');

    const failover = await api.chat({ model: 'mock/gone' });
    equal(errors(await api.turn(failover, '#by ' + JSON.stringify({ gone: '#fail', m2: 'here' }))), '');
    deepEqual(booked(home, failover), [m2, m1]);
  },

  async 'Spending: sub-agents and summaries are booked'({ api, home }) {
    // Two calls of the chat's model around two of the sub-agent.
    const sub = await api.chat({ model: 'mock/m2', permission_mode: 'bypass' });
    await api.turn(sub, tool('Agent', { description: 'write', prompt: tool('Write', { file_path: 'booked.txt', content: 'x' }) }));
    deepEqual(booked(home, sub), [m2, m1, m1, m2, m1]);
    await api.turn(sub, 'more');
    await api.call(`/api/chats/${sub}/compact`, 'POST');
    deepEqual(booked(home, sub).slice(5), [m2, m1]);
  },

  async 'Spending: the attempts of Climb are booked'({ api, home, ws }) {
    const climb = await api.chat({ model: 'climb', cwd: climbProject(ws, 'climb-booked'), permission_mode: 'bypass' });
    await api.turn(climb, by(steps(BAD_FIX, 'Fixed.'), steps(FIX, 'Fixed.')));
    deepEqual(booked(home, climb), [m1, m1, m1, m2, m2, m2, m1]);
  },

  async 'Spending: broken off calls and many at once are booked'({ api, home }) {
    // Stopped or cut off after it had begun: a call all the same, with unknown cost.
    const stop = await api.chat();
    await api.turn(stop, '#slow 60', async (e) => {
      if (e.type === 'text' && e.text.includes('w2')) await api.call(`/api/chats/${stop}/stop`, 'POST');
    });
    deepEqual(booked(home, stop), ['mock/m1: unknown']);
    const retry = await api.chat();
    await api.turn(retry, '#flaky spending ' + Date.now());
    deepEqual(booked(home, retry), ['mock/m1: unknown', m1, 'mock/m1: unknown', m1], 'the request for a title breaks off once as well');

    const chats = await Promise.all(Array.from({ length: 8 }, () => api.chat({ mode: 'chat' })));
    await Promise.all(chats.map((id) => api.turn(id, 'at once')));
    for (const id of chats) deepEqual(booked(home, id), [m1, m1]);
  },

  async 'Spending: the gateway is counted, and odd requests are refused'({ api, home }) {
    const r = await api.call('/v1/chat/completions', 'POST', { model: 'mock/m2', messages: [{ role: 'user', content: 'hi' }] });
    equal(r.status, 200);
    // Another check uses the gateway at the same time, with m1.
    deepEqual(booked(home, 'api').filter((b) => b.startsWith('mock/m2')), [m2]);
    const v = (await api.call('/api/spending')).value;
    deepEqual([v.months[0], v.priced.includes('mock/m2'), v.models['mock/m2'].calls > 0, v.days[v.today].calls > 0], [v.month, true, true, true]);
    equal((await api.call('/api/spending?month=../../webui')).status, 400);
    equal((await api.call('/api/spending?month=2020-01')).value.total.calls, 0);
    for (const dollars of [0, -1]) equal((await api.call('/api/spending/limit', 'PUT', { dollars })).status, 400);
    equal((await api.call('/api/spending/limit')).value, null);
  },

  async 'PDF and Word files become text, or a clear error'({ base }) {
    deepEqual(await textOf(base, pdf([page('Hello PDF')])), [200, 'Hello PDF', null]);
    deepEqual(await textOf(base, docx('Plan', 'Hello &amp; Word')), [200, '# Plan\n\nHello & Word', null]);
    const [status, text, note] = await textOf(base, pdf([page('One'), '']));
    deepEqual([status, text], [200, '--- Page 1 ---\nOne']);
    match(note, /1 of 2 pages have no text/);
    for (const [file, message] of [
      [pdf(['']), /no text in this PDF.*scan/], [lockedPdf(), /password/], [pdf([page('x')]).subarray(0, 60), /damaged/],
      [docx('x').subarray(0, 90), /damaged/], [Buffer.from('d0cf11e0a1b11ae1', 'hex'), /save it as \.docx/], ['hello', /not a PDF or Word/],
    ]) {
      const [status, text] = await textOf(base, file);
      equal(status, 422);
      match(text, message);
    }
    const [large, why] = await textOf(base, Buffer.alloc(20 * 1024 * 1024 + 1));
    equal(large, 413);
    match(why, /larger than 20 MB/);
  },

  async 'The agent reads PDF and Word files'({ api, ws }) {
    fs.writeFileSync(path.join(ws, 'report.pdf'), pdf([page('Numbers are up')]));
    fs.writeFileSync(path.join(ws, 'plan.docx'), docx('Plan', 'Step one'));
    const id = await api.chat();
    match(result(await api.turn(id, tool('Read', { file_path: 'report.pdf' }))), /^ +1\tNumbers are up\n/);
    match(result(await api.turn(id, tool('Read', { file_path: 'plan.docx' }))), /^ +1\t# Plan\n +2\t\n +3\tStep one\n/);
  },

  async 'Other websites cannot use the API'({ base }) {
    for (const url of ['/api/chats', '/api/restore', '/api/extract-text']) {
      const r = await fetch(base + url, { method: 'POST', headers: { 'content-type': 'text/plain', origin: 'https://evil.example', 'sec-fetch-site': 'cross-site' }, body: '{}' });
      equal(r.status, 403, url);
    }
  },

  async 'The changes of a chat are added up, without what was reverted'({ api, ws }) {
    const cwd = path.join(ws, 'sums');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'old.txt'), 'one\ntwo\nthree\n');
    const id = await api.chat({ cwd, permission_mode: 'bypass' });
    const diff = async () => (await api.call(`/api/chats/${id}/diff`)).value.files.map((f) => [f.path, f.kind, f.added, f.removed, f.exists]);
    deepEqual(await diff(), []);
    const edit = (a, b) => ['Edit', { file_path: 'old.txt', old_string: a, new_string: b }];
    await api.turn(id, steps([['Read', { file_path: 'old.txt' }], edit('two', '2'), ['Write', { file_path: 'new.txt', content: 'a\nb\n' }]], 'Done.'));
    await api.turn(id, steps([edit('2', 'two'), edit('three', '3')], 'Done.'));
    deepEqual(await diff(), [['old.txt', 'edited', 1, 1, true], ['new.txt', 'created', 2, 0, true]], 'a change that was taken back does not count');
    const last = (await changes(api, id)).at(-1);
    equal((await api.call(`/api/chats/${id}/changes/${last.id}`, 'POST', { undo: false })).status, 200);
    deepEqual((await diff())[0], ['old.txt', 'edited', 1, 1, true]);
    match((await api.call(`/api/chats/${id}/diff`)).value.files[0].diff, /-two\n\+2/);
    fs.rmSync(path.join(cwd, 'new.txt'));
    equal((await diff())[1][4], false);
    equal((await api.call('/api/chats/c_missing/diff')).status, 404);
  },

  async 'The instructions of a folder are saved, and the agent gets them'({ api, ws, mock }) {
    const cwd = path.join(ws, 'told');
    fs.mkdirSync(cwd);
    const url = '/api/instructions?path=' + encodeURIComponent(cwd), file = path.join(cwd, 'NOESYS.md');
    const save = (text, was) => api.call('/api/instructions', 'PUT', { path: cwd, text, was });
    deepEqual([(await api.call(url)).value.text, (await save('  ', null)).status, fs.existsSync(file)], [null, 200, false], 'nothing to save makes no file');
    equal((await save('Always say moin.', null)).status, 200);
    equal(fs.readFileSync(file, 'utf8'), 'Always say moin.');
    equal((await save('Other', null)).status, 409, 'a file that came up meanwhile is not overwritten');
    ok((await api.call('/api/workspace?path=' + encodeURIComponent(cwd))).value.instructions.some((p) => p.endsWith('NOESYS.md')));
    const id = await api.chat({ cwd });
    await api.turn(id, 'told what');
    match(mock.systems.get('told what'), /Always say moin\./);
    // A file under another name is edited where it is, also one from when the app was called Lumen.
    fs.renameSync(file, path.join(cwd, 'AGENTS.md'));
    equal((await save('New', 'Always say moin.')).status, 200);
    deepEqual([fs.readFileSync(path.join(cwd, 'AGENTS.md'), 'utf8'), fs.existsSync(file)], ['New', false]);
    fs.writeFileSync(path.join(cwd, 'LUMEN.md'), 'Old');
    equal((await save('Newer', 'Old')).status, 200);
    deepEqual([fs.readFileSync(path.join(cwd, 'LUMEN.md'), 'utf8'), fs.existsSync(file)], ['Newer', false]);
    equal((await api.call('/api/instructions?path=' + encodeURIComponent(path.join(cwd, 'nowhere')))).status, 400);
  },

  async 'Instructions keep the line ends of Windows'({ api, ws }) {
    const cwd = path.join(ws, 'crlf'), file = path.join(cwd, 'AGENTS.md');
    fs.mkdirSync(cwd);
    fs.writeFileSync(file, 'one\r\ntwo\r\n');
    const was = (await api.call('/api/instructions?path=' + encodeURIComponent(cwd))).value.text;
    // A text box makes them plain ones.
    equal((await api.call('/api/instructions', 'PUT', { path: cwd, text: 'one\n2\n', was })).status, 200);
    equal(fs.readFileSync(file, 'utf8'), 'one\r\n2\r\n');
  },

  async 'Knowledge files whose names differ only in case are one file'({ api }) {
    const { id } = (await api.call('/api/projects', 'POST', { name: 'Case' })).value;
    const add = async (name, text) => (await api.call(`/api/projects/${id}/files`, 'POST', { name, text })).value.project.files.map((f) => `${f.name} ${f.chars}`);
    deepEqual(await add('README.md', 'first'), ['README.md 5']);
    deepEqual(await add('readme.md', 'second'), ['README.md 6']);
    equal((await api.call(`/api/projects/${id}/files/README.md`)).value, 'second');
  },

  // One check, because they all change the same settings.
  async 'Web search: settings, approval, sub-agents, errors, Stop, backup'({ api, base, home, root, mock }) {
    const put = (body) => api.call('/api/web-search', 'PUT', body);
    const id = await api.chat();
    const find = (query, answer = { answer: 'y' }) => api.turn(id, tool('WebSearch', { query }), answer);
    const last = () => mock.searches.at(-1);
    match(result(await find('too early')), /not available/);

    // Nothing is turned on without a key; wrong values are refused.
    const refused = await put({ provider: 'brave', enabled: true });
    deepEqual([refused.status, /needs an API key.*BRAVE_API_KEY/.test(refused.value.error.message)], [400, true]);
    equal((await put({ provider: 'brave', results: 0 })).status, 400);
    equal((await put({ provider: 'brave', api_key_env: 'BSA-key' })).status, 400);
    equal((await put({ provider: 'searxng', base_url: 'example.com' })).status, 400);

    equal((await put({ provider: 'brave', enabled: true, results: 2, api_key: ' brave-SECRET ', base_url: mock.url })).status, 200);
    const shown = await api.call('/api/web-search');
    deepEqual([shown.value.enabled, shown.value.missing, shown.value.services.brave.key_saved, JSON.stringify(shown.value).includes('SECRET')], [true, null, true, false]);

    // It asks, and shows the whole query.
    const denied = await find('secret plan', { answer: 'n' });
    const request = denied.find((e) => e.type === 'permission');
    deepEqual([request.summary, request.detail, mock.searches.some((s) => s.query === 'secret plan')], ['WebSearch(secret plan)', 'secret plan', false]);
    const found = result(await find('first query'));
    match(found, /1\. One by brave\nhttps:\/\/example\.test\/One\nAbout first query/);
    ok(found.includes('2. Two') && !found.includes('Three'), found);
    deepEqual([last().service, last().key], ['brave', 'brave-SECRET']);

    const sub = await api.turn(id, tool('Agent', { description: 'look', prompt: tool('WebSearch', { query: 'from below' }) }), { answer: 'y' });
    ok(asked(sub));
    match(result(sub), /One by brave/);

    // Another service never gets the first one's key.
    const test = async (body) => (await api.call('/api/web-search/test', 'POST', body)).value;
    const before = mock.searches.length;
    match((await test({ provider: 'tavily', base_url: mock.url })).error, /Tavily needs an API key/);
    equal(mock.searches.length, before);
    match((await test({ provider: 'tavily', base_url: mock.url, api_key: 'bad' })).error, /refused the key \(HTTP 401\)/);
    match((await test({ provider: 'searxng', base_url: 'http://127.0.0.1:1' })).error, /can't be reached/);
    const works = await test({ provider: 'tavily', base_url: mock.url, api_key: 'good' });
    deepEqual([works.ok, works.results, last().key], [true, ['One by tavily', 'Two by tavily'], 'good']);
    equal((await api.call('/api/web-search')).value.provider, 'brave', 'a test saves nothing');

    match(result(await find('#searchlimit')), /too many searches/);
    // Stop ends the search itself too.
    const turn = find('#searchhang').then(() => true);
    for (let i = 0; i < 50 && last().query !== '#searchhang'; i++) await sleep(100);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    ok(await Promise.race([turn, sleep(5000)]), 'still running 5 s after Stop');
    for (let i = 0; i < 30 && !last().left; i++) await sleep(100);
    ok(last().left, 'the search goes on');

    const backup = async (query) => unzipped(root, 'search.zip', await (await fetch(base + '/api/backup' + query)).arrayBuffer());
    deepEqual([(await backup('')).includes('brave-SECRET'), (await backup('?secrets=1')).includes('brave-SECRET')], [false, true]);

    equal((await put({ provider: 'searxng', enabled: true, base_url: mock.url + '/search' })).status, 200);
    match(result(await find('own server')), /One by searxng/);
    // Removing a key leaves the chosen service alone.
    const removed = (await put({ provider: 'brave', remove_key: true })).value;
    deepEqual([removed.provider, removed.services.brave.key_set, fs.readFileSync(path.join(home, 'webui.toml'), 'utf8').includes('SECRET')], ['searxng', false, false]);
    await put({ provider: 'searxng', enabled: false });
    match(result(await find('too late')), /not available/);
  },

  async 'Web search works in the terminal'({ exe, env, root, mock }) {
    const home = path.join(root, 'terminal'), ws = path.join(root, 'terminal-ws');
    for (const d of [home, ws]) fs.mkdirSync(d);
    fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\n[providers.mock]\nkind = "openai"\nbase_url = "${mock.url}"\n[search]\nenabled = true\nprovider = "tavily"\n[search.tavily]\napi_key_env = "TERMINAL_SEARCH"\nbase_url = "${mock.url}"\n`);
    const proc = spawn(exe, [], { cwd: ws, env: { ...env, NOESYS_HOME: home, TERMINAL_SEARCH: 'from-env' }, windowsHide: true });
    let out = '';
    for (const s of [proc.stdout, proc.stderr]) s.on('data', (d) => { out += d; });
    const gone = new Promise((r) => proc.once('exit', r));
    try {
      const see = async (text) => { for (let i = 0; i < 100 && !out.includes(text); i++) await sleep(100); ok(out.includes(text), out); };
      proc.stdin.write(tool('WebSearch', { query: 'typed query' }) + '\n');
      await see('[y]es');
      match(out, /Permission needed.*WebSearch\(typed query\)/);
      ok(!mock.searches.some((s) => s.query === 'typed query'), 'it searched before the answer');
      proc.stdin.write('y\n');
      await see('TOOLSAID');
      match(out, /One by tavily/);
      equal(mock.searches.find((s) => s.query === 'typed query').key, 'from-env');
      proc.stdin.write('/exit\n');
      ok(await Promise.race([gone.then(() => true), sleep(5000)]), 'it did not exit');
    } finally {
      proc.kill();
    }
  },

  async 'A mistyped model is refused and the saved default stays'({ exe, env, root, mock }) {
    const home = path.join(root, 'models'), ws = path.join(root, 'models-ws');
    for (const d of [home, path.join(ws, '.noesys')]) fs.mkdirSync(d, { recursive: true });
    fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\n[providers.mock]\nkind = "openai"\nbase_url = "${mock.url}"\nmodels = ["m1"]\n[providers.anthropic]\nenabled = false\n[providers.openai]\nenabled = false\n[providers.openrouter]\nenabled = false\n`);
    const run = (...args) => new Promise((resolve) => {
      const proc = spawn(exe, args, { cwd: ws, env: { ...env, NOESYS_HOME: home }, windowsHide: true });
      let out = '', err = '';
      proc.stdout.on('data', (d) => { out += d; });
      proc.stderr.on('data', (d) => { err += d; });
      proc.stdin.end();
      const timer = setTimeout(() => proc.kill(), 15000);
      proc.on('close', (code) => { clearTimeout(timer); resolve({ code, out, err }); });
    });
    const typo = await run('-m', 'mokc/m1', '-p', 'hello');
    equal(typo.code, 1, typo.out + typo.err);
    match(typo.err, /unknown provider `mokc`/, typo.out);
    // A project's model that isn't there is stood in for, but not saved as the user's default.
    fs.writeFileSync(path.join(ws, '.noesys', 'config.toml'), 'model = "nothere/x"\n');
    equal((await run('-p', 'hello')).code, 0);
    ok(!fs.existsSync(path.join(home, 'webui.toml')), 'the saved settings were changed');
  },

  async 'Redirected output of -p is the answer alone'({ exe, env, root, mock }) {
    const home = path.join(root, 'print'), ws = path.join(root, 'print-ws');
    for (const d of [home, ws]) fs.mkdirSync(d);
    fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\n[providers.mock]\nkind = "openai"\nbase_url = "${mock.url}"\n`);
    const proc = spawn(exe, ['-p', tool('LS', { path: '.' })], { cwd: ws, env: { ...env, NOESYS_HOME: home }, windowsHide: true });
    let out = '';
    proc.stdout.on('data', (d) => { out += d; });
    proc.stderr.resume();
    proc.stdin.end();
    const timer = setTimeout(() => proc.kill(), 15000);
    await new Promise((r) => proc.on('close', r));
    clearTimeout(timer);
    ok(out.startsWith('TOOLSAID'), JSON.stringify(out));
    ok(!out.includes('\x1b'), JSON.stringify(out));
  },

  async '/clear in the terminal forgets "Always allow"'({ exe, env, root, mock }) {
    const home = path.join(root, 'clear'), ws = path.join(root, 'clear-ws');
    for (const d of [home, ws]) fs.mkdirSync(d);
    fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\n[providers.mock]\nkind = "openai"\nbase_url = "${mock.url}"\n`);
    const proc = spawn(exe, [], { cwd: ws, env: { ...env, NOESYS_HOME: home }, windowsHide: true });
    let out = '';
    for (const s of [proc.stdout, proc.stderr]) s.on('data', (d) => { out += d; });
    try {
      const see = async (text, n) => { for (let i = 0; i < 100 && out.split(text).length <= n; i++) await sleep(100); ok(out.split(text).length > n, out); };
      const ask = tool('Bash', { command: 'echo cleared' }) + '\n';
      proc.stdin.write(ask);
      await see('[y]es', 1);
      proc.stdin.write('a\n');
      await see('TOOLSAID', 1);
      proc.stdin.write('/clear\n');
      await see('conversation cleared', 1);
      proc.stdin.write(ask);
      await see('[y]es', 2);
      proc.stdin.write('n\n');
    } finally {
      proc.kill();
    }
  },

  async 'The gateway stops the provider when its client leaves'({ base, mock }) {
    const prompt = '#slow 50 gateway ' + Date.now();
    const abort = new AbortController();
    const r = await fetch(base + '/v1/chat/completions', { method: 'POST', signal: abort.signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: 'mock/m1', stream: true, messages: [{ role: 'user', content: prompt }] }) });
    // The first chunk comes before the provider is asked: wait for its first word.
    const reader = r.body.getReader();
    for (let got = ''; !got.includes('w0');) got += new TextDecoder().decode((await reader.read()).value);
    abort.abort();
    for (let i = 0; i < 30 && !mock.cancelled.has(prompt); i++) await sleep(100);
    ok(mock.cancelled.has(prompt), 'the provider is still generating');
  },

  async 'Only a Noesys opened as an app can be ended from its page'({ api }) {
    equal((await api.call('/api/info')).value.can_quit, false);
    equal((await api.call('/api/quit', 'POST')).status, 403);
    equal((await api.call('/api/info')).status, 200);
  },
};

// On Windows `noesys app` opens a window. Elsewhere a browser shows it, so it can be tested.
if (process.platform !== 'win32') {
  serverChecks['Opened from the menu: the settings of the shell, Quit, errors'] = async ({ exe, env, home, root }) => {
    const dir = path.join(root, 'app'), user = path.join(dir, 'user'), data = path.join(dir, 'data'), bin = path.join(dir, 'bin');
    const opened = path.join(dir, 'opened.txt'), pidFile = path.join(user, 'pid.txt');
    for (const d of [user, data, bin]) fs.mkdirSync(d, { recursive: true });
    fs.copyFileSync(path.join(home, 'config.toml'), path.join(data, 'config.toml'));
    fs.writeFileSync(path.join(user, '.profile'), 'export PATH="$HOME/tools:$PATH" FROM_PROFILE=yes\n');
    const program = path.join(bin, 'noesys');
    fs.copyFileSync(exe, program);
    fs.writeFileSync(path.join(bin, 'xdg-open'), `#!/bin/sh\necho "$1" >> '${opened}'\n`, { mode: 0o755 });
    const start = () => {
      const proc = spawn(program, ['app'], { cwd: user, stdio: 'ignore', env: { ...env, HOME: user, SHELL: '/bin/sh', NOESYS_HOME: data, PATH: `${bin}:${process.env.PATH}` } });
      return { proc, ended: new Promise((r) => proc.once('exit', r)) };
    };
    const soon = async (what, f) => { for (let i = 0; i < 100; i++) { const v = f(); if (v) return v; await sleep(100); } throw new Error('waited too long for ' + what); };
    /// What was opened as number n, in the browser or in the text editor.
    const open = (n) => soon('something to open', () => fs.existsSync(opened) && fs.readFileSync(opened, 'utf8').split('\n').slice(0, -1)[n - 1]);

    const app = start();
    try {
      const url = await open(1);
      match(url, /^http:\/\/127\.0\.0\.1:\d+\/$/);
      const api = client(url.slice(0, -1), user);
      equal((await api.call('/api/info')).value.can_quit, true);
      const id = await api.chat({ permission_mode: 'bypass' });
      const said = result(await api.turn(id, tool('Bash', { command: 'echo "$FROM_PROFILE $PATH"' })));
      ok(said.startsWith(`yes ${user}/tools:`), said);

      equal(await start().ended, 0, 'a second one ends');
      equal(await open(2), url, 'and shows the first');

      // An update puts another file in the program's place while it runs.
      fs.rmSync(program);
      fs.copyFileSync(exe, program);
      fs.writeFileSync(path.join(user, 'doc.pdf'), pdf([page('Still readable')]));
      match(result(await api.turn(id, tool('Read', { file_path: 'doc.pdf' }))), /Still readable/);

      // Quit ends a reply that is running, with its command, and saves it.
      const turn = api.turn(id, tool('Bash', { command: 'echo $$ > pid.txt; sleep 40; true' })).catch(() => {});
      const pid = Number(await soon('the command', () => fs.existsSync(pidFile) && fs.readFileSync(pidFile, 'utf8').trim()));
      equal((await api.call('/api/quit', 'POST')).status, 200);
      equal(await Promise.race([app.ended, sleep(5000)]), 0);
      assert.throws(() => process.kill(pid, 0), 'its command is still running');
      await turn;
      match(fs.readFileSync(path.join(data, 'webui', 'chats', id + '.json'), 'utf8'), /sleep 40/);
    } finally {
      app.proc.kill('SIGKILL');
    }

    fs.writeFileSync(path.join(data, 'config.toml'), 'model = ');
    equal(await start().ended, 1);
    match(fs.readFileSync(await open(3), 'utf8'), /config\.toml/);
  };
}

/// Put `text` in a file of the test home while `check` runs.
async function damaged(home, name, text, check) {
  const file = path.join(home, name);
  const old = fs.existsSync(file) ? fs.readFileSync(file) : null;
  fs.writeFileSync(file, text);
  try {
    await check(() => fs.readFileSync(file, 'utf8'));
  } finally {
    if (old) fs.writeFileSync(file, old);
    else fs.rmSync(file, { force: true });
  }
}

/// These damage the server's own files, stop every chat or keep the server busy, so they run one after another at the end.
export const damageChecks = {
  // Here because the setting changes the prompt of every chat.
  async 'Planner: the model reads and changes it, as far as the user allows'({ api, base, mock, root }) {
    const day = (n) => new Date(Date.now() + n * 864e5).toLocaleDateString('sv');
    const id = await api.chat(); // asks first, but not for the planner
    const plan = async (input) => { const e = await api.turn(id, tool('Planner', input)); ok(!asked(e)); return result(e); };
    const found = async () => (await api.call('/api/planner')).value;
    const added = await plan({ action: 'add', kind: 'event', title: 'Dentist', when: day(1) + 'T10:00', end: day(1) + 'T10:45' });
    match(added, /^Added: event \[p\d+\] Dentist/);
    const pid = /p\d+/.exec(added)[0];
    match(await plan({ action: 'list', from: day(1), to: day(1) }), /Now: [\s\S]*Dentist .*10:00-10:45/);
    await plan({ action: 'update', id: pid, when: day(3) + 'T15:00' });
    const dentist = (await found()).items.find((i) => i.id === pid);
    deepEqual([dentist.end, dentist.source], [day(3) + 'T15:45', 'noesys']);
    await plan({ action: 'delete', id: pid });
    ok((await found()).trash.some((i) => i.id === pid));

    // By hand, and in a backup.
    equal((await api.call('/api/planner/items/' + pid + '/restore', 'POST')).status, 200);
    equal((await api.call('/api/planner/items', 'POST', { title: 'x', when: 'soon' })).status, 400);
    const mine = (await api.call('/api/planner/items', 'POST', { title: 'Backed up task' })).value.id;
    match(String(unzipped(root, 'planner.zip', await (await fetch(base + '/api/backup')).arrayBuffer())), /Backed up task/);
    equal((await api.call(`/api/planner/items/${mine}?forever=true`, 'DELETE')).status, 400, 'only from the trash');
    await api.call('/api/planner/items/' + mine, 'DELETE');
    await api.call(`/api/planner/items/${mine}?forever=true`, 'DELETE');
    const all = await found();
    ok(![...all.items, ...all.trash].some((i) => i.id === mine));

    // Chat mode has it too. A chat that is open notices the setting.
    const chat = await api.chat({ mode: 'chat' });
    match(result(await api.turn(chat, tool('Planner', { action: 'get', id: pid }))), /Dentist/);
    try {
      await api.call('/api/planner/settings', 'PUT', { access: 'read' });
      match(await plan({ action: 'delete', id: pid }), /only lets you read/);
      match(await plan({ action: 'list' }), /Dentist/);
      await api.call('/api/planner/settings', 'PUT', { access: 'off' });
      match(await plan({ action: 'list' }), /not available/);
      await api.turn(id, 'planner off 1');
      ok(!mock.systems.get('planner off 1').includes('# Planner'));
    } finally {
      await api.call('/api/planner/settings', 'PUT', { access: 'write' });
    }
    await api.turn(id, 'planner on 1');
    match(mock.systems.get('planner on 1'), /# Planner\n/);
  },

  async 'Planner: tags, subtasks, comments and projects'({ api }) {
    const p = (await api.call('/api/projects', 'POST', { name: 'Balcony' })).value;
    const id = await api.chat();
    const plan = async (input) => result(await api.turn(id, tool('Planner', input)));
    const found = async (pid) => (await api.call('/api/planner')).value.items.find((i) => i.id === pid);
    const added = await plan({ action: 'add', title: 'Grow herbs', project: 'balcony', start: '2030-03-01', when: '2030-03-09', tags: ['a/b c'], add_subtasks: ['Buy pots'], comment: 'Sunny side' });
    match(added, /starts Fri 2030-03-01 · due Sat 2030-03-09 · to do · project "Balcony" · 0\/1 subtasks done · #a\/b c/);
    const pid = /p\d+/.exec(added)[0];
    match(await plan({ action: 'update', id: pid, project: 'Kitchen' }), /no project "Kitchen"[\s\S]*"Balcony"/);
    const item = await found(pid);
    deepEqual([item.project, item.comments[0].source], [p.id, 'noesys']);
    const patch = async (body) => (await api.call('/api/planner/items/' + pid, 'PATCH', body)).value;
    ok((await patch({ set_subtasks: [{ id: item.subtasks[0].id, done: true }] })).subtasks[0].done);
    equal((await patch({ delete_comments: [item.comments[0].id], comment: 'Mine' })).comments.map((c) => c.source + c.text).join(), 'userMine');

    const url = '/api/planner/tags/' + encodeURIComponent('a/b c');
    equal((await api.call(url, 'PATCH', { color: 'javascript' })).status, 400);
    const v = (await api.call(url, 'PATCH', { name: 'Herbs', color: 'green' })).value;
    deepEqual([v.tags.find((t) => t.name === 'Herbs').color, v.items.find((i) => i.id === pid).tags], ['green', ['Herbs']]);
    equal((await api.call('/api/planner/tags/Herbs', 'DELETE')).value.tags.some((t) => t.name === 'Herbs'), false);

    await api.call('/api/projects/' + p.id, 'DELETE');
    const binned = (await api.call('/api/projects-trash')).value.find((t) => t.project === p.id || t.id.startsWith(p.id));
    await api.call('/api/projects-trash/' + binned.id, 'DELETE');
    deepEqual([(await found(pid)).project, (await found(pid)).tags], ['', []], 'the task stays, without its project');
  },

  async 'Planner: reminders come once, from one Noesys, also over a restart'({ exe, env, home, ws, root }) {
    const own = path.join(root, 'reminders-home'), to = path.join(own, 'shown.txt');
    fs.mkdirSync(path.join(own, 'planner'), { recursive: true });
    fs.copyFileSync(path.join(home, 'config.toml'), path.join(own, 'config.toml'));
    const local = (ms) => { const d = new Date(Date.now() + ms); return new Date(d - d.getTimezoneOffset() * 6e4).toISOString().slice(0, 16); };
    const soon = local(6 * 6e4), item = (id, title, o) => ({ id, kind: 'task', title, created: 1, updated: 1, source: 'user', ...o });
    fs.writeFileSync(path.join(own, 'planner', 'planner.json'), JSON.stringify({ last_id: 9, reminders: { on: true, at: '00:00', before: 10 }, items: [
      item('p1', 'Rapat <b> & kopi', { kind: 'event', when: soon }), item('p2', 'Later', { when: local(9e6) }), item('p3', 'Old', { when: '2020-01-01' })] }));
    const shown = () => (fs.existsSync(to) ? fs.readFileSync(to, 'utf8').trim().split('\n').map((l) => JSON.parse(l)) : []);
    const run = await Promise.all([1, 2].map(() => anotherNoesys({ exe, env: { ...env, NOESYS_REMINDERS_TO: to }, home: own, ws })));
    let both = await Promise.all(run.map((start) => start()));
    try {
      for (let i = 0; i < 50 && shown().length < 2; i++) await sleep(100);
      await sleep(500);
      const [event, day] = shown();
      equal(shown().length, 2);
      ok(event.title === 'Rapat <b> & kopi' && event.id === 'p1' && /^Starts in [56] minutes, at /.test(event.body), JSON.stringify(event));
      deepEqual(day, { title: '1 overdue task', body: 'Old', id: 'p3' });
      const call = both[0].other.call;
      equal((await call('/api/planner/settings', 'PUT', { reminders: { on: true, at: '25:00', before: 5 } })).status, 400);
      deepEqual((await call('/api/planner/settings', 'PUT', { reminders: { on: true, at: '08:30', before: 5 } })).value, { access: 'write', reminders: { on: true, at: '08:30', before: 5 } });
      equal((await call('/api/planner/reminders/test', 'POST')).status, 200);
      equal(shown().length, 3);
      await Promise.all(both.map((b) => b.stop()));
      both = [await run[0]()];
      await sleep(1000);
      equal(shown().length, 3);
    } finally {
      await Promise.all(both.map((b) => b.stop()));
    }
  },

  async 'Code chats belong to the project of their folder, also those from before'({ exe, env, home, ws, root }) {
    const own = path.join(root, 'folders-home'), [a, b, c] = ['proj-a', 'proj-b', 'x/proj-a'].map((n) => path.join(root, 'folders', n));
    for (const d of [own, a, b, c]) fs.mkdirSync(d, { recursive: true });
    fs.copyFileSync(path.join(home, 'config.toml'), path.join(own, 'config.toml'));
    const start = await anotherNoesys({ exe, env, home: own, ws });
    let { other, stop } = await start();
    const call = async (...x) => { const r = await other.call(...x); equal(r.status, 200, JSON.stringify(r.value)); return r.value; };
    const make = (body) => call('/api/chats', 'POST', { model: 'mock/m1', mode: 'agent', ...body });
    const edit = (x, body) => call('/api/chats/' + x.id, 'PATCH', body);
    try {
      const mine = await call('/api/projects', 'POST', { name: 'Mine', cwd: b }), loose = await call('/api/projects', 'POST', { name: 'Loose' });
      const [one, two, set, far, talk, kept] = [await make({ cwd: a }), await make({ cwd: a + path.sep }), await make({ cwd: b }), await make({ cwd: c }), await make({ cwd: a, mode: 'chat' }), await make({ cwd: a, project: loose.id })];
      ok(one.project && one.project === two.project, 'one folder, one project');
      deepEqual([set.project, kept.project, talk.project], [mine.id, loose.id, undefined], 'what the user set up counts');
      deepEqual((await call('/api/projects')).map((p) => p.name).sort(), ['Loose', 'Mine', 'proj-a', 'proj-a (x)']);
      deepEqual([(await edit(two, { cwd: b })).project, (await edit(kept, { cwd: b })).project, (await edit(talk, { mode: 'agent' })).project], [mine.id, loose.id, one.project]);
      // A session stays with the others when it works elsewhere.
      await call(`/api/projects/${one.project}/sessions`, 'POST', { chat: one.id });
      equal((await edit(one, { cwd: b })).project, one.project);
      // A project from the archive comes back with its folder.
      await call('/api/projects/' + far.project, 'PATCH', { archived: true });
      equal((await make({ cwd: c })).project, far.project);
      ok((await call('/api/projects')).some((p) => p.id === far.project));
      // From before: no project in the file.
      await stop();
      const file = path.join(own, 'webui/chats', set.id + '.json'), was = JSON.parse(fs.readFileSync(file, 'utf8'));
      const talked = path.join(own, 'webui/chats', far.id + '.json');
      fs.writeFileSync(file, JSON.stringify({ ...was, project: undefined, cwd: a }));
      fs.writeFileSync(talked, JSON.stringify({ ...JSON.parse(fs.readFileSync(talked, 'utf8')), project: undefined, mode: 'chat' }));
      ({ other, stop } = await start());
      const now = await call('/api/chats');
      deepEqual([set.id, far.id].map((id) => now.find((x) => x.id === id).project), [one.project, undefined]);
      deepEqual({ ...JSON.parse(fs.readFileSync(file, 'utf8')), project: 0 }, { ...was, cwd: a, project: 0 }, 'nothing else changed');
    } finally {
      await stop();
    }
  },

  async 'A deleted project goes to the trash with its chats, and comes back whole'({ api, home, ws }) {
    const call = async (...x) => { const r = await api.call(...x); equal(r.status, 200, JSON.stringify(r.value)); return r.value; };
    const cwd = path.join(ws, 'to-trash');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'mine.txt'), 'x');
    const id = await api.chat({ cwd, permission_mode: 'bypass' }), { project } = (await call('/api/chats/' + id)).meta;
    await api.turn(id, 'remember the trash');
    await call(`/api/projects/${project}/files`, 'POST', { name: 'note.md', text: 'known' });
    await call(`/api/projects/${project}/sessions`, 'POST', { chat: id });
    const task = await call('/api/planner/items', 'POST', { title: 'In the trash project', project });
    const file = path.join(home, 'webui/chats', id + '.json');
    // A reply that runs is stopped, and what it did so far stays in the chat.
    const running = api.turn(id, tool('Bash', { command: shell('Set-Content began 1; Start-Sleep 60', 'echo 1 > began; sleep 60') }));
    await there(path.join(cwd, 'began'));
    deepEqual(await call('/api/projects/' + project, 'DELETE'), { ok: true, chats: 1 });
    await running;
    await sleep(300);
    deepEqual([fs.existsSync(file), (await api.call('/api/chats/' + id)).status, (await api.call('/api/projects/' + project)).status], [false, 404, 404]);
    ok(!(await call('/api/chats?q=remember')).some((c) => c.id === id) && !(await call('/api/projects')).some((p) => p.id === project));
    const mine = async () => (await call('/api/projects-trash')).filter((t) => t.cwd === cwd);
    const [gone] = await mine();
    deepEqual([gone.name, gone.chats, gone.files], ['to-trash', 1, 1]);
    // Work in the folder goes on in a new project; the old one comes back beside it.
    const next = await api.chat({ cwd });
    ok((await call('/api/chats/' + next)).meta.project !== project);
    await call('/api/projects-trash/' + gone.id, 'POST');
    const back = await call('/api/projects/' + project);
    deepEqual([back.chats.map((c) => c.id), back.project.files.map((f) => f.name), await mine()], [[id], ['note.md'], []]);
    match(JSON.stringify(await call('/api/chats/' + id)), /remember the trash[\s\S]*Start-Sleep 60|remember the trash[\s\S]*sleep 60/);
    ok(JSON.stringify(await call(`/api/projects/${project}/sessions`)).includes(id), 'the sessions are as they were');
    equal((await call('/api/planner')).items.find((i) => i.id === task.id).project, project);
    await api.turn(id, 'and it goes on');
    // For good.
    await call('/api/projects/' + project, 'DELETE');
    const [last] = await mine();
    await call('/api/projects-trash/' + last.id, 'DELETE');
    equal((await api.call('/api/projects-trash/' + last.id, 'POST')).status, 404);
    for (const bad of ['..', '%2e%2e%2fchats', 'x']) equal((await api.call('/api/projects-trash/' + encodeURIComponent(bad), 'DELETE')).status >= 400, true);
    deepEqual([await mine(), fs.existsSync(path.join(cwd, 'mine.txt'))], [[], true]);
    equal((await call('/api/planner')).items.find((i) => i.id === task.id).project, '', 'its tasks stay');
    await call('/api/planner/items/' + task.id, 'DELETE');
  },

  async 'A question of the model waits for the answer, also in full access'({ api }) {
    const q = { question: 'Which colour?', options: [{ label: 'Red', description: 'warm' }, 'Blue'] };
    const ask = async (answer, settings) => {
      const id = await api.chat({ permission_mode: 'bypass', ...settings });
      return api.turn(id, tool('AskUser', q), async (e) => {
        if (e.type !== 'question') return;
        deepEqual([e.question, e.options, e.multiple], ['Which colour?', [{ label: 'Red', description: 'warm' }, { label: 'Blue', description: '' }], false]);
        if (answer) await api.call('/api/approvals/' + e.id, 'POST', answer); else await api.call(`/api/chats/${id}/stop`, 'POST');
      });
    };
    equal(result(await ask({ answer: 'said', feedback: 'Blue' })), 'The user answered: Blue');
    match(result(await ask({ answer: 'n' }, { permission_mode: 'plan' })), /skipped the question/);
    ok((await ask(null)).some((e) => e.type === 'permission_resolved'), 'Stop ends it');
  },

  async 'Planner: everything is there after a restart'({ exe, env, home, ws, root }) {
    const own = path.join(root, 'restart-home');
    fs.mkdirSync(own);
    fs.copyFileSync(path.join(home, 'config.toml'), path.join(own, 'config.toml'));
    const start = await anotherNoesys({ exe, env, home: own, ws });
    let { other, stop } = await start();
    try {
      const call = async (...a) => { const r = await other.call(...a); equal(r.status, 200, JSON.stringify(r.value)); return r.value; };
      const project = await call('/api/projects', 'POST', { name: 'Kebun 🌱' });
      const task = await call('/api/planner/items', 'POST', { title: 'Tanam "cabai" <b>', notes: '# Rencana\n\n- satu', start: '2030-01-02', when: '2030-01-05T09:30', status: 'doing', priority: 'high',
        tags: ['Luar', 'pagi'], project: project.id, add_subtasks: ['Beli pot', 'Isi tanah'], comment: 'Tanya Budi' });
      await call('/api/planner/items/' + task.id, 'PATCH', { set_subtasks: [{ id: task.subtasks[1].id, done: true }], comment: 'Sudah' });
      await call('/api/planner/items', 'POST', { kind: 'event', title: 'Panen', when: '2030-03-01', end: '2030-03-03' });
      const gone = await call('/api/planner/items', 'POST', { title: 'Old' });
      await call('/api/planner/items/' + gone.id, 'DELETE');
      await call('/api/planner/tags/Luar', 'PATCH', { name: 'Outside', color: 'pink' });
      await call('/api/planner/tags', 'POST', { name: 'Unused' });
      await call('/api/planner/settings', 'PUT', { access: 'read' });
      const before = await call('/api/planner');
      deepEqual([before.items.length, before.trash.length, before.tags.length, before.access], [2, 1, 3, 'read']);
      const saved = before.items.find((i) => i.id === task.id);
      deepEqual([saved.tags, saved.subtasks.map((s) => s.done), saved.comments.length, saved.start, saved.when], [['Outside', 'pagi'], [false, true], 2, '2030-01-02', '2030-01-05T09:30']);
      // Ended at once, as when the computer goes off: nothing waits to be saved.
      await stop();
      ({ other, stop } = await start());
      deepEqual(await call('/api/planner'), before);
      equal((await call('/api/projects')).find((p) => p.id === project.id).name, 'Kebun 🌱');
      // And it goes on from there: a new id, and the trash gives back.
      const used = JSON.stringify(before).match(/"id":"[psc]\d+"/g).map((s) => Number(s.match(/\d+/)[0]));
      const next = await call('/api/planner/items', 'POST', { title: 'After' });
      ok(Number(next.id.slice(1)) > Math.max(...used), next.id);
      equal((await call('/api/planner/items/' + gone.id + '/restore', 'POST')).title, 'Old');
    } finally {
      await stop();
    }
  },

  async 'Planner: two copies of Noesys changing it at once lose nothing, also over a restart'({ api, exe, env, home, ws }) {
    const start = await anotherNoesys({ exe, env, home, ws });
    let { other, stop } = await start();
    try {
      const add = (who, name) => who.call('/api/planner/items', 'POST', { title: 'At once ' + name });
      const made = await Promise.all(Array.from({ length: 80 }, (_, n) => add(n % 2 ? api : other, n)));
      deepEqual(made.filter((r) => r.status !== 200).map((r) => r.value), []);
      equal(new Set(made.map((r) => r.value.id)).size, 80);
      await stop();
      ({ other, stop } = await start());
      const kept = (await other.call('/api/planner')).value.items.filter((i) => i.title.startsWith('At once '));
      equal(kept.length, 80);
    } finally {
      await stop();
    }
  },

  async 'Saving does not wipe a damaged planner.json'({ api, home }) {
    await damaged(home, 'planner/planner.json', '{"items":[{"id":"p1","title":"precious"}', async (read) => {
      ok((await api.call('/api/planner/items', 'POST', { title: 'new' })).status >= 400);
      match(read(), /precious/);
      ok((await api.call('/api/planner')).status >= 400);
    });
  },

  // Here because a skill or MCP server that another check adds would change the prompt.
  async 'Claude: each request repeats the one before and caches up to its end'({ api, mock }) {
    await api.call('/api/connections/claude', 'PUT', { kind: 'anthropic', base_url: mock.url.replace(/\/v1$/, ''), models: ['claude-x'] });
    const id = await api.chat({ model: 'claude/claude-x', permission_mode: 'bypass' });
    await api.turn(id, tool('LS', {}));
    const events = await api.turn(id, 'thanks');
    equal(events.at(-1).usage.cache_read_tokens, 21);
    equal(mock.anthropic.length, 3);
    const marked = (o) => JSON.stringify(o).split('cache_control').length - 1;
    const plain = (o) => JSON.stringify(o, (k, v) => (k === 'cache_control' ? undefined : v));
    let last = null;
    for (const r of mock.anthropic) {
      ok(r.messages.at(-1).content.at(-1).cache_control, 'the end of the conversation is marked');
      deepEqual([marked(r.system), marked(r.messages), marked(r.tools)], [1, 1, 0]);
      if (last) {
        sameText(plain(r.tools), plain(last.tools));
        sameText(plain(r.system), plain(last.system));
        sameText(plain(r.messages.slice(0, last.messages.length)), plain(last.messages));
      }
      last = r;
    }
  },

  async 'Two windows do not undo each other\'s settings'({ api }) {
    const before = (await api.call('/api/ui-settings')).value;
    await api.call('/api/ui-settings', 'PUT', { name: 'First window' });
    const r = await api.call('/api/ui-settings', 'PUT', { theme: 'light' });
    deepEqual([r.value.name, r.value.theme], ['First window', 'light']);
    deepEqual((await api.call('/api/ui-settings')).value, r.value);
    await api.call('/api/ui-settings', 'PUT', { name: before.name ?? null, theme: before.theme ?? null });
  },

  async 'Editing and deleting a skill touches the folder that is shown'({ api, home }) {
    const dir = (folder) => path.join(home, 'skills', folder);
    const text = (body) => `---\nname: copied\ndescription: a copy\n---\n\n${body}\n`;
    for (const folder of ['copied', 'copied2']) {
      fs.mkdirSync(dir(folder), { recursive: true });
      fs.writeFileSync(path.join(dir(folder), 'SKILL.md'), text(folder));
    }
    // The later folder is the one listed: it is the one to change.
    equal((await api.call('/api/skills/copied')).value.body, 'copied2');
    equal((await api.call('/api/skills/copied', 'PUT', { description: 'a copy', body: 'edited' })).status, 200);
    equal(fs.readFileSync(path.join(dir('copied'), 'SKILL.md'), 'utf8'), text('copied'));
    equal((await api.call('/api/skills/copied')).value.body, 'edited');
    equal((await api.call('/api/skills/copied', 'DELETE')).status, 200);
    deepEqual(['copied', 'copied2'].map((f) => fs.existsSync(dir(f))), [true, false]);
    await api.call('/api/skills/copied', 'DELETE');
  },

  async 'Spending: at the limit nothing new starts and running work is kept'({ api, ws }) {
    const spent = async () => (await api.call('/api/spending')).value.total.usd;
    // Room for `n` more calls to m1; the next one after those is refused.
    const limit = async (n, stop = true) => api.call('/api/spending/limit', 'PUT', { dollars: (await spent()) + (n - 0.5) * 2e-5, stop });
    try {
      const id = await api.chat({ permission_mode: 'bypass' });
      await limit(1);
      // The first step uses up the limit: its tool still runs, the next step doesn't.
      match(errors(await api.turn(id, steps([['Write', { file_path: 'limit.txt', content: 'x' }]], 'Never said.'))), /monthly spending limit is reached/);
      ok(fs.existsSync(path.join(ws, 'limit.txt')));
      const items = JSON.stringify((await api.call('/api/chats/' + id)).value.items);
      ok(items.includes('limit.txt') && !items.includes('"text":"Never said."'));
      for (const [url, body] of [['send', { text: 'more' }], ['image', { prompt: 'a cat' }]]) {
        const r = await api.call(`/api/chats/${id}/${url}`, 'POST', body);
        deepEqual([r.status, /limit is reached/.test(r.value.error.message)], [402, true], url);
      }
      equal(JSON.stringify((await api.call('/api/chats/' + id)).value.items), items, 'the refused message is not in the chat');

      // Only a warning: it goes on.
      equal((await limit(1, false)).value.over, false);
      equal(errors(await api.turn(id, 'go on')), '');
      const now = (await api.call('/api/spending/limit')).value;
      deepEqual([now.over, now.stop], [true, false]);
      equal(errors(await api.turn(id, 'and on')), '');

      // A message that waits for a reply is new as well.
      const chat = await api.chat({ mode: 'chat' });
      await limit(1);
      await api.turn(chat, '#slow 10', async (e) => {
        if (e.type === 'text' && e.text.includes('w1 ')) equal((await api.call(`/api/chats/${chat}/queue`, 'POST', { text: 'later' })).status, 200);
      });
      deepEqual((await api.call('/api/chats/' + chat)).value.queue.map((q) => [q.text, q.held]), [['later', true]]);

      // Climb can't move up: the work so far stays instead of being undone.
      await limit(3);
      const cwd = climbProject(ws, 'climb-limit');
      const c = await api.chat({ model: 'climb', cwd, permission_mode: 'bypass' });
      const events = await api.turn(c, by(steps(BAD_FIX, 'Fixed.'), steps(FIX, 'Fixed.')));
      ok(events.some((e) => e.type === 'notice' && /limit is reached/.test(e.text)));
      deepEqual((await climbs(api, c))[0].attempts.map((a) => [a.model, a.ended]), [['mock/m1', 'failed']]);
      match(calc(cwd), /a \* b/);
    } finally {
      await api.call('/api/spending/limit', 'PUT', { dollars: null });
    }
    equal(errors(await api.turn(await api.chat(), 'free again')), '');
  },

  async 'Spending: a backup brings it back, and deleting all chats leaves it'({ api, base, home }) {
    const count = async () => (await api.call('/api/spending')).value.total.calls;
    await api.turn(await api.chat(), 'before');
    const before = await count();
    const zip = Buffer.from(await (await fetch(base + '/api/backup')).arrayBuffer());
    await api.turn(await api.chat(), 'since');
    equal((await api.call('/api/chats-bulk', 'POST', { action: 'delete_all' })).status, 200);
    equal(await count(), before + 2);
    const restore = async () => equal((await fetch(base + '/api/restore', { method: 'POST', body: zip })).status, 200);
    await restore();
    equal(await count(), before + 2, 'calls made since the backup still count, and none counts twice');
    fs.rmSync(path.join(home, 'usage'), { recursive: true });
    await restore();
    equal(await count(), before);
  },

  async 'Hostile PDFs end with an error, not with the server'({ base }) {
    const results = await Promise.all([endlessPdf(), recursivePdf(), hugePdf()].map((f) => textOf(base, f)));
    deepEqual(results.map((r) => r[0]), [422, 422, 422]);
    match(results[0][1], /more than 20 seconds/);
    for (const r of results.slice(1)) match(r[1], /damaged, or needs too much memory|no text/);
    deepEqual(await textOf(base, pdf([page('Still here')])), [200, 'Still here', null]);
  },

  async 'Two copies of Noesys on the same data keep what the other one saved'({ api, exe, env, home, ws }) {
    const port = await new Promise((r) => { const s = net.createServer().listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)); }); });
    const proc = spawn(exe, ['serve', '--port', String(port)], { cwd: ws, env: { ...env, NOESYS_HOME: home }, stdio: 'ignore', windowsHide: true });
    try {
      const other = client(`http://127.0.0.1:${port}`, ws);
      while (!(await other.call('/api/info').catch(() => null))) await sleep(100);
      const id = await api.chat({ mode: 'chat' });
      await api.turn(id, 'one');
      await other.turn(id, 'two');
      await api.call('/api/chats/' + id, 'PATCH', { title: 'Named here' });
      await api.turn(id, 'three');
      const v = (await other.call('/api/chats/' + id)).value;
      deepEqual([v.meta.title, ...v.items.filter((i) => i.role === 'user').map((i) => i.text)], ['Named here', 'one', 'two', 'three']);
    } finally {
      proc.kill();
    }
  },

  async 'Connections: turned on against config.toml, and models of a server without a key'({ api, home, mock }) {
    const file = path.join(home, 'config.toml'), before = fs.readFileSync(file, 'utf8');
    const body = '{"data":[{"id":"llama"}]}';
    // Not an address that Noesys knows as this computer: like a server on the network.
    const server = net.createServer((s) => s.on('error', () => {}).on('data', () => s.end(`HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: ${body.length}\r\nconnection: close\r\n\r\n${body}`)));
    await new Promise((r) => server.listen(0, '127.0.0.2', r));
    try {
      fs.writeFileSync(file, before + `[providers.off]\nkind = "openai"\nbase_url = "${mock.url}"\nenabled = false\n`);
      equal((await api.call('/api/connections/lan', 'PUT', { kind: 'openai', base_url: `http://127.0.0.2:${server.address().port}/v1`, models: [] })).status, 200);
      for (const enabled of [true, false, true]) {
        await api.call('/api/connections/off/enabled', 'POST', { enabled });
        equal((await api.call('/api/connections')).value.find((c) => c.name === 'off').enabled, enabled);
      }
      ok((await api.call('/api/models')).value.some((m) => m.id === 'lan/llama'), 'its models are offered');
    } finally {
      server.close();
      for (const name of ['lan', 'off']) await api.call('/api/connections/' + name, 'DELETE');
      fs.writeFileSync(file, before);
    }
  },

  async 'Saving does not wipe a webui.toml with a typo'({ api, home }) {
    await damaged(home, 'webui.toml', '[providers.precious]\nkind = "openai"\nbase_url = "http://x/v1"\nthis is a typo\n', async (read) => {
      const r = await api.call('/api/connections/extra', 'PUT', { kind: 'openai', base_url: 'http://127.0.0.1:1/v1', models: [] });
      ok(r.status >= 400, `HTTP ${r.status}`);
      match(read(), /precious/);
    });
  },

  async 'Connections: a saved key is not sent or kept for another server'({ api }) {
    const seen = [];
    // 127.0.0.2 is not an address that Noesys knows as this computer.
    const server = net.createServer((s) => s.on('error', () => {}).on('data', (d) => { seen.push(String(d)); s.end('HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{"data":[]}'); }));
    await new Promise((r) => server.listen(0, '127.0.0.2', r));
    const other = `http://127.0.0.2:${server.address().port}/v1`;
    const put = (body) => api.call('/api/connections/keyed', 'PUT', { kind: 'openai', models: [], ...body });
    const verify = (body) => api.call('/api/connections-verify', 'POST', { name: 'keyed', kind: 'openai', ...body });
    try {
      equal((await put({ base_url: 'http://127.0.0.1:1/v1', api_key: 'sk-saved' })).status, 200);
      const withheld = await verify({ base_url: other });
      equal(withheld.value.ok, false);
      match(withheld.value.error, /saved key was not sent/);
      equal(seen.length, 0);
      const refused = await put({ base_url: other });
      equal(refused.status, 400);
      match(refused.value.error.message, /Type the key again/);
      equal((await api.call('/api/connections')).value.find((c) => c.name === 'keyed').base_url, 'http://127.0.0.1:1/v1');
      equal((await put({ base_url: 'http://127.0.0.1:2/v1' })).status, 200); // this computer, another port
      equal((await verify({ base_url: other, api_key: 'sk-new' })).value.ok, true);
      ok(seen.at(-1).includes('sk-new') && !seen.join('').includes('sk-saved'));
      equal((await put({ base_url: other, api_key: 'sk-new' })).status, 200);
    } finally {
      server.close();
      await api.call('/api/connections/keyed', 'DELETE');
    }
  },

  async 'A typo in webui.toml does not show the key on the line'({ api, home }) {
    await damaged(home, 'webui.toml', '[providers.a]\napi_key = "sk-secret-123\n', async () => {
      const r = await api.call('/api/connections/extra', 'PUT', { kind: 'openai', base_url: 'http://127.0.0.1:1/v1', models: [] });
      match(r.value.error.message, /line 2/);
      ok(!r.value.error.message.includes('sk-secret'), r.value.error.message);
    });
  },

  async 'A damaged settings.json is copied before it is changed'({ api, home }) {
    fs.mkdirSync(path.join(home, 'webui'), { recursive: true });
    await damaged(home, path.join('webui', 'settings.json'), '{"system":"precious",}', async () => {
      const copy = path.join(home, 'webui', 'settings.json.damaged');
      equal((await api.call('/api/ui-settings', 'PUT', { theme: 'dark' })).status, 200);
      equal(fs.readFileSync(copy, 'utf8'), '{"system":"precious",}');
      fs.writeFileSync(path.join(home, 'webui', 'settings.json'), 'other');
      equal((await api.call('/api/ui-settings', 'PUT', { theme: 'dark' })).status, 200);
      equal(fs.readFileSync(copy, 'utf8'), '{"system":"precious",}');
      equal(fs.readFileSync(copy + '2', 'utf8'), 'other');
      for (const f of [copy, copy + '2']) fs.rmSync(f);
    });
  },

  async 'Saving does not wipe a damaged memory.json'({ api, home }) {
    await damaged(home, 'memory.json', '{"items":[{"id":"1","text":"precious"}', async (read) => {
      const r = await api.call('/api/memory', 'POST', { text: 'new' });
      ok(r.status >= 400, `HTTP ${r.status}`);
      match(read(), /precious/);
    });
  },

  async 'A typo in mcp.json: nothing wiped, no keys in the backup'({ api, base, home, root }) {
    await damaged(home, 'mcp.json', '{"mcpServers":{"a":{"command":"x","env":{"TOKEN":"SECRET123"}},}}', async (read) => {
      const r = await api.call('/api/mcp/servers/new', 'PUT', { config: { command: 'nope', disabled: true } });
      ok(r.status >= 400, `HTTP ${r.status}`);
      match(read(), /SECRET123/);
      const backup = await fetch(base + '/api/backup');
      if (!backup.ok) return; // refusing is fine too
      const files = unzipped(root, 'backup.zip', await backup.arrayBuffer());
      ok(!files.includes('SECRET123'), 'the backup holds the key');
    });
  },
};
