// Checks of the API behind the page: approvals, Stop, retries, damaged files.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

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
    /// Send a message and collect the events; `answer` replies to approval requests.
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
          if (e.type === 'permission') call('/api/approvals/' + e.id, 'POST', answer ?? { answer: 'n' });
        }
      }
      return events;
    },
  };
}

const tool = (name, input) => `#tool ${name} ${JSON.stringify(input)}`;
const asked = (events) => events.some((e) => e.type === 'permission');
const result = (events) => String(events.find((e) => e.type === 'tool_result')?.content);

/// The file changes listed in a chat, oldest first.
const changes = async (api, id) => (await api.call('/api/chats/' + id)).value.items.flatMap((i) => i.changes || []);

/// These run at the same time.
export const serverChecks = {
  async 'Reading outside the workspace asks first'({ api, root }) {
    const file = path.join(root, 'outside.txt');
    fs.writeFileSync(file, 'SECRET');
    const events = await api.turn(await api.chat(), tool('Read', { file_path: file }));
    ok(asked(events), 'it did not ask');
    ok(!result(events).includes('SECRET'), 'the file was read anyway');
  },

  async 'An allowed command cannot bring another one along'({ api, ws }) {
    const events = await api.turn(await api.chat(), tool('Bash', { command: 'git diff --stat; Set-Content chain.txt hi' }));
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
    await sleep(500);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    ok(await Promise.race([turn, sleep(5000)]), 'still running 5 s after Stop');
  },

  async 'Stop keeps the partial reply in the chat file'({ api }) {
    const id = await api.chat();
    const turn = api.turn(id, '#slow 60');
    await sleep(1000);
    await api.call(`/api/chats/${id}/stop`, 'POST');
    await turn;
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
    const command = "$p = Start-Process -NoNewWindow -PassThru ping -ArgumentList '-n','15','127.0.0.1'; \"pid=$($p.Id)\"";
    const t0 = Date.now();
    const events = await api.turn(id, tool('Bash', { command }));
    const ms = Date.now() - t0;
    const pid = /pid=(\d+)/.exec(result(events))?.[1];
    ok(pid, result(events));
    try { process.kill(+pid); } catch { /* already gone */ }
    ok(ms < 10000, `took ${ms} ms`);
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
    const turn = api.turn(id, '#slow 8');
    await sleep(300);
    equal((await api.call(`/api/chats/${id}/changes/${c.id}`, 'POST', { undo: false })).status, 409);
    await turn;
    equal((await api.call(`/api/chats/${id}/changes/t_other`, 'POST', { undo: false })).status, 404);
    equal(fs.existsSync(path.join(home, 'changes', id)), true);
    await api.call('/api/chats/' + id, 'DELETE');
    equal(fs.existsSync(path.join(home, 'changes', id)), false);
  },

  async 'Other websites cannot use the API'({ base }) {
    for (const url of ['/api/chats', '/api/restore']) {
      const r = await fetch(base + url, { method: 'POST', headers: { 'content-type': 'text/plain', origin: 'https://evil.example', 'sec-fetch-site': 'cross-site' }, body: '{}' });
      equal(r.status, 403, url);
    }
  },

  async 'The gateway stops the provider when its client leaves'({ base, mock }) {
    const prompt = '#slow 50 gateway ' + Date.now();
    const abort = new AbortController();
    const r = await fetch(base + '/v1/chat/completions', { method: 'POST', signal: abort.signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ model: 'mock/m1', stream: true, messages: [{ role: 'user', content: prompt }] }) });
    await r.body.getReader().read();
    abort.abort();
    for (let i = 0; i < 30 && !mock.cancelled.has(prompt); i++) await sleep(100);
    ok(mock.cancelled.has(prompt), 'the provider is still generating');
  },
};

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

/// These damage the server's own files, so they run one after another at the end.
export const damageChecks = {
  async 'Saving does not wipe a webui.toml with a typo'({ api, home }) {
    await damaged(home, 'webui.toml', '[providers.precious]\nkind = "openai"\nbase_url = "http://x/v1"\nthis is a typo\n', async (read) => {
      const r = await api.call('/api/connections/extra', 'PUT', { kind: 'openai', base_url: 'http://127.0.0.1:1/v1', models: [] });
      ok(r.status >= 400, `HTTP ${r.status}`);
      match(read(), /precious/);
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
      const zip = path.join(root, 'backup.zip');
      fs.writeFileSync(zip, Buffer.from(await backup.arrayBuffer()));
      const files = execFileSync(path.join(process.env.SystemRoot, 'System32', 'tar.exe'), ['-xOf', zip], { maxBuffer: 1e9 });
      ok(!files.includes('SECRET123'), 'the backup holds the key');
    });
  },
};
