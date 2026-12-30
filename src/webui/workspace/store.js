// The workspace (#/w/<project>): up to six sessions of a project side by side, each a chat of its
// own. This file has what it knows. The server knows the sessions: their names, colours, what
// they do and what they know of each other (src/webui/sessions.rs, src/activity.rs). How the
// windows stand is each tab's own matter: kept in the tab, and on the server for the next one.

/// What belongs to one project, as it is before anything is known of it.
const wkBlank = () => ({
  id: null, // the project whose sessions these are
  project: null, // { id, name, cwd }
  sessions: [], // as the server describes them, in the order of the dock
  feed: [], // what happened, the oldest first
  files: [], // who changed what
  ready: false, // the server has said all this
  online: false, // the shared stream is open (stream.js)
  // How the windows stand: this is what is kept.
  places: [], // chats, in the order in which they fill the arrangement
  used: [], // chats, the one used last first
  small: new Set(), // chats that are minimized
  big: null, // the chat that is maximized
  pick: {}, // the arrangement chosen for a number of windows, else the usual one
  shares: {}, // how much room the windows have in an arrangement, once somebody moved a bar
  side: '', // the open tab of the side panel
});

const WK = {
  ...wkBlank(),
  limit: 6,
  open: false, // the page is on the screen
  wins: new Map(), // chat → its window (windows.js)
  doing: new Map(), // chat → what its reply does right now, in a few words
};

const WK_COLORS = ['indigo', 'teal', 'orange', 'pink', 'violet', 'cyan', 'lime', 'slate'];

/// Teams to start from: what the sessions of a project often are for.
const WK_ROLES = [
  { name: 'Main', color: 'indigo', focus: 'Architecture and coordination: keeps the overview and decides how the parts fit together',
    ask: ['Give me an overview of this project and what should be done next.', 'What did the other sessions do so far, and does it fit together?'] },
  { name: 'Frontend', color: 'pink', focus: 'The user interface: components, pages and styles',
    ask: ['Look at how the user interface is built and tell me what you would improve first.', 'Find what is hard to use on a small screen and fix it.'] },
  { name: 'Backend', color: 'teal', focus: 'The server: data, API and what happens in the background',
    ask: ['Explain how a request goes through the server, from the route to the data.', 'Look for missing checks of what comes in from outside and add them.'] },
  { name: 'Debugging', color: 'orange', focus: 'Finding out why something fails, and repairing it',
    ask: ['Run the tests and find out why the failing ones fail.', 'Read the changes of the other sessions and look for mistakes.'] },
  { name: 'Research', color: 'cyan', focus: 'Questions, comparisons and documentation. Changes no code',
    ask: ['Which parts of this project have no documentation? Write a list.', 'Compare the ways to solve the open question and recommend one.'] },
  { name: 'Testing', color: 'violet', focus: 'Tests and review of what the other sessions change',
    ask: ['Which parts of the code have no tests? Add the most important ones.', 'Review what the other sessions changed and tell me what is wrong with it.'] },
];

/// What a session's state is called, and the sign that stands for it (never only a colour).
const WK_STATUS = {
  idle: { word: 'Ready' },
  running: { word: 'Working', icon: 'spin' },
  waiting: { word: 'Waits for you', icon: 'bang' },
  done: { word: 'Done', icon: 'check' },
  error: { word: 'Failed', icon: 'x' },
};

const wkSession = (chat) => WK.sessions.find((s) => s.chat === chat);
const wkBusy = (s) => s.status === 'running' || (s.status === 'waiting' && !!s.since); // a plan waits too, but nothing runs

/// What a session does or needs, in a few words. Empty when it is ready for a task.
function wkSays(s) {
  if (s.status === 'running') return WK.doing.get(s.chat) || s.doing || WK_STATUS.running.word;
  if (s.status === 'idle') return '';
  return (s.status === 'waiting' && s.why) || WK_STATUS[s.status].word;
}

/// The beginning of a reply for one line of text: without the signs of Markdown.
const wkPlain = (text) => String(text || '').replace(/```\w*/g, ' ').replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1').replace(/^\s*(#{1,6}|[-*+>]|\d+\.)\s+/gm, '').replace(/\*\*|__|`|~~/g, '').replace(/\s+/g, ' ').trim();

/// A request about the sessions of the open project.
const wkApi = (path, method = 'GET', body = undefined) => api(`/api/projects/${WK.id}/${path}`, { method, body });

