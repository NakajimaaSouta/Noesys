// A pretend OpenAI-compatible provider. Words in the last user message choose
// what it does: #hang, #fail, #empty, #flaky, #slow N, #md text, or
// #tool Name {json}, with #thenhang to hang once the tool has run, or
// #steps [["Name", {json}], …] #then text, which ends with that text.
// #until NAME goes on writing until a check puts that name into `enough`; a picture waits for it.
// When Noesys asks it to go on, it has nothing to add and says the same again.
// Images that a tool returned are collected in `shown`; a prompt with #blind refuses them.
// #by {"m1": "…", "m2": "…"} gives each model words of its own.
// It is also a web search service, of each kind Noesys knows: the query #searchhang
// gets no answer, #searchlimit is too many, and the key "bad" is refused.
import http from 'node:http';

export const PIXEL = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// What a service answers that has nothing left to give (DeepSeek, Groq).
export const NO_CREDIT = { status: 402, message: 'Insufficient Balance' };
export const LIMIT = { status: 429, headers: { 'retry-after': '1200' }, message: 'Rate limit reached for this model' };

/// Start it on a free port. `cancelled` holds the prompts whose client left early,
/// `systems` the system prompt that came with each prompt, `limits` its max_tokens,
/// `anthropic` every request made to it as an Anthropic server, `searches` every search.
/// As that one it thinks without a word before it answers #silent, and ends that answer
/// once "silent" is in `enough`.
/// Models in `refusing` only give the answer that is set for them there, some of them
/// `after` so many good ones. `asked` lists the model and the prompt of every request.
export async function startMock() {
  const refusing = new Map();
  const asked = [];
  const attempts = new Map();
  const cancelled = new Set();
  const systems = new Map();
  const limits = new Map();
  const anthropic = [];
  const searches = [];
  const shown = [];
  const enough = new Set();

  const server = http.createServer(async (req, res) => {
    let raw = '';
    for await (const part of req) raw += part;
    const json = (status, value) => {
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(JSON.stringify(value));
    };
    const fail = (message) => json(400, { error: { message } });

    if (req.url.endsWith('/models')) return json(200, { data: [{ id: 'm1' }, { id: 'm2' }] });
    if (req.url.endsWith('/images/generations')) {
      if (!raw.includes('#imgslow')) return fail('mock image failure');
      const until = /#until (\w+)/.exec(raw)?.[1];
      if (until) while (!enough.has(until) && !res.destroyed) await sleep(20);
      else await sleep(2500);
      return json(200, { data: [{ b64_json: PIXEL }] });
    }
    if (req.url.endsWith('/messages')) {
      const body = JSON.parse(raw);
      const last = body.messages.at(-1).content.at(-1);
      const silent = last.text?.includes('#silent') ? 1 : 0;
      if (!silent) anthropic.push(body);
      const call = last.type === 'text' && /#tool (\w+) (\{[\s\S]*\})/.exec(last.text);
      const block = call ? { type: 'tool_use', id: 'toolu_' + anthropic.length, name: call[1], input: {} } : { type: 'text', text: '' };
      const delta = call ? { type: 'input_json_delta', partial_json: call[2] } : { type: 'text_delta', text: 'ok' };
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      for (const e of [
        { type: 'message_start', message: { model: body.model, usage: { input_tokens: 1, cache_read_input_tokens: 7 } } },
        ...silent ? [
          { type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '', signature: '' } },
          { type: 'content_block_delta', index: 0, delta: { type: 'thinking_delta', thinking: '' } },
          { type: 'content_block_delta', index: 0, delta: { type: 'signature_delta', signature: 's' } },
          { type: 'content_block_stop', index: 0 },
        ] : [],
        { type: 'content_block_start', index: silent, content_block: block },
        { type: 'content_block_delta', index: silent, delta },
        { type: 'content_block_stop', index: silent },
        { type: 'message_delta', delta: { stop_reason: call ? 'tool_use' : 'end_turn' }, usage: { output_tokens: 1 } },
        { type: 'message_stop' },
      ]) {
        if (silent && e.type === 'message_delta') while (!enough.has('silent') && !res.destroyed) await sleep(20);
        res.write(`event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`);
      }
      return res.end();
    }
    const { pathname, searchParams } = new URL(req.url, 'http://mock');
    if (pathname.endsWith('/search')) {
      const brave = pathname.endsWith('/res/v1/web/search'), tavily = !brave && req.method === 'POST';
      const query = tavily ? JSON.parse(raw).query : searchParams.get('q');
      const key = brave ? req.headers['x-subscription-token'] : tavily ? req.headers.authorization?.replace('Bearer ', '') : null;
      const search = { service: brave ? 'brave' : tavily ? 'tavily' : 'searxng', query, key, left: false };
      searches.push(search);
      res.on('close', () => { search.left = !res.writableEnded; });
      if (query.includes('#searchhang')) return;
      if (key === 'bad') return json(401, { detail: { error: 'Unauthorized: invalid API key.' } });
      if (query.includes('#searchlimit')) return json(429, { detail: { error: 'Too fast.' } });
      const results = ['One', 'Two', 'Three'].map((n) => ({ title: `${n} by ${search.service}`, url: 'https://example.test/' + n, content: 'About ' + query, description: 'About ' + query }));
      return json(200, brave ? { type: 'search', web: { results } } : { query, results });
    }
    if (!req.url.endsWith('/chat/completions')) return json(404, {});

    const { model, messages, max_tokens } = JSON.parse(raw);
    const said = messages.findLast((m) => m.role === 'user')?.content ?? '';
    asked.push([model, Array.isArray(said) ? said.map((p) => p.text || '').join('\n') : said]);
    const no = refusing.get(model);
    if (no && !(no.after-- > 0)) {
      res.writeHead(no.status, { 'content-type': 'application/json', ...no.headers });
      return res.end(JSON.stringify({ error: { message: no.message } }));
    }
    // Real providers refuse this too.
    if (messages.some((m) => m.role === 'assistant' && m.content === null && !m.tool_calls)) return fail('assistant content is null');
    // What a session is told about the others comes in front of the user's words, and may quote
    // a prompt of another check. In `asked` it is still there.
    const plain = (text) => text.replace(/\[Note from Noesys, not from the user: news of the other sessions, no\. [^]*?\n\[End of the note\. What follows is from the user\.\]\n?/g, '');
    for (const x of messages.filter((x) => x.role === 'user')) {
      if (typeof x.content === 'string') x.content = plain(x.content);
      else for (const p of x.content) if (p.text) p.text = plain(p.text);
    }
    // The images of tools come in a user message of their own, after the results.
    const isShot = (x, i) => messages[i - 1]?.role === 'tool' && Array.isArray(x.content) && /^Returned by the tool call/.test(x.content[0].text);
    const shots = messages.filter(isShot);
    if (shots.length && raw.includes('#blind')) return fail('this model does not support image input');
    shown.push(...shots.flatMap((x) => x.content.filter((p) => p.type === 'image_url').map((p) => p.image_url.url)));
    messages.splice(0, messages.length, ...messages.filter((x) => !shots.includes(x)));
    // The one about a reply that was cut off has the user's next message after it.
    const isNote = (x) => x.role === 'user' && /^\[Note from Noesys(?!.*was cut off)/.test(x.content);
    const noted = isNote(messages[messages.length - 1]) && messages.findLast((x) => x.role === 'assistant' && x.content).content;
    messages.splice(0, messages.length, ...messages.filter((x) => !isNote(x)));
    const last = messages[messages.length - 1];
    let text = messages.filter((m) => m.role === 'user').pop()?.content ?? '';
    if (Array.isArray(text)) text = text.map((p) => p.text || '').join('\n');

    systems.set(text, messages.find((m) => m.role === 'system')?.content || '');
    limits.set(text, max_tokens);
    const by = /^#by (\{[\s\S]*\})$/.exec(text);
    if (by) text = JSON.parse(by[1])[model];
    let ended = false;
    res.on('close', () => { if (!ended) cancelled.add(text); });
    const start = () => res.writeHead(200, { 'content-type': 'text/event-stream' });
    const send = (delta, finish_reason = null) => res.write(`data: ${JSON.stringify({ choices: [{ index: 0, delta, finish_reason }] })}\n\n`);
    const done = (reason = 'stop') => {
      send({}, reason);
      res.write(`data: ${JSON.stringify({ choices: [], usage: { prompt_tokens: 10, completion_tokens: 5 } })}\n\ndata: [DONE]\n\n`);
      ended = true;
      res.end();
    };
    const say = (content) => { start(); send({ content }); done(); };
    if (noted) return say(noted);
    if (text.includes('#by ')) return say('A title'); // the request to write one quotes the prompt

    let m;
    // The steps of a sub-agent are part of the call that starts it.
    const calls = /^[^#]*#tool /.test(text);
    if (!calls && (m = /#steps (\[[\s\S]*\]) #then ([\s\S]*)/.exec(text))) {
      const since = messages.slice(messages.findLastIndex((x) => x.role === 'user'));
      const step = JSON.parse(m[1])[since.filter((x) => x.role === 'tool').length];
      if (!step) return say(m[2]);
      start();
      send({ tool_calls: [{ index: 0, id: 'call_' + Date.now(), function: { name: step[0], arguments: JSON.stringify(step[1]) } }] });
      return done('tool_calls');
    }
    if (last.role === 'tool' && text.includes('#thenhang')) return;
    if (last.role === 'tool') return say('TOOLSAID ' + String(last.content).slice(0, 400));
    if (text.includes('#hang')) return;
    if (text.includes('#fail')) return fail('mock bad request');
    if (text.includes('#empty')) { start(); return done(); }
    if (text.includes('#flaky')) {
      // The first attempt breaks off after some text; the retry works.
      const n = (attempts.get(text) || 0) + 1;
      attempts.set(text, n);
      start();
      send({ content: 'ONCE ' });
      await sleep(200);
      if (n === 1) { ended = true; return res.destroy(); }
      send({ content: 'OK' });
      return done();
    }
    if ((m = /#tool (\w+) (\{[\s\S]*\})/.exec(text))) {
      start();
      send({ tool_calls: [{ index: 0, id: 'call_' + Date.now(), function: { name: m[1], arguments: m[2] } }] });
      return done('tool_calls');
    }
    if ((m = /#slow (\d+)/.exec(text))) {
      start();
      for (let i = 0; i < +m[1]; i++) {
        if (res.destroyed) return;
        send({ content: `w${i} ` });
        await sleep(100);
      }
      return done();
    }
    if ((m = /#until (\w+)/.exec(text))) {
      start();
      for (let i = 0; !res.destroyed; i++) {
        send({ content: `w${i} ` });
        if (enough.has(m[1])) return done();
        await sleep(100);
      }
      return;
    }
    if ((m = /#md ([\s\S]*)/.exec(text))) return say(m[1]);
    say('echo: ' + text.slice(0, 200));
  });

  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  return {
    url: `http://127.0.0.1:${server.address().port}/v1`,
    cancelled,
    systems,
    limits,
    anthropic,
    searches,
    shown,
    refusing,
    asked,
    enough,
    close() { server.closeAllConnections(); server.close(); },
  };
}
