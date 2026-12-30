// Checks of a project's sessions: chats that work side by side, and the one stream that
// tells a page about all of them.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { client } from './server-checks.mjs';

const { deepEqual, equal, ok, match } = assert;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// The events of a stream as they come. It ends with the stream, or when `signal` says so.
async function* events(url, signal) {
  const r = await fetch(url, { signal });
  equal(r.status, 200, url);
  const decoder = new TextDecoder();
  let buffer = '';
  try {
    for await (const chunk of r.body) {
      buffer += decoder.decode(chunk, { stream: true });
      for (let end; (end = buffer.indexOf('\n\n')) >= 0; buffer = buffer.slice(end + 2)) {
        if (buffer.startsWith('data:')) yield JSON.parse(buffer.slice(5, end));
      }
    }
  } catch (e) {
    if (!signal?.aborted) throw e;
  }
}
const all = async (url) => { const list = []; for await (const e of events(url)) list.push(e); return list; };

/// A page that shows a project's sessions: what it was told, and what it knows from that.
async function listen(base, project) {
  const stop = new AbortController();
  const waiting = new Set();
  const page = {
    frames: [],
    sessions: [],
    feed: [],
    files: [],
    ended: false,
    close: () => stop.abort(),
    /// Wait until `test` is true. It is asked again after every frame.
    when: (test) => new Promise((done, fail) => {
      const look = () => {
        const found = test();
        if (found) done(found);
        else if (page.ended) fail(new Error(`the stream ended before ${test}`));
        else return;
        waiting.delete(look);
      };
      waiting.add(look);
      look();
    }),
    session: (chat) => page.sessions.find((s) => s.chat === chat),
    status: (chat, status) => page.when(() => page.session(chat)?.status === status && page.session(chat)),
    finished: (chat, n = 1) => page.when(() => page.frames.filter((f) => f.type === 'finished' && f.chat === chat).length >= n),
    /// The replies in a chat: the events of each turn, every one of them once and in order.
    turns(chat) {
      const turns = new Map();
      for (const f of page.frames.filter((f) => f.type === 'turn' && f.chat === chat)) {
        if (!turns.has(f.turn)) turns.set(f.turn, []);
        equal(turns.get(f.turn).length, f.n, 'an event is missing or came twice');
        turns.get(f.turn).push(f.ev);
      }
      return [...turns].map(([turn, list]) => ({ turn, events: list }));
    },
  };
  const take = (f) => {
    page.frames.push(f);
    if (f.type === 'hello') Object.assign(page, { sessions: f.view.sessions, feed: f.view.activity, files: f.view.files });
    if (f.type === 'files') page.files = f.files;
    if (f.type === 'activity') {
      // One that comes again takes its old place.
      const i = page.feed.findIndex((e) => e.id === f.entry.id);
      if (f.entry.removed) page.feed.splice(i, 1);
      else if (i >= 0) page.feed[i] = f.entry;
      else page.feed.push(f.entry);
    }
    if (f.type === 'sessions') page.sessions = f.sessions;
    if (f.type === 'session') page.sessions = page.sessions.map((s) => (s.chat === f.session.chat ? f.session : s));
    for (const look of [...waiting]) look();
  };
  (async () => {
    try {
      for await (const f of events(`${base}/api/projects/${project}/sessions-live`, stop.signal)) take(f);
    } catch { /* its Noesys is gone */ }
    page.ended = true;
    take({ type: 'end' });
  })();
  await page.when(() => page.frames.length);
  equal(page.frames[0].type, 'hello');
  return page;
}

/// A new project, and what the checks do with its sessions.
async function newProject({ api, base, ws }, name, settings = {}) {
  const project = (await api.call('/api/projects', 'POST', { name, cwd: ws, model: 'mock/m1', ...settings })).value;
  const url = `/api/projects/${project.id}/sessions`;
  const p = {
    id: project.id,
    url,
    view: async () => (await api.call(url)).value,
    names: async () => (await p.view()).sessions.map((s) => s.name),
    /// The id of a new session.
    async open(settings = {}) {
      const { status, value } = await api.call(url, 'POST', settings);
      equal(status, 200, JSON.stringify(value));
      return value.session.chat;
    },
    change: async (chat, body) => (await api.call(`${url}/${chat}`, 'PATCH', body)).value.session,
    close: async (chat) => (await api.call(`${url}/${chat}`, 'DELETE')).value,
    listen: () => listen(base, project.id),
  };
  return p;
}

/// An entry of the feed in a few words.
const short = (e) => [e.name, e.kind, { started: e.task, finished: `${e.outcome}: ${e.text}`, files: e.files?.map((f) => `${f.change} ${f.path}`).join(', '), note: `${e.to_name ? `to ${e.to_name}: ` : ''}${e.text}` }[e.kind]].filter(Boolean).join(' ');

/// Send a message without its stream; returns the id of the turn.
async function say(api, chat, text, more = {}) {
  const { status, value } = await api.call(`/api/chats/${chat}/send`, 'POST', { text, detached: true, ...more });
  equal(status, 200, JSON.stringify(value));
  match(value.turn, /^t_/);
  return value.turn;
}

const textOf = (list) => list.filter((e) => e.type === 'text').map((e) => e.text).join('');
const words = (n) => Array.from({ length: n }, (_, i) => `w${i} `).join('');
/// Is this what the mock writes with #until: some words, none missing and none twice?
const isWords = (text, least = 1) => { const n = text.split(' ').length - 1; equal(text, words(n)); ok(n >= least, `only ${n} words`); };
/// What a chat holds: [who, text] of each message.
const said = (view) => view.items.map((i) => [i.role, i.role === 'user' ? i.text : i.parts.map((p) => p.text ?? '').join('')]);
const tool = (name, input) => `#tool ${name} ${JSON.stringify(input)}`;