/// Change a session. It shows at once, and as before when the server refuses.
async function wkPatch(chat, body) {
  const s = wkSession(chat);
  if (!s) return;
  const { title, ...rest } = body, now = { ...rest, ...(title ? { name: title } : {}) };
  const was = Object.fromEntries(Object.keys(now).map((k) => [k, s[k]])); // the rest can change meanwhile
  Object.assign(s, now);
  wkDrawSession(chat);
  try {
    const { session } = await wkApi('sessions/' + chat, 'PATCH', body);
    wkSessionNews(session);
    if (title) loadChats();
  } catch (e) {
    if (wkSession(chat)) { Object.assign(wkSession(chat), was); wkDrawSession(chat); }
    toast(e.message, true);
  }
}

/// The user has seen how the last reply of a session ended. A plan waits until it is answered.
function wkSeen(chat) {
  const s = wkSession(chat);
  if (!s || s.seen || !s.outcome || wkBusy(s) || s.outcome.kind === 'plan') return;
  s.seen = true;
  s.status = 'idle';
  s.why = '';
  wkDrawSession(chat);
  wkApi('sessions/' + chat, 'PATCH', { seen: true }).catch(() => {}); // it is said again with the next look
}

/// Put the sessions into another order in the dock.
async function wkReorder(chat, to) {
  const from = WK.sessions.findIndex((s) => s.chat === chat);
  if (from < 0 || to === from || to < 0 || to >= WK.sessions.length) return;
  const was = WK.sessions, next = [...was];
  next.splice(to, 0, ...next.splice(from, 1));
  WK.sessions = next;
  wkDrawDock();
  try { await wkApi('sessions-order', 'PUT', { order: next.map((s) => s.chat) }); } catch (e) {
    if (WK.sessions === next) { WK.sessions = was; wkDrawDock(); }
    toast(e.message, true);
  }
}

// --- how the windows stand

const wkKey = () => 'noesys.wk.' + WK.id;

/// Take up what was kept: by this tab, else by the tab that was used last. False when nothing was.
function wkRestoreLayout(server) {
  let v = null;
  try { v = JSON.parse(sessionStorage.getItem(wkKey())); } catch { /* not kept */ }
  if (!v || typeof v !== 'object') v = server && typeof server === 'object' ? server : {};
  const list = (x) => (Array.isArray(x) ? x.filter((c) => typeof c === 'string') : []);
  const map = (x) => (x && typeof x === 'object' && !Array.isArray(x) ? x : {});
  Object.assign(WK, {
    places: list(v.places), used: list(v.used), small: new Set(list(v.small)), big: typeof v.big === 'string' ? v.big : null,
    pick: map(v.pick), shares: map(v.shares), side: ['session', 'activity', 'files'].includes(v.side) ? v.side : '',
  });
  return !!v.v;
}

let wkKeepTimer, wkUnkept = null; // what the server was not told yet
/// Keep how the windows stand: in this tab at once, on the server when it is quiet again.
function wkKeep() {
  if (!WK.id || !WK.ready) return;
  const { places, used, small, big, pick, shares, side } = WK;
  const layout = { v: 1, places, used, small: [...small], big, pick, shares, side };
  try { sessionStorage.setItem(wkKey(), JSON.stringify(layout)); } catch { /* no room: then it isn't kept */ }
  clearTimeout(wkKeepTimer);
  wkUnkept = [`/api/projects/${WK.id}/sessions-layout`, { method: 'PUT', body: { layout }, keepalive: true }];
  wkKeepTimer = setTimeout(wkTellLayout, 900);
}

/// Tell the server now: it is quiet, or the page or the project is left.
function wkTellLayout() {
  clearTimeout(wkKeepTimer);
  if (wkUnkept) api(...wkUnkept).catch(() => {});
  wkUnkept = null;
}

/// This session is the one used last now.
function wkUse(chat) {
  WK.used = [chat, ...WK.used.filter((c) => c !== chat)];
}

/// The lists that say how the windows stand have every session exactly once, and no other.
/// One that is new here goes to the end.
function wkTidy() {
  const chats = WK.sessions.map((s) => s.chat);
  const tidy = (list) => [...new Set([...list.filter((c) => chats.includes(c)), ...chats])];
  WK.places = tidy(WK.places);
  WK.used = tidy(WK.used);
  for (const c of WK.small) if (!chats.includes(c)) WK.small.delete(c);
  if (WK.big && !chats.includes(WK.big)) WK.big = null;
  if (WK.big && !WK.small.has(WK.big)) wkUse(WK.big); // the window that fills the desk is the active one
}
