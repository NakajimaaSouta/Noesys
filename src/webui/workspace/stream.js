// The shared stream of the workspace: one connection per tab brings what happens in all sessions,
// because a browser opens only six to one address, for all its tabs together. The windows read
// their replies from it (wkWire); the same events tell the dock what each session does.

/// What this tab has heard of the replies, per chat: { turns: [{ id, evs }], over, cut, sure }.
/// A run is what a chat answers without a pause: a message, and those that waited for its end.
///   over  it has ended; `cut`: somewhere while this tab was not connected
///   sure  the stream that is open now has said that it still goes on
const wkRuns = new Map();

/// Windows that read a run. `look()` hands them what is new.
const wkReaders = new Set();
const wkLook = (chat) => { for (const r of [...wkReaders]) if (r.chat === chat) r.look(); };

let wkLink = null; // the open connection, an AbortController
let wkWake = null; // ends the pause before the next try
let wkProblem = ''; // why nothing comes in, when the connection broke
let wkIdleTimer;

/// Whether anything needs the stream: the page is on the screen, or a session works and its end
/// is to be heard in the rest of the app.
const wkWanted = () => !!WK.id && ((WK.open && !document.hidden) || WK.sessions.some(wkBusy));

/// Open the stream, or close it a while after nothing needs it any more.
function wkConnect() {
  clearTimeout(wkIdleTimer);
  if (wkWanted()) {
    if (!wkLink) wkListen();
    else if (wkWake) wkWake();
  } else if (wkLink) wkIdleTimer = setTimeout(() => { if (!wkWanted()) wkDisconnect(); }, 30000);
}

function wkDisconnect() {
  if (wkLink) wkLink.abort();
  wkLink = null;
  WK.online = false;
  wkProblem = '';
}

async function wkListen() {
  const link = (wkLink = new AbortController()), id = WK.id;
  let tries = 0;
  while (wkLink === link) {
    let problem = 'The connection to Noesys was lost.';
    try {
      const headers = S.token ? { Authorization: 'Bearer ' + S.token } : {};
      const res = await fetch(`/api/projects/${id}/sessions-live`, { headers, signal: link.signal, cache: 'no-store' });
      if (res.status === 401) { await askToken(); continue; }
      if (res.status === 404 || res.status === 409) { wkGone(); return; } // deleted, or in the archive
      if (!res.ok) throw new Error(res.statusText);
      await readSSE(res, (f) => {
        if (wkLink !== link) return;
        tries = 0;
        try { wkFrame(f); } catch (e) { console.error(e); } // one odd event doesn't silence the rest
      }, link.signal);
    } catch (e) { if (e.message && !(e instanceof TypeError)) problem = e.message; }
    if (wkLink !== link) return;
    WK.online = false;
    wkProblem = problem;
    wkDrawOnline();
    await new Promise((next) => { wkWake = next; setTimeout(next, Math.min(1000 * 2 ** tries++, 15000)); });
    wkWake = null;
  }
}

function wkFrame(f) {
  switch (f.type) {
    case 'hello': wkHello(f.view); break;
    case 'turn': wkHeard(f); break;
    case 'idle': {
      const run = wkRuns.get(f.chat);
      WK.doing.delete(f.chat);
      if (!run || run.over) { wkReload(f.chat); break; } // something else than a reply, such as Compact in another tab
      run.over = true;
      wkLook(f.chat);
      // Its events are needed a moment longer, by a window that sent the message just now.
      setTimeout(() => { if (wkRuns.get(f.chat) === run) wkRuns.delete(f.chat); }, 60000);
      break;
    }
    case 'session': wkSessionNews(f.session); break;
    case 'sessions': wkSessionsNews(f.sessions); break;
    case 'finished': wkFinished(f); break;
    case 'activity': wkActivityNews(f.entry); break;
    case 'files': WK.files = f.files; wkDrawSide('files'); break;
    case 'gone': wkGone(); break;
  }
}

/// The stream is open, for the first time or again. First comes what is true now.
function wkHello(view) {
  const first = !WK.ready, broke = !!wkProblem, before = WK.sessions;
  wkProblem = '';
  Object.assign(WK, { project: view.project, limit: view.limit, sessions: view.sessions, feed: view.activity, files: view.files, ready: true, online: true });
  if (first && !wkRestoreLayout(view.layout)) { wkTidy(); wkMakeRoom(); } // nobody ever arranged them: not too many at once
  // A reply that ended meanwhile: its end won't come any more. One that still runs is told again
  // from its beginning, and what is known of it already is skipped.
  for (const [chat, run] of wkRuns) {
    const s = wkSession(chat);
    if (s && wkBusy(s)) { run.sure = false; continue; }
    WK.doing.delete(chat);
    if (!run.over) run.over = run.cut = true;
  }
  wkDrawAll(first);
  wkWant = null; // this list is complete: what isn't in it is no session
  // When the connection broke, somebody waited for what is told now. After a pause that nobody
  // needed, the dock says enough.
  if (!first) wkCompare(before, broke);
  for (const chat of new Set([...wkReaders].map((r) => r.chat))) wkLook(chat);
  if (!first) wkCatchUp();
}