/// A Noesys with a folder of its own, for checks that end it or change all of its chats.
/// `start` gives what the other checks get as `t`; `kill` ends it like a crash.
function ownNoesys(t, name) {
  const home = path.join(t.root, name);
  const nowhere = 'base_url = "http://127.0.0.1:9"';
  fs.mkdirSync(home);
  fs.writeFileSync(path.join(home, 'config.toml'), `model = "mock/m1"\nfast_model = "mock/m1"\nbackup_models = []\nretries = 1\n[providers.mock]\nkind = "openai"\nbase_url = "${t.mock.url}"\nmodels = ["m1"]\n[providers.anthropic]\nkind = "anthropic"\n${nowhere}\n[providers.openai]\nkind = "openai"\n${nowhere}\n`);
  let proc;
  const kill = async () => {
    if (!proc || proc.exitCode !== null || proc.signalCode) return;
    const gone = new Promise((r) => proc.once('exit', r));
    proc.kill('SIGKILL');
    await gone;
  };
  const start = async () => {
    const port = await new Promise((r) => { const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => r(port)); }); });
    proc = spawn(t.exe, ['serve', '--port', String(port)], { cwd: t.ws, env: { ...t.env, NOESYS_HOME: home }, stdio: 'ignore', windowsHide: true });
    const base = `http://127.0.0.1:${port}`;
    const api = client(base, t.ws);
    let info;
    while (!info) {
      await sleep(100);
      info = await api.call('/api/info').catch(() => null);
    }
    equal(info.value.default_model, 'mock/m1');
    return { ...t, base, api, home };
  };
  return { home, start, kill };
}

/// These run at the same time as the checks of the server, on a computer that is busy with
/// them: what a check waits for has to stay true, or last for some seconds.
export const sessionChecks = {
  async 'Six sessions answer at the same time over one stream, each on its own'(t) {
    const { api, mock } = t;
    const p = await newProject(t, 'Six');
    const page = await p.listen();
    const chats = [];
    for (let i = 0; i < 6; i++) chats.push(await p.open());
    const names = ['Main', 'Session 2', 'Session 3', 'Session 4', 'Session 5', 'Session 6'];
    deepEqual(await p.names(), names);
    await page.when(() => page.sessions.length === 6);
    deepEqual(page.sessions.map((s) => s.color), ['indigo', 'teal', 'orange', 'pink', 'violet', 'cyan']);
    ok(page.sessions.every((s) => s.status === 'idle' && s.model === 'mock/m1' && s.cwd === t.ws && s.outcome === null));

    const seventh = await api.call(p.url, 'POST', {});
    equal(seventh.status, 409);
    match(seventh.value.error.message, /6 sessions.*its chat stays/);

    const texts = (round) => chats.map((_, i) => `six/${round}/${i} ${round === 1 ? '#until six' : '#slow ' + (4 + i)}`);
    await Promise.all(chats.map((c, i) => say(api, c, texts(1)[i])));
    await page.when(() => page.sessions.every((s) => s.status === 'running'));
    deepEqual(page.sessions.map((s) => s.task), texts(1));
    await page.when(() => chats.every((c) => page.turns(c)[0].events.length > 9));
    mock.enough.add('six');
    await Promise.all(chats.map((c) => page.finished(c)));
    await Promise.all(chats.map((c, i) => say(api, c, texts(2)[i])));
    await Promise.all(chats.map((c) => page.finished(c, 2)));

    for (const [i, c] of chats.entries()) {
      const turns = page.turns(c);
      const mine = [texts(1)[i], texts(2)[i]], answers = [textOf(turns[0].events), words(4 + i)];
      isWords(answers[0], 9);
      deepEqual(turns.map(({ events: e }) => [e[0].type, e[0].text, textOf(e), e.at(-1).type]), mine.map((text, k) => ['user', text, answers[k], 'done']));
      deepEqual(said((await api.call('/api/chats/' + c)).value), mine.flatMap((text, k) => [['user', text], ['assistant', answers[k]]]), 'only its own history');
      for (const text of mine) equal(mock.asked.filter(([, prompt]) => prompt === text || prompt.endsWith(']\n' + text)).length, 1);
    }
    // They really ran side by side.
    const order = page.frames.filter((f) => f.type === 'turn' && f.ev.type === 'text').map((f) => f.chat);
    ok(order.filter((c, i) => c !== order[i - 1]).length > 20, 'one after the other');
    deepEqual(page.sessions.map((s) => s.name), names, 'no name is replaced by a title that is made up');
    equal(page.frames.filter((f) => f.type === 'finished').length, 12);
    page.close();
  },

  async 'The last free place goes to one of two sessions that are opened at once'(t) {
    const p = await newProject(t, 'Places');
    for (let i = 0; i < 5; i++) await p.open();
    const both = await Promise.all([1, 2, 3].map(() => t.api.call(p.url, 'POST', {})));
    deepEqual(both.map((r) => r.status).sort(), [200, 409, 409]);
    equal((await p.view()).sessions.length, 6);
    // The refused ones left no chat behind.
    equal((await t.api.call('/api/projects/' + p.id)).value.chats.length, 6);
  },

  async 'Every page gets every event once, whenever it connects'(t) {
    const p = await newProject(t, 'Pages');
    const chats = [await p.open(), await p.open()];
    const first = await p.listen();
    const pages = [];
    // Some come while the replies begin, some in the middle of them.
    const come = (n, ms) => Promise.all(Array.from({ length: n }, async (_, i) => { await sleep(i * ms); pages.push(await p.listen()); }));
    const early = come(7, 3);
    await Promise.all(chats.map((c, i) => say(t.api, c, `pages/${i} #until pages${i}`)));
    const queued = await t.api.call(`/api/chats/${chats[0]}/queue`, 'POST', { text: 'pages/queued #until pages1' });
    equal(queued.status, 200);
    await Promise.all([early, come(5, 90)]);
    // The queued message begins while others come.
    const between = come(8, 15);
    t.mock.enough.add('pages0');
    await between;
    await first.when(() => first.turns(chats[0]).length === 2);
    await come(1, 0);
    t.mock.enough.add('pages1');
    for (const page of [first, ...pages]) await Promise.all(chats.map((c) => page.finished(c)));
    for (const c of chats) {
      const whole = first.turns(c);
      equal(whole.length, c === chats[0] ? 2 : 1);
      for (const { events } of whole) isWords(textOf(events));
      // Who came after the first of two replies gets the second one.
      for (const got of pages.map((page) => page.turns(c))) deepEqual(got, whole.slice(-got.length));
    }
    ok(pages.some((page) => page.turns(chats[0]).length === 1) && pages.some((page) => page.turns(chats[0]).length === 2));
    // The end of a reply is told in this order.
    const end = first.frames.filter((f) => (f.chat ?? f.session?.chat) === chats[0]).slice(-3);
    deepEqual(end.map((f) => f.type), ['idle', 'session', 'finished']);
    equal(end[2].turn, first.turns(chats[0])[1].turn, 'the outcome of the last message');
    equal(first.frames.filter((f) => f.type === 'finished').length, 2, 'a queued message belongs to the same reply');
    for (const page of [first, ...pages]) page.close();
  },

  async 'A chat that is loaded at any moment of its replies gives each part once'({ base, api }) {
    // An ordinary chat, with a title that is written slowly: the reply is saved by then.
    const id = await api.chat({ mode: 'chat' });
    const users = ['any/first #slow 15', 'any/second #slow 20'];
    const turns = [await say(api, id, users[0])];
    await api.call(`/api/chats/${id}/queue`, 'POST', { text: users[1] });
    const kinds = new Set();
    const samples = [];
    for (let busy = true; busy; await sleep(25)) {
      const view = (await api.call('/api/chats/' + id)).value;
      busy = view.busy;
      equal(view.live, view.follow !== null);
      if (!view.follow) continue;
      const { turn, n } = view.follow;
      if (!turns.includes(turn)) turns.push(turn);
      kinds.add(`${view.items.filter((i) => i.role === 'user').length} saved, turn ${turns.indexOf(turn) + 1}, ${n ? 'the rest' : 'all of it'}`);
      samples.push(all(`${base}/api/chats/${id}/live?turn=${turn}&n=${n}`).then((rest) => ({ view, rest })));
    }
    let whole = 0;
    for (const { view, rest } of await Promise.all(samples)) {
      if (rest[0]?.type === 'moved') {
        equal(rest.length, 1);
        continue;
      }
      whole++;
      const before = said(view);
      deepEqual([...before.filter(([who]) => who === 'user').map(([, text]) => text), ...rest.filter((e) => e.type === 'user').map((e) => e.text)], users);
      equal(before.filter(([who]) => who === 'assistant').map(([, text]) => text).join('') + textOf(rest), words(15) + words(20));
    }
    ok(whole > 10 && turns.length === 2);
    for (const kind of ['0 saved, turn 1, all of it', '1 saved, turn 1, the rest', '1 saved, turn 2, all of it']) ok(kinds.has(kind), `${kind}? ${[...kinds]}`);

    const live = (query) => all(`${base}/api/chats/${id}/live${query}`);
    for (const turn of turns) deepEqual(await live(`?turn=${turn}&n=0`), [{ type: 'moved' }]);
    deepEqual(await live(''), [{ type: 'idle' }]);
    deepEqual(said((await api.call('/api/chats/' + id)).value).map(([who]) => who), ['user', 'assistant', 'user', 'assistant']);
  },

  async 'A message that is sent without its stream is refused for the same reasons'({ base, api, mock }) {
    const id = await api.chat({ mode: 'chat' });
    const send = async (body) => { const r = await api.call(`/api/chats/${id}/send`, 'POST', { detached: true, ...body }); return [r.status, r.value.error?.message]; };
    deepEqual(await send({ text: ' ' }), [400, 'empty message']);
    equal((await send({ text: 'x', rewind_to: 7 }))[0], 409);
    equal((await send({ text: 'x', images: [{ media_type: 'text/plain', data: 'x' }] }))[0], 400);
    equal((await api.call(`/api/chats/${id}`)).value.busy, false, 'a refused message keeps nothing busy');
    const turn = await say(api, id, 'detached #until detached');
    deepEqual(await send({ text: 'x' }), [409, 'this chat is already answering']);
    const following = all(`${base}/api/chats/${id}/live?turn=${turn}`);
    await sleep(300);
    mock.enough.add('detached');
    const list = await following;
    deepEqual([list[0].text, list.at(-1).type], ['detached #until detached', 'done']);
    isWords(textOf(list));
  },

  async 'A closed session keeps its chat and its reply, and goes on when it is opened again'(t) {
    const { api, mock } = t;
    const p = await newProject(t, 'Doors');
    const page = await p.listen();
    const [a, empty] = [await p.open({ title: 'Works' }), await p.open({ title: 'Never used' })];
    const turn = await say(api, a, 'doors #until doors');
    await page.when(() => page.turns(a)[0]?.events.length > 4);
    deepEqual(await p.close(a), { kept: true });
    await page.when(() => !page.session(a));
    const had = page.turns(a)[0].events.length;
    await sleep(400);
    equal(page.turns(a)[0].events.length, had, 'nothing more of a chat that is closed');
    equal((await api.call('/api/chats/' + a)).value.busy, true);

    const again = await api.call(p.url, 'POST', { chat: a, color: 'slate' });
    deepEqual([again.value.session.name, again.value.session.status, again.value.session.task], ['Works', 'running', 'doors #until doors']);
    equal((await api.call(p.url, 'POST', { chat: a })).status, 409, 'it is open');
    const late = await p.listen();
    mock.enough.add('doors');
    await Promise.all([page.finished(a), late.finished(a)]);
    const answer = textOf(late.turns(a)[0].events);
    isWords(answer, 4);
    for (const x of [page, late]) deepEqual(x.turns(a).map((r) => [r.turn, textOf(r.events)]), [[turn, answer]]);
    page.close();
    late.close();

    deepEqual(await p.close(empty), { kept: false });
    equal((await api.call('/api/chats/' + empty)).status, 404);
    equal((await api.call(`${p.url}/${empty}`, 'DELETE')).status, 404);
    deepEqual(await p.close(a), { kept: true });
    equal(said((await api.call('/api/chats/' + a)).value)[1][1], answer);
    deepEqual(await p.names(), []);

    // Only chats of the project come in, and none that is in the archive.
    const other = await api.chat();
    equal((await api.call(p.url, 'POST', { chat: other })).status, 400);
    equal((await api.call(p.url, 'POST', { chat: 'c_nothere' })).status, 404);
    await api.call('/api/chats/' + a, 'PATCH', { archived: true });
    equal((await api.call(p.url, 'POST', { chat: a })).status, 409);
  },

  async 'A chat that is deleted, archived or moved is no session any more'(t) {
    const { api } = t;
    const p = await newProject(t, 'Leaving');
    const other = await newProject(t, 'Elsewhere');
    const page = await p.listen();
    const [gone, archived, moved, running, stays] = [await p.open(), await p.open(), await p.open(), await p.open(), await p.open({ title: 'Stays' })];
    await api.call('/api/chats/' + gone, 'DELETE');
    await api.call('/api/chats/' + archived, 'PATCH', { archived: true });
    await api.call('/api/chats/' + moved, 'PATCH', { project: other.id });
    await say(api, running, 'leaving #hang');
    await page.status(running, 'running');
    await api.call('/api/chats/' + running, 'DELETE');
    await page.when(() => page.sessions.length === 1);
    deepEqual(await p.names(), ['Stays']);
    deepEqual(await other.names(), [], 'a chat that comes from elsewhere is not opened by itself');
    // Back from the archive it is an ordinary chat.
    await api.call('/api/chats/' + archived, 'PATCH', { archived: false });
    deepEqual(await p.names(), ['Stays']);
    ok(!page.frames.some((f) => f.type === 'finished'), 'nothing finished in here');
    equal(await say(api, stays, 'still here').then(() => page.finished(stays)), true);
    page.close();
  },

  async 'A session shows how its reply ended until the user has seen it'(t) {
    const { api, mock } = t;
    const p = await newProject(t, 'States');
    const page = await p.listen();
    const shows = (chat) => { const s = page.session(chat); return [s.status, s.why, s.outcome?.kind ?? null, s.outcome?.text ?? null, s.seen]; };
    const [a, b, c, d] = [await p.open(), await p.open(), await p.open(), await p.open({ permission_mode: 'plan' })];

    await say(api, a, 'states/done');
    await page.finished(a);
    deepEqual(shows(a), ['done', '', 'done', 'echo: states/done', false]);
    equal((await p.change(a, { seen: true })).status, 'idle');
    await page.status(a, 'idle');
    deepEqual(shows(a), ['idle', '', 'done', 'echo: states/done', true]);

    await say(api, b, 'states/fail #fail');
    const { outcome } = await page.when(() => page.frames.find((f) => f.type === 'finished' && f.chat === b));
    equal(outcome.kind, 'error');
    match(outcome.text, /mock bad request/);
    deepEqual([page.session(b).status, page.session(b).seen], ['error', false]);
    match(page.session(b).why, /mock bad request/);

    // The next message takes the mark away. A Stop leaves none. (The model gets a message
    // that was never answered together with the next one.)
    await say(api, b, 'states/stop #hang');
    await page.status(b, 'running');
    equal(page.session(b).outcome, null);
    while (!mock.asked.some(([, prompt]) => prompt.endsWith('states/stop #hang'))) await sleep(30);
    await api.call(`/api/chats/${b}/stop`, 'POST');
    await page.finished(b, 2);
    deepEqual([page.session(b).status, page.session(b).why, page.session(b).outcome.kind], ['idle', '', 'stopped']);

    // Waits for the user, goes on, and is done.
    await say(api, c, tool('Write', { file_path: 'states.txt', content: 'x' }));
    const s = await page.status(c, 'waiting');
    deepEqual([s.why, s.doing, s.outcome], ['Wants to change states.txt', 'Write(states.txt)', null]);
    const { ev } = page.frames.find((f) => f.type === 'turn' && f.chat === c && f.ev.type === 'permission');
    await api.call('/api/approvals/' + ev.id, 'POST', { answer: 'y' });
    await page.finished(c);
    deepEqual([page.session(c).status, page.session(c).files], ['done', 1]);
    const states = page.frames.filter((f) => f.type === 'session' && f.session.chat === c).map((f) => [f.session.status, f.session.files]);
    deepEqual(states, [['running', 0], ['waiting', 0], ['running', 0], ['running', 1], ['done', 1]], 'told when it changed, not at every step');

    await say(api, d, 'states/plan');
    await page.finished(d);
    deepEqual(shows(d), ['waiting', 'The plan is ready', 'plan', 'echo: states/plan', false]);

    // Something else than a reply: no outcome, and nothing to be notified of.
    const before = page.frames.length;
    await say(api, a, 'states/more');
    await page.finished(a, 2);
    equal((await api.call(`/api/chats/${a}/compact`, 'POST')).status, 200);
    await page.when(() => page.frames.slice(before).filter((f) => f.type === 'idle' && f.chat === a).length === 2);
    const quiet = page.frames.find((f) => f.type === 'session' && f.session.chat === a && f.session.doing === 'Compacting the chat');
    equal(quiet.session.status, 'running');
    await page.status(a, 'done');
    equal(page.frames.filter((f) => f.type === 'finished' && f.chat === a).length, 2);
    page.close();
  },

  async 'Names, colors, order and layout are the user\'s'(t) {
    const { api } = t;
    const p = await newProject(t, 'Looks');
    const a = await p.open({ title: '  Research  ', focus: ' what others do ', color: 'lime', mode: 'chat' });
    const [b, c] = [await p.open(), await p.open()];
    deepEqual(await p.names(), ['Research', 'Session 2', 'Session 3']);
    const page = await p.listen();
    deepEqual(['name', 'color', 'focus', 'mode'].map((k) => page.session(a)[k]), ['Research', 'lime', 'what others do', 'chat']);
    equal((await api.call(p.url, 'POST', { color: 'red' })).status, 400);
    equal((await api.call(`${p.url}/${b}`, 'PATCH', { color: 'red' })).status, 400);

    // Renamed here or there, it is one name.
    equal((await p.change(b, { title: 'Page', color: 'pink' })).name, 'Page');
    equal((await api.call('/api/chats/' + b)).value.meta.title, 'Page');
    await api.call('/api/chats/' + c, 'PATCH', { title: 'Tests' });
    await page.when(() => page.session(c).name === 'Tests');
    equal(await p.names().then((n) => n.join()), 'Research,Page,Tests');
    // A name that was given stays when the first message is answered.
    await say(api, c, 'looks/first');
    await page.finished(c);
    equal((await p.view()).sessions[2].name, 'Tests');
    // An older chat without a name gets one, and the page hears of it.
    const old = await api.chat({ project: p.id });
    await p.open({ chat: old });
    equal(page.session(old)?.name ?? 'New chat', 'New chat');
    await say(api, old, 'looks/unnamed');
    await page.finished(old);
    ok(page.session(old).name !== 'New chat');

    equal((await api.call(p.url + '-order', 'PUT', { order: [c, 'c_unknown', a] })).status, 204);
    await page.when(() => page.sessions[0].chat === c);
    deepEqual(page.sessions.map((s) => s.chat), [c, a, b, old]);
    const layout = { rows: [[c, a], [b]], sizes: { [c]: 0.3 }, any: null };
    equal((await api.call(p.url + '-layout', 'PUT', { layout })).status, 204);
    deepEqual((await p.view()).layout, layout);
    equal((await api.call(p.url + '-layout', 'PUT', { layout: 'x'.repeat(17000) })).status, 413);
    deepEqual((await p.view()).layout, layout);
    page.close();
  },

  async 'A project that is archived or deleted ends its streams'(t) {
    const { api, home } = t;
    const p = await newProject(t, 'Ending');
    const a = await p.open();
    const page = await p.listen();
    await say(api, a, 'ending #slow 12');
    await page.when(() => page.turns(a).length);
    await api.call('/api/projects/' + p.id, 'PATCH', { archived: true });
    await page.when(() => page.ended);
    deepEqual(page.frames.slice(-2).map((f) => f.type), ['gone', 'end']);
    equal((await api.call(p.url)).status, 409);
    equal((await api.call(p.url + '-live')).status, 409);
    // The reply went on, and the sessions are back with the project.
    while ((await api.call('/api/chats/' + a)).value.busy) await sleep(50);
    await api.call('/api/projects/' + p.id, 'PATCH', { archived: false });
    deepEqual((await p.view()).sessions.map((s) => [s.name, s.status]), [['Main', 'done']]);

    const again = await p.listen();
    await say(api, a, 'ending/2 #hang');
    await again.status(a, 'running');
    await api.call('/api/projects/' + p.id, 'DELETE');
    await again.when(() => again.ended);
    equal(again.frames.at(-2).type, 'gone');
    equal((await api.call(p.url)).status, 404);
    await sleep(700); // the reply notices the end of its chat
    ok(!fs.existsSync(path.join(home, 'webui', 'projects', p.id)), 'the folder came back');
  },

  async 'The sessions are there again after Noesys was ended in the middle of their replies'(t) {
    const { home, start, kill } = ownNoesys(t, 'sessions-restart');
    try {
      let own = await start();
      const p = await newProject(own, 'Restart');
      const page = await p.listen();
      const names = ['Done', 'Seen', 'Fails', 'Asks', 'Works'];
      const chats = [];
      for (const title of names) chats.push(await p.open({ title, focus: title + '!' }));
      const [done, seen, fails, asks, works] = chats;
      for (const c of [done, seen]) await say(own.api, c, 'restart/hello');
      await say(own.api, fails, 'restart #fail');
      await Promise.all([done, seen, fails].map((c) => page.finished(c)));
      await p.change(seen, { seen: true, color: 'slate' });
      await say(own.api, asks, tool('Bash', { command: 'echo hi' }));
      await say(own.api, works, 'restart/long #until restart');
      await page.status(asks, 'waiting');
      await page.when(() => page.turns(works)[0]?.events.length > 3);
      await own.api.call(p.url + '-order', 'PUT', { order: [works, done, seen, fails, asks] });
      await own.api.call(p.url + '-layout', 'PUT', { layout: [1, 2] });
      const before = await p.view();
      await kill();
      t.mock.enough.add('restart');

      own = await start();
      const view = (await own.api.call(p.url)).value;
      const cut = 'Noesys was closed before it was done';
      deepEqual(view.sessions.map((s) => [s.name, s.status]), [['Works', 'error'], ['Done', 'done'], ['Seen', 'idle'], ['Fails', 'error'], ['Asks', 'error']]);
      deepEqual([view.sessions[0], view.sessions[4]].map((s) => [s.why, s.outcome.kind, s.outcome.text, s.seen]), Array(2).fill([cut, 'error', cut, false]));
      deepEqual(view.sessions.slice(1, 4), before.sessions.slice(1, 4), 'the others are as they were');
      deepEqual([view.sessions[0].task, view.sessions[0].focus, view.layout], ['restart/long #until restart', 'Works!', [1, 2]]);
      // The chat has what it was asked, and a new message is answered as always.
      const chat = said((await own.api.call('/api/chats/' + works)).value);
      deepEqual(chat[0], ['user', 'restart/long #until restart']);
      const after = await listen(own.base, p.id);
      await say(own.api, works, 'restart/again');
      await after.finished(works);
      // The model gets the message that was cut off as well, so it answers that one.
      deepEqual([after.session(works).status, after.session(works).outcome.text], ['done', 'w0']);
      after.close();
      ok(fs.readdirSync(path.join(home, 'webui', 'projects', p.id)).every((f) => !f.endsWith('.tmp')));
    } finally { await kill(); }
  },

  async 'The feed tells what every session does, to each page and after a restart'(t) {
    const { start, kill } = ownNoesys(t, 'sessions-feed');
    const folder = path.join(t.root, 'feed-files');
    fs.mkdirSync(folder);
    try {
      let own = await start();
      const p = await newProject(own, 'Feed', { cwd: folder });
      const page = await p.listen();
      const a = await p.open({ title: 'Research', permission_mode: 'bypass' });
      const b = await p.open({ title: 'Page', permission_mode: 'bypass' });
      await say(own.api, a, tool('Write', { file_path: 'src/new.txt', content: 'secret one' }));
      await page.finished(a);
      const steps = [['Write', { file_path: 'other.txt', content: 'x' }], ['Edit', { file_path: 'other.txt', old_string: 'x', new_string: 'y' }], ['Bash', { command: 'echo z > made.txt' }]];
      await say(own.api, b, `#steps ${JSON.stringify(steps)} #then All three.`);
      await page.finished(b);
      const note = async (body) => (await own.api.call(p.url + '-notes', 'POST', body)).value;
      const { entry } = await note({ text: 'Use tabs', topic: 'decision' });
      const { entry: second } = await note({ text: 'Hurry', to: a });
      deepEqual([entry.kind, entry.chat, entry.topic, entry.to, second.to, second.to_name], ['note', null, 'decision', null, a, 'Research']);
      equal((await own.api.call(`${p.url}-notes/${second.id}`, 'DELETE')).status, 204);
      equal((await own.api.call(p.url + '-notes', 'POST', { text: 'x', to: 'c_nobody' })).status, 404);
      await p.close(b);
      const feed = [
        'Research opened', 'Page opened',
        /^Research started #tool Write/, 'Research files created src/new.txt', /^Research finished done: /,
        /^Page started #steps/, 'Page told', 'Page files created other.txt, created made.txt', 'Page finished done: All three.',
        'You note Use tabs', 'Page closed',
      ];
      const fits = (list) => { equal(list.length, feed.length, list.map(short).join('\n')); feed.forEach((want, i) => (want.test ? match(short(list[i]), want) : equal(short(list[i]), want))); };
      await page.when(() => page.feed.some((e) => e.kind === 'closed'));
      fits(page.feed);
      deepEqual(page.files.map((f) => [f.path, f.change, f.by.map((x) => x.name).join(), f.clash]).sort(), [['made.txt', 'created', 'Page', false], ['other.txt', 'created', 'Page', false], ['src/new.txt', 'created', 'Research', false]]);
      ok(page.files.every((f) => f.at > Date.now() - 60000 && f.by[0].color));
      // It never has what is in the files, or what the tools gave.
      const view = await p.view();
      deepEqual([view.activity, view.files], [page.feed, page.files]);
      ok(!JSON.stringify(view.files).includes('secret') && !view.activity.some((e) => e.kind === 'files' && JSON.stringify(e).includes('secret')));
      await kill();
      own = await start();
      const again = await listen(own.base, p.id);
      deepEqual([again.feed, again.files], [view.activity, view.files]);
      // A deleted chat takes along what it said.
      await own.api.call('/api/chats/' + a, 'DELETE');
      await again.when(() => again.feed.every((e) => e.chat !== a || e.kind === 'closed'));
      again.close();
    } finally { await kill(); }
  },

  async 'A backup brings the sessions back as they were'(t) {
    const { start, kill } = ownNoesys(t, 'sessions-backup');
    try {
      const own = await start();
      const p = await newProject(own, 'Backup');
      const [a, b] = [await p.open({ title: 'A' }), await p.open({ title: 'B' })];
      for (const c of [a, b]) await own.api.turn(c, 'backup/hello');
      const before = await p.view();
      const zip = await (await fetch(own.base + '/api/backup')).arrayBuffer();
      const page = await p.listen();
      // Everything changes: one is closed, the other deleted, a third one comes, and one project more.
      await p.close(a);
      await own.api.call('/api/chats/' + b, 'DELETE');
      const c = await p.open({ title: 'C' });
      const later = await newProject(own, 'Later');
      await later.open();
      const r = await fetch(own.base + '/api/restore', { method: 'POST', body: zip });
      equal(r.status, 200);
      deepEqual((await p.view()).sessions, before.sessions);
      await page.when(() => page.sessions.map((s) => s.name).join() === 'A,B');
      equal((await own.api.call('/api/chats/' + c)).status, 200, 'the third one is still a chat');
      deepEqual(await later.names(), ['Main']);
      await say(own.api, a, 'backup/after');
      await page.finished(a);
      // Delete all chats: no session is left anywhere.
      await own.api.call('/api/chats-bulk', 'POST', { action: 'delete_all' });
      await page.when(() => !page.sessions.length);
      deepEqual([await p.names(), await later.names()], [[], []]);
      page.close();
    } finally { await kill(); }
  },

  async 'A reply goes on while pages come and go'(t) {
    const p = await newProject(t, 'Closed pages');
    const a = await p.open();
    await say(t.api, a, 'closed #until closed');
    for (let i = 0; i < 3; i++) for (const page of await Promise.all(Array.from({ length: 10 }, p.listen))) page.close();
    const page = await p.listen();
    t.mock.enough.add('closed');
    await page.finished(a);
    isWords(textOf(page.turns(a)[0].events));
    page.close();
  },

  async 'A picture keeps a session busy, and is no reply'(t) {
    const { api, mock } = t;
    await api.call('/api/ui-settings', 'PUT', { images: { enabled: true, connection: 'mock', model: 'img', size: '', quality: '' } });
    const p = await newProject(t, 'Pictures');
    const a = await p.open();
    const page = await p.listen();
    const made = api.call(`/api/chats/${a}/image`, 'POST', { prompt: '#imgslow a cat #until seen' });
    const s = await page.status(a, 'running');
    deepEqual([s.doing, s.why, s.outcome, typeof s.since], ['Making a picture', '', null, 'number']);
    const { busy, live, follow } = (await api.call('/api/chats/' + a)).value;
    deepEqual([busy, live, follow], [true, false, null]);
    mock.enough.add('seen');
    equal((await made).status, 200);
    await page.when(() => page.frames.some((f) => f.type === 'idle'));
    await page.status(a, 'idle');
    equal(page.session(a).task, 'Generate an image: #imgslow a cat #until seen');
    // The next frames are those of a reply, so nothing else came before them.
    await say(api, a, 'pictures/then');
    await page.finished(a);
    equal(page.frames.filter((f) => f.type === 'finished').length, 1);
    page.close();
  },

  async 'A session is told what the others did, once, and nothing they said'(t) {
    const { api, mock, ws } = t;
    const cwd = path.join(ws, 'told-files');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'shop.txt'), 'one\ntwo\n');
    const p = await newProject(t, 'Told', { cwd });
    const a = await p.open({ title: 'Ann', focus: 'the prices', permission_mode: 'bypass' });
    const b = await p.open({ title: 'Ben', permission_mode: 'ask' });
    const steps = (list, then) => '#steps ' + JSON.stringify(list) + ' #then ' + then;
    const prompt = (words) => mock.asked.map(([, text]) => text).findLast((text) => text.includes(words));
    const news = (text) => text.includes('news of the other sessions');
    await api.turn(a, steps([['Write', { file_path: 'prices.txt', content: 'told: inside the file\n' }]], 'told: the answer'));
    await api.call(p.url + '-notes', 'POST', { text: 'told: in cents' });

    // With its next message Ben is told, and only then.
    await api.turn(b, 'told: first');
    const first = prompt('told: first');
    match(first, /^\[Note from Noesys[^]*"Ann" \(for "the prices"\) was done with[^]*"Ann": prices\.txt \(new\)[^]*of the user to all[^]*> told: in cents\n\[End of the note[^\n]*\]\ntold: first$/);
    ok(!/told: the answer/.test(first.replace(/#then told: the answer/, '')), first);
    match(mock.systems.get('told: first'), /\n# Other sessions\n/);
    await api.turn(b, 'told: second');
    equal(prompt('told: second'), 'told: second');
    equal(mock.systems.get('told: second'), mock.systems.get('told: first'));
    const view = (await api.call('/api/chats/' + b)).value;
    deepEqual(view.items.filter((i) => i.role === 'user').map((i) => [i.text, 'told' in i]), [['told: first', true], ['told: second', false]]);
    ok(first.includes(view.items[0].told));
    deepEqual((await p.view()).activity.filter((e) => e.kind === 'told').map((e) => [e.name, e.text]), [['Ann', 'The user has this session for "the prices".'], ['Ben', view.items[0].told]]);
    // They are not words of the user for anything else.
    deepEqual((await api.call('/api/chats?q=' + encodeURIComponent('no longer than this'))).value.length, 0);
    deepEqual((await api.call('/api/chats?q=' + encodeURIComponent('told: in cents'))).value, []);
    ok(!JSON.stringify((await api.call(`/api/chats/${b}/export`)).value).includes('in cents'));

    // Written anew, the message comes with it again. A copy knows what the chat knew.
    await api.turn(b, 'told: anew', null, view.items[0].index);
    ok(news(prompt('told: anew')) && prompt('told: anew').includes('in cents'));
    const copy = (await api.call(`/api/chats/${b}/branch`, 'POST', {})).value.id;
    await api.turn(copy, 'told: a copy');
    equal(prompt('told: a copy'), 'told: a copy');
    ok(!mock.systems.get('told: a copy').includes('Other sessions'), 'it is an ordinary chat');

    // In the middle of a reply: a note, and a file that it has read.
    const events = await api.turn(b, steps([['Read', { file_path: 'shop.txt' }], ['Write', { file_path: 'own.txt', content: 'x' }], ['Read', { file_path: 'own.txt' }]], 'ok'), async (e) => {
      if (e.type !== 'permission') return;
      await api.turn(a, steps([['Read', { file_path: 'shop.txt' }], ['Edit', { file_path: 'shop.txt', old_string: 'two', new_string: 'TWO' }], ['Write', { file_path: 'other.txt', content: 'y' }]], 'ok'));
      await api.call(p.url + '-notes', 'POST', { text: 'told: hurry', to: b });
      await api.call('/api/approvals/' + e.id, 'POST', { answer: 'y' });
    });
    const results = events.filter((e) => e.type === 'tool_result').map((e) => e.content);
    deepEqual(results.map(news), [false, true, false], results.join('\n---\n'));
    match(results[1], /shop\.txt: changed by "Ann"[^]*user to you[^]*> told: hurry\n\[End of the note\.\]$/);
    ok(!results[1].includes('other.txt'));
    await api.turn(b, 'told: last');
    ok(prompt('told: last').includes('other.txt') && !/hurry/.test(prompt('told: last')), prompt('told: last'));

    // Closed, it is an ordinary chat again, and what it was told stays hidden.
    await p.close(b);
    await api.turn(b, 'told: alone');
    equal(prompt('told: alone'), 'told: alone');
    ok(!mock.systems.get('told: alone').includes('Other sessions'));
    ok(said((await api.call('/api/chats/' + b)).value).every(([, text]) => !news(text)));
  },

  async 'A file that another session changed is written only after it was read again'(t) {
    const { api, ws } = t;
    const cwd = path.join(ws, 'conflict-files');
    fs.mkdirSync(cwd);
    const file = path.join(cwd, 'a.txt');
    fs.writeFileSync(file, 'one\ntwo\n');
    const p = await newProject(t, 'Conflicts', { cwd });
    const [a, b] = [await p.open({ title: 'Ann', permission_mode: 'bypass' }), await p.open({ title: 'Ben', permission_mode: 'bypass' })];
    const run = async (chat, ...list) => (await api.turn(chat, '#steps ' + JSON.stringify(list) + ' #then ok')).filter((e) => e.type === 'tool_result');
    const read = ['Read', { file_path: 'a.txt' }], change = (old_string, new_string) => ['Edit', { file_path: 'a.txt', old_string, new_string }];
    const clash = async () => (await p.view()).files.find((f) => f.path === 'a.txt').clash;
    await run(b, read);
    await run(a, read, change('two', 'TWO'));
    const refused = await run(b, change('one', 'ONE'), change('one', 'ONE'));
    deepEqual(refused.map((r) => r.is_error), [true, true]);
    match(refused[0].content, /"Ann" changed a\.txt at [^]*Read it again/);
    equal(fs.readFileSync(file, 'utf8'), 'one\nTWO\n');
    const conflicts = async () => (await p.view()).activity.filter((e) => e.kind === 'conflict').map((e) => [e.name, e.path, e.with, e.with_name, e.stopped]);
    deepEqual(await conflicts(), [['Ben', 'a.txt', a, 'Ann', true]]);
    equal(await clash(), false, 'nothing was written');
    deepEqual((await run(b, read, change('one', 'ONE'))).map((r) => r.is_error), [false, false]);
    equal(fs.readFileSync(file, 'utf8'), 'ONE\nTWO\n');
    equal(await clash(), false);
    // The other one hears of it.
    await api.turn(a, 'conflict: and now');
    match(t.mock.asked.map(([, text]) => text).findLast((text) => text.includes('conflict: and now')), /"Ben" wanted to change a file that you had changed[^]*a\.txt/);

    // A command can't be held back, so the file is marked.
    await run(a, ['Bash', { command: 'echo three > a.txt' }]);
    equal(await clash(), true);
    await run(a, read, ['Write', { file_path: 'a.txt', content: 'both' }]);
    equal(await clash(), false);

    // An ordinary chat gets in the way as well, and is not held back itself.
    const other = await api.chat({ cwd, permission_mode: 'bypass' });
    deepEqual((await run(other, read, change('both', 'other'))).map((r) => r.is_error), [false, false]);
    equal((await run(a, change('other', 'mine')))[0].is_error, true);
    await run(a, read, change('other', 'mine'));
    equal((await run(other, change('mine', 'theirs')))[0].is_error, false);
  },

  async 'What a session was told counts after a restart, and is told again when a summary took its place'(t) {
    const { start, kill } = ownNoesys(t, 'sessions-told');
    try {
      let own = await start();
      const p = await newProject(own, 'Kept');
      const [a, b] = [await p.open({ title: 'Ann' }), await p.open({ title: 'Ben' })];
      const prompt = (words) => t.mock.asked.map(([, text]) => text).findLast((text) => text.endsWith(words));
      await own.api.turn(a, 'kept: the work of Ann');
      await own.api.call(p.url + '-notes', 'POST', { text: 'kept: in cents' });
      await own.api.turn(b, 'kept: first');
      match(prompt('kept: first'), /the work of Ann[^]*> kept: in cents/);
      await kill();
      own = await start();
      await own.api.turn(b, 'kept: second');
      equal(prompt('kept: second'), 'kept: second');
      equal((await own.api.call(`/api/chats/${b}/compact`, 'POST', {})).status, 200);
      await own.api.turn(b, 'kept: third');
      match(prompt('kept: third'), /the work of Ann[^]*> kept: in cents/);
      // A chat that was no session has nothing new in its file.
      const chat = await own.api.chat({ cwd: t.ws });
      await own.api.turn(chat, 'kept: alone');
      ok(!('told' in JSON.parse(fs.readFileSync(path.join(own.home, 'webui', 'chats', chat + '.json'), 'utf8'))));
    } finally { await kill(); }
  },

  async 'A session looks at the others and leaves them notes'(t) {
    const { api, mock, ws } = t;
    const p = await newProject(t, 'Tool');
    const [a, b] = [await p.open({ title: 'Ann', permission_mode: 'plan' }), await p.open({ title: 'Ben', permission_mode: 'plan' })];
    await p.change(b, { focus: 'the page' });
    const use = async (chat, input) => (await api.turn(chat, tool('Sessions', input))).find((e) => e.type === 'tool_result');
    await api.turn(a, 'tool: what is the price');
    const listed = await use(b, { action: 'list' });
    match(listed.content, /- "Ann" [^\n]*"tool: what is the price"/);
    const one = await use(b, { action: 'read', session: 'ann' });
    match(one.content, /Its last answer:\n> /);
    const wrong = await use(b, { action: 'read', session: 'Nobody' });
    deepEqual([wrong.is_error, /There are: "Ann"/.test(wrong.content)], [true, true]);
    equal((await use(b, { action: 'note', text: 'x'.repeat(1001) })).is_error, true);
    equal((await use(b, { action: 'note', text: 'tool: the port is 80', topic: 'finding', to: 'Ann' })).is_error, false);
    const note = (await p.view()).activity.findLast((e) => e.kind === 'note');
    deepEqual([note.name, note.topic, note.to, note.to_name, note.text], ['Ben', 'finding', a, 'Ann', 'tool: the port is 80']);
    await api.turn(a, 'tool: go on');
    match(mock.asked.map(([, text]) => text).findLast((text) => text.includes('tool: go on')), /Note of "Ben" to you, [^\n]*a finding:\n> tool: the port is 80/);
    // Nobody else has the tool.
    const chat = await api.chat({ cwd: ws });
    match((await use(chat, { action: 'list' })).content, /not available in this conversation/);
  },

  async 'A picture and a summary get done when the page that asked for them is gone'(t) {
    const { api, base, mock } = t;
    mock.refusing.set('nobody', { status: 400, message: 'no such model' });
    await api.call('/api/ui-settings', 'PUT', { images: { enabled: true, connection: 'mock', model: 'img', size: '', quality: '' } });
    const p = await newProject(t, 'Gone');
    const view = async (chat) => (await api.call('/api/chats/' + chat)).value;
    const until = async (chat, busy) => { while ((await view(chat)).busy !== busy) await sleep(50); };
    /// Ask for something that takes as long as it is let, and cut the connection meanwhile.
    const ask = async (chat, what, enough, body = {}) => {
      const page = new AbortController();
      const url = `${base}/api/chats/${chat}/${what}`;
      const answer = fetch(url, { method: 'POST', signal: page.signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }).catch((e) => e.name);
      await until(chat, true);
      page.abort();
      equal(await answer, 'AbortError');
      await sleep(500);
      equal((await view(chat)).busy, true, `${what} ended with its page`);
      mock.enough.add(enough);
      await until(chat, false);
      return (await view(chat)).items;
    };
    const [a, b] = [await p.open(), await p.open()];
    const picture = async () => {
      match(said({ items: await ask(a, 'image', 'cat', { prompt: '#imgslow #until cat' }) }).at(-1)[1], /^!\[#imgslow #until cat\]\(\/api\/images\//);
      // Only Stop can end it now.
      const made = api.call(`/api/chats/${a}/image`, 'POST', { prompt: '#imgslow #until never' });
      await until(a, true);
      await api.call(`/api/chats/${a}/stop`, 'POST');
      equal((await made).status, 409);
      const { busy, items } = await view(a);
      deepEqual([busy, items.length], [false, 2]);
    };
    const summary = async () => {
      for (const text of ['one', 'two']) await api.turn(b, text);
      // A message that got no answer goes along with the request for a summary, which takes long then.
      await api.call('/api/chats/' + b, 'PATCH', { model: 'mock/nobody' });
      ok((await api.turn(b, '#until summary')).some((e) => e.type === 'error'));
      deepEqual((await ask(b, 'compact', 'summary')).map((i) => i.role), ['notice']);
    };
    await Promise.all([picture(), summary()]);
  },
};