/// Load the chat of a window again, unless it follows a reply or waits for an answer itself.
function wkReload(chat) {
  const w = WK.wins.get(chat);
  if (w && w.view && !w.state.stream && !w.state.busy) w.view.openChat(chat);
}

/// What the windows show may be old: load the chats that were changed meanwhile.
async function wkCatchUp() {
  const { id } = WK;
  let chats;
  try { chats = await api('/api/chats'); } catch { return; }
  if (WK.id !== id) return;
  for (const c of chats) {
    const s = wkSession(c.id), w = s && WK.wins.get(c.id);
    if (w && w.view && !w.loading && !wkBusy(s) && c.updated !== w.state.chat.updated) wkReload(c.id);
  }
}

/// A chat is a session here, maybe not for the first time: when it was closed while it answered,
/// the end of that reply was never told.
const wkRunOf = (s) => { if (!wkBusy(s)) wkRuns.delete(s.chat); };

/// An event of a running reply.
function wkHeard({ chat, turn, n, ev }) {
  let run = wkRuns.get(chat), t = run && run.turns.find((x) => x.id === turn);
  const again = run && !t && !run.over && !run.sure; // another reply runs than before the connection broke
  if (again) { run.over = run.cut = true; wkLook(chat); }
  const begins = !run || (!t && run.over);
  if (begins) wkRuns.set(chat, (run = { turns: [], over: false, cut: false, sure: true }));
  run.sure = true;
  if (!t) run.turns.push((t = { id: turn, evs: [] }));
  if (n < t.evs.length) return; // told again after a new connection
  t.evs.push(ev);
  wkDoes(chat, ev);
  if (begins) {
    // It was sent from another tab, or by the server: the window has to load the chat first.
    wkReload(chat);
  }
  wkLook(chat);
}

/// A tool call in a few words: "Edit app.ts", "Bash npm test".
function wkStep(ev) {
  const file = (ev.input || {}).file_path;
  const what = typeof file === 'string' ? baseName(file) : toolArg({ name: ev.name, input: ev.input, summary: ev.summary }).trim().split('\n')[0];
  return [toolLabel(ev.name), what].filter(Boolean).join(' ').slice(0, 120);
}

/// What a session does right now, in the words of its last event.
function wkDoes(chat, ev) {
  const was = WK.doing.get(chat);
  let now = was;
  if (ev.type === 'text') now = 'Writing';
  else if (ev.type === 'thinking') now = 'Thinking';
  else if (ev.type === 'tool_call') now = wkStep(ev);
  else if (ev.type === 'climb') now = 'Climb' + (ev.model ? ': ' + ev.model : '');
  else if (ev.type === 'climb_check') now = 'Checking: ' + ev.command;
  else if (ev.type === 'user') now = WK_STATUS.running.word;
  if (now === was) return;
  WK.doing.set(chat, now);
  wkDrawSession(chat);
}

/// Read a chat's reply `turn` from its event `n` on, and those to the messages that waited for
/// its end. Resolves when it is over, or when this page can't hear the rest of it any more: then
/// the saved chat has it.
function wkRead(chat, turn, n) {
  return (onEvent, signal) => new Promise((resolve) => {
    let run = null, k = 0, checks = 0;
    const known = wkRuns.get(chat);
    const end = () => {
      if (!wkReaders.delete(reader)) return;
      clearInterval(timer);
      signal.removeEventListener('abort', end);
      resolve();
    };
    const reader = {
      chat,
      look() {
        if (!run) {
          const now = wkRuns.get(chat);
          k = now ? (turn ? now.turns.findIndex((t) => t.id === turn) : now.turns.length - 1) : -1;
          if (k < 0) { if (now && now !== known) end(); return; } // another reply runs already
          run = now;
          clearInterval(timer);
        }
        for (;;) {
          const { evs } = run.turns[k];
          while (n < evs.length) { try { onEvent(evs[n++]); } catch (e) { console.error(e); } }
          if (k + 1 === run.turns.length) break;
          [k, n] = [k + 1, 0];
        }
        if (!run.over) return;
        if (!run.cut) onEvent({ type: 'idle' });
        end();
      },
    };
    // Nothing comes of a reply that was over before the stream was open.
    const timer = setInterval(() => {
      const s = wkSession(chat);
      if (WK.online && ((!s || !wkBusy(s)) || ++checks > 5)) end();
    }, 2000);
    wkReaders.add(reader);
    signal.addEventListener('abort', end);
    if (signal.aborted) end(); else reader.look();
  });
}

/// How a window sends a message and hears the reply (see ChatView in chat.js).
const wkWire = {
  async send(id, body) {
    const { turn } = await api(`/api/chats/${id}/send`, { method: 'POST', body: { ...body, detached: true } });
    wkConnect();
    return { read: wkRead(id, turn, 0), leave() {} };
  },
  async follow(id, from) {
    return { read: wkRead(id, from ? from.turn : null, from ? from.n : 0), leave() {} };
  },
};
