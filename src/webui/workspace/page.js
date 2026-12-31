// The workspace's page: what is around the windows, what is done with news from the server, the
// keys, and the ways in and out. The rest of the app goes on beside it: the sidebar, dialogs,
// settings. The page stays when another one is opened, and with it what is written in its windows.

let wkWant = null; // a session to open as soon as it is known: it may be missing in a list that is old

const wkBtn = (attrs) => h('button', { type: 'button', class: 'icon-btn', 'aria-label': attrs.title, ...attrs });

/// Open the workspace of a project, and in it a session.
function showWorkspace(id, chat = null) {
  if (chat) history.replaceState(null, '', '#/w/' + id); // the same link works again
  const there = S.view === 'workspace';
  if (WK.id !== id) wkEnter(id);
  if (!there) {
    S.nav++;
    stopStream();
    S.view = 'workspace';
    useSide('agent'); // what sessions are for
    S.project = null;
    setPageMode();
    if (S.draft.project) resetDraft();
  }
  wkWant = chat;
  renderHeader();
  renderSidebar();
  renderThread(); // shows the page, see wkShow
  if (WK.ready && wkSession(wkWant)) wkActivate(wkWant);
}

/// Go to another project: nothing of the last one goes on here. Its replies do, on the server.
function wkEnter(id) {
  wkTellLayout();
  wkDisconnect();
  for (const w of [...WK.wins.values()]) wkDropWindow(w);
  wkRuns.clear();
  WK.doing.clear();
  for (const key of [...wkNotices.keys()]) wkHush(key);
  Object.assign(WK, wkBlank(), { id });
  wkNow = wkNothing();
  wkWant = null;
  if (wkDesk) wkDrawAll();
}

/// The project was deleted or put into the archive.
function wkGone() {
  const { open } = WK;
  wkEnter(null);
  if (!open) return;
  toast('The sessions are closed: their project was deleted or archived.', true);
  location.hash = '#/projects';
}

/// Show the page, or put it away (see renderPage in app.js).
function wkShow(on) {
  if (!wkDesk) { if (!on) return; wkMakePage(); }
  if (WK.open === on) { wkConnect(); return; } // from one project's sessions to another's
  if (!on) for (const w of WK.wins.values()) { wkHold(w); w.seen = false; }
  WK.open = on;
  $('#workspace').hidden = !on;
  $('#wk-top').hidden = !on;
  document.body.classList.toggle('wk-here', on);
  wkPeek(null);
  if (on) { wkMeasure(false); wkDrawAll(true); }
  wkConnect();
}

/// The parts of the page, made once.
function wkMakePage() {
  const add = h('button', { type: 'button', class: 'wk-new', onclick: (e) => { if (menuOpen()) closeMenu(); else wkNewSession(e.currentTarget); } },
    h('span', { html: ICON.plus }), h('span', { class: 'wk-new-t' }, 'New session', h('small', { class: 'n' })));
  wkDesk = h('div', { class: 'wk-desk' });
  wkDock = h('nav', { class: 'wk-dock', 'aria-label': 'Sessions' }, h('ul', { class: 'wk-items' }), add);
  wkDock.querySelector('.wk-items').addEventListener('keydown', (e) => { // like a toolbar: the arrows go along it
    const all = WK.sessions.map((s) => wkDockButton(s.chat)), k = all.indexOf(document.activeElement);
    const to = { ArrowRight: k + 1, ArrowLeft: k - 1, Home: 0, End: all.length - 1 }[e.key];
    if (k < 0 || e.altKey || e.ctrlKey || e.metaKey || !all[to]) return;
    e.preventDefault();
    all[to].focus();
  });
  $('#topbar').after(h('section', { id: 'workspace', 'aria-label': 'Sessions', hidden: true },
    h('div', { class: 'wk-row' },
      h('div', { class: 'wk-main' },
        h('button', { id: 'wk-budget', type: 'button', hidden: true }),
        h('p', { id: 'wk-offline', role: 'status', hidden: true }),
        wkDesk),
      wkMakeSide()),
    wkDock,
    h('div', { id: 'wk-peek', role: 'tooltip', hidden: true })));
  $('#crumb').after(h('div', { id: 'wk-top', hidden: true },
    h('span', { class: 'wk-top-name' }, 'Sessions'),
    h('button', { type: 'button', id: 'wk-ticker', title: 'What happened last. Click for all of it', onclick: () => wkOpenSide('activity') }),
    h('span', { class: 'spacer' }),
    wkBtn({ id: 'wk-arrange', title: 'Arrange the windows', onclick: (e) => (menuOpen() ? closeMenu() : wkArrangeMenu(e.currentTarget)) }),
    wkBtn({ id: 'wk-mute', onclick: () => wkMute(S.ui.session_sound !== false) }),
    wkBtn({ id: 'wk-side-btn', title: 'Side panel (Ctrl+Shift+E)', onclick: () => wkOpenSide(WK.side ? '' : wkClashes() ? 'files' : 'session') })));
  $('#wk-side-btn').append(h('span', { html: ICON.layout }), h('span', { class: 'wk-clashes', hidden: true }));
  new ResizeObserver(() => wkMeasure()).observe(wkDesk);
  document.addEventListener('keydown', wkKeys);
  document.addEventListener('visibilitychange', () => { wkConnect(); wkLooked(); });
  // A browser keeps a page that was left, to have it back at once. With its stream it would keep one of
  // the few connections there are to this address.
  window.addEventListener('pagehide', () => { wkTellLayout(); wkDisconnect(); });
  window.addEventListener('pageshow', (e) => { if (e.persisted) wkConnect(); });
  window.addEventListener('focus', wkLooked);
  window.addEventListener('online', wkConnect);
  window.addEventListener('storage', (e) => { // turned on or off in another tab
    if (e.key === 'noesys.wk.mute' && e.newValue) { S.ui.session_sound = e.newValue === 'on'; wkDrawTop(); }
  });
  refreshBudget(); // it has a line here too
}

/// Take the size of the desk, and arrange the windows when it is another one.
function wkMeasure(arrange = true) {
  const w = wkDesk.clientWidth, h2 = wkDesk.clientHeight;
  if (!w || !h2 || (w === wkArea.w && h2 === wkArea.h)) return;
  wkArea = { w, h: h2 };
  if (arrange) wkArrange(false);
}

// --- news from the server

/// Bring everything up to date. `first`: the page was just opened, nothing has to move.
function wkDrawAll(first = false) {
  wkTidy();
  const chats = new Set(WK.sessions.map((s) => s.chat));
  for (const w of [...WK.wins.values()]) if (!chats.has(w.chat)) wkDropWindow(w);
  for (const s of WK.sessions) wkDrawTitle(WK.wins.get(s.chat) || wkMakeWindow(s.chat), s);
  const want = WK.ready && chats.has(wkWant) ? wkWant : null;
  if (want) { wkWant = null; WK.small.delete(want); wkUse(want); if (WK.big) WK.big = want; }
  wkDrawWelcome();
  wkDrawDock();
  wkArrange(!first);
  wkDrawSide();
  wkDrawTicker();
  wkDrawTop();
  wkDrawOnline();
  if (want) { wkFocus(); wkLooked(); }
}

/// The server says something new about a session.
function wkSessionNews(session) {
  const k = WK.sessions.findIndex((s) => s.chat === session.chat);
  if (k < 0) return;
  const was = WK.sessions[k];
  WK.sessions[k] = session;
  wkNewer(was, session);
  if (was.status !== session.status && S.view !== 'workspace') renderSidebar(); // here wkDrawItem marks the chat
  wkDrawSession(session.chat);
  if (WK.side === 'session' && wkNow.active === session.chat) wkDrawSide('session');
  wkConnect();
}

/// The list of sessions is another one than `before`. `tell`: also say which replies ended meanwhile.
function wkCompare(before, tell = false) {
  for (const was of before) {
    const s = wkSession(was.chat);
    if (!s) { wkOutdated(was.chat); continue; }
    wkNewer(was, s, tell);
    if (tell && s.outcome && !s.seen && !wkBusy(s) && s.outcome.turn !== (was.outcome || {}).turn) wkFinished({ chat: s.chat, turn: s.outcome.turn, outcome: s.outcome });
  }
}

/// What follows from what is new about a session. It is in the list already.
function wkNewer(was, session, tell = true) {
  const w = WK.wins.get(session.chat);
  if (session.status !== 'running') WK.doing.delete(session.chat);
  // A setting that was changed somewhere else counts in the window too.
  const c = w && w.view && w.state.chat;
  if (c) {
    const news = { title: session.name, model: session.model, agent: session.agent, mode: session.mode, cwd: session.cwd, permission_mode: session.permission_mode };
    const old = { ...was, title: was.name };
    const other = Object.keys(news).filter((f) => news[f] !== old[f] && news[f] !== c[f]);
    for (const f of other) c[f] = news[f];
    if (other.length) w.view.renderHeader();
  }
  // Something has to be allowed. A plan that is ready is announced as the end of its reply.
  if (session.status !== was.status && ['waiting', 'error', 'done'].includes(was.status)) wkOutdated(session.chat);
  if (tell && session.status === 'waiting' && wkBusy(session) && was.status !== 'waiting') wkAnnounce(session, 'waiting', 'wait ' + session.chat, session.why);
}

/// A session was opened or closed, or they have another order. One that somebody else opened
/// waits in the dock.
function wkSessionsNews(list) {
  const before = WK.sessions, had = new Set(before.map((s) => s.chat));
  for (const s of list) if (!had.has(s.chat)) { WK.small.add(s.chat); wkRunOf(s); }
  WK.sessions = list;
  wkDrawAll();
  wkCompare(before);
  renderSidebar();
  wkConnect();
}

/// Say that nothing new comes in at the moment, once a connection has broken.
function wkDrawOnline() {
  const el = $('#wk-offline');
  if (!el) return;
  const text = WK.online || !WK.id || !wkProblem ? '' : wkProblem + ' Trying again. The sessions go on working.';
  el.hidden = !text;
  if (el.textContent !== text) el.textContent = text;
}

// --- the top bar

function wkDrawTop() {
  if (!wkDesk) return;
  const sound = S.ui.session_sound !== false, mute = $('#wk-mute'), side = $('#wk-side-btn'), n = wkClashes();
  mute.innerHTML = sound ? ICON.sound : ICON.mute;
  mute.title = sound ? 'Sound when a session is done: on' : 'Sound when a session is done: off';
  mute.setAttribute('aria-label', 'Sound when a session is done');
  mute.setAttribute('aria-pressed', String(sound));
  side.classList.toggle('on', !!WK.side);
  side.setAttribute('aria-expanded', String(!!WK.side));
  const badge = side.querySelector('.wk-clashes');
  badge.hidden = !n || !!WK.side;
  badge.textContent = String(n);
  side.setAttribute('aria-label', 'Side panel' + (n ? `, ${plural(n, 'file')} changed by more than one session` : ''));
  wkDrawArranged();
  if (WK.open) wkDrawName();
}

/// The button that arranges the windows shows how they stand.
function wkDrawArranged() {
  const el = $('#wk-arrange'), key = wkNow.big || !wkNow.on.length ? 'c1' : wkNow.key;
  el.hidden = wkNarrow() || !WK.sessions.length;
  if (el.dataset.key === key) return;
  el.dataset.key = key;
  el.replaceChildren(wkThumb(key));
}

/// The name of the page: with how many sessions need somebody.
function wkDrawName() {
  const n = WK.sessions.filter((s) => s.status === 'waiting' || s.status === 'error').length;
  document.title = `${n ? `(${n}) ` : ''}${WK.project ? WK.project.name : projectName(WK.id)} · Sessions · Noesys`;
}

/// The last thing that happened, in one line.
function wkDrawTicker() {
  const el = $('#wk-ticker'), e = WK.feed.reduce((a, b) => (b.kind === 'told' || (a && wkLast(a) > wkLast(b)) ? a : b), null);
  if (!el) return;
  el.hidden = !e || !WK.sessions.length;
  if (!e) return;
  const text = wkEntryText(e), key = e.id + text;
  if (el.dataset.key === key) return;
  el.dataset.key = key;
  el.replaceChildren(h('span', { class: 'wk-tick' }, e.chat ? wkBadge(e, 'small', false) : null, h('b', {}, e.chat ? e.name : 'You'), h('span', {}, text)));
}

/// A small picture of an arrangement.
function wkThumb(key) {
  const { rects } = wkPlaces(key, wkShares(key), 480, 340);
  return h('span', { class: 'wk-thumb', 'aria-hidden': 'true' }, rects.map((r) => h('i', { style: `left:${r.x / 4.8}%;top:${r.y / 3.4}%;width:${r.w / 4.8}%;height:${r.h / 3.4}%` })));
}

/// Choose how the windows stand.
function wkArrangeMenu(anchor) {
  const n = wkNow.on.length, chosen = WK.pick[n], waiting = WK.sessions.length - n;
  const set = (key) => { closeMenu(); WK.big = null; if (key) WK.pick[n] = key; else delete WK.pick[n]; wkArrange(); wkFocus(); wkKeep(); };
  const tile = (key, label, k) => h('button', { type: 'button', class: 'wk-tile' + ((key ? chosen === key : !chosen) && !wkNow.big ? ' on' : ''), 'aria-pressed': String((key ? chosen === key : !chosen) && !wkNow.big), disabled: !!key && !wkSuits(key, n), title: key && !wkSuits(key, n) ? 'There is not enough room for it now' : null, onclick: () => set(key) }, wkThumb(k), h('span', {}, label));
  const best = n ? wkBest(n, wkArea.w, wkArea.h) : 'c1';
  menu(anchor, [
    { heading: n ? 'Arrange ' + plural(n, 'window') : 'No window is open' },
    n > 1 ? { el: h('div', { class: 'wk-tiles', role: 'group', 'aria-label': 'Arrangement' }, tile(null, 'Automatic', best), WK_LAYOUTS[n].map(([key, label]) => tile(key, label, key))) } : null,
    n > 1 ? { sep: true } : null,
    n > 1 && WK.shares[wkNow.key] ? { label: 'Usual sizes', icon: ICON.layout, run: () => { delete WK.shares[wkNow.key]; wkArrange(); wkKeep(); } } : null,
    waiting ? { label: 'Open all windows', sub: wkRoom(WK.sessions.length, wkArea.w, wkArea.h) < WK.sessions.length ? 'As many as there is room for' : '', icon: ICON.expand, run: () => { WK.small.clear(); WK.big = null; wkArrange(); wkFocus(); wkKeep(); } } : null,
    n > 1 ? { label: 'Only the active one', sub: 'The others go on, in the dock', icon: ICON.minus, run: () => { for (const c of wkNow.on) if (c !== wkNow.active) WK.small.add(c); wkArrange(); wkFocus(); wkKeep(); } } : null,
  ].filter(Boolean), { cls: 'wk-arrange-menu' });
}

// --- before there is a session

function wkDrawWelcome() {
  let el = wkDesk.querySelector('.wk-welcome');
  const want = !WK.id || WK.sessions.length ? '' : WK.ready ? 'team' : 'wait';
  if (!want) { if (el) el.remove(); return; }
  if (el && el.dataset.what === want) return;
  if (el) el.remove();
  if (want === 'wait') { wkDesk.append(h('div', { class: 'wk-welcome', 'data-what': 'wait' }, h('div', { class: 'typing', 'aria-label': 'Loading' }, h('i'), h('i'), h('i')))); return; }
  const team = WK_ROLES.map((r, k) => {
    const box = h('input', { type: 'checkbox', checked: k < 3 });
    return { r, box, el: h('label', { class: 'wk-role' }, box, wkBadge(r, '', false), h('span', {}, h('b', {}, r.name), h('small', {}, r.focus))) };
  });
  const start = h('button', { type: 'button', class: 'btn primary', onclick: async () => {
    const chosen = team.filter((t) => t.box.checked).map((t) => t.r), { id } = WK;
    start.disabled = true;
    // One after the other: the server gives each its place.
    for (const r of chosen) if (!(await wkCreate({ title: r.name, color: r.color, focus: r.focus }, false))) break;
    if (WK.id !== id) return; // the user went on to another project
    start.disabled = false;
    WK.small.clear();
    const first = WK.sessions[0];
    if (!first) return;
    wkUse(first.chat);
    wkMakeRoom();
    wkActivate(first.chat);
  } });
  const count = () => { const n = team.filter((t) => t.box.checked).length; start.textContent = n === 1 ? 'Start 1 session' : `Start ${n} sessions`; start.disabled = !n; };
  for (const t of team) t.box.onchange = count;
  count();
  wkDesk.append(h('div', { class: 'wk-welcome', 'data-what': 'team' }, h('div', { class: 'wk-welcome-in' },
    h('h1', {}, 'Several sessions, one project'),
    h('p', {}, `Give each part of the work to a session of its own, up to ${WK.limit} at the same time. Each has its own chat. They are told which files the others change and what they found, and they are warned before two of them change the same file.`),
    h('div', { class: 'wk-team', role: 'group', 'aria-label': 'Sessions to start with' }, team.map((t) => t.el)),
    h('div', { class: 'wk-welcome-go' }, start,
      h('button', { type: 'button', class: 'btn', onclick: (e) => wkNewSession(e.currentTarget) }, 'One of my own…'),
      h('button', { type: 'button', class: 'link-btn', onclick: () => wkOpenChat() }, 'Open an existing chat…')))));
}

// --- the ways in from the rest of the app

/// The card on a project's page that leads to its workspace.
function wkProjectCard(p) {
  const text = h('small', {}, `Up to ${WK.limit} chats work on this project at the same time and know what the others do.`), marks = h('span', { class: 'proj-marks' });
  api(`/api/projects/${p.id}/sessions`).then(({ sessions }) => {
    if (!sessions.length) return;
    const n = (...st) => sessions.filter((s) => st.includes(s.status)).length;
    const parts = [[n('running'), 'working'], [n('waiting'), 'waiting for you'], [n('error'), 'failed'], [n('done'), 'done']].filter(([k]) => k).map(([k, word]) => `${k} ${word}`);
    text.textContent = [plural(sessions.length, 'session'), ...parts].join(' · ');
    marks.append(...sessions.map((s) => wkBadge(s)));
  }, () => {}); // the link works without it
  return h('a', { class: 'proj-work', href: '#/w/' + p.id }, h('span', { class: 'proj-work-i', html: ICON.windows }), h('span', {}, h('b', {}, 'Multi-session workspace'), text), marks, h('span', { html: ICON.chev }));
}

/// Open a chat of a project as a session, if it isn't one already.
async function wkTakeIn(c) {
  const url = `/api/projects/${c.project}/sessions`;
  try {
    const { sessions } = await api(url);
    if (!sessions.some((s) => s.chat === c.id)) await api(url, { method: 'POST', body: { chat: c.id } });
  } catch (e) { toast(e.message, true); return; }
  location.hash = `#/w/${c.project}/${c.id}`;
}

// --- the keys

/// On a Mac the Option key writes signs such as [ and {: in a text they come first.
const wkWrites = (e) => /Mac/.test(navigator.platform) && !!e.target.closest('input, textarea');

function wkKeys(e) {
  if (!WK.open || e.isComposing || $('#modal-root').firstChild) return;
  if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && (e.key || '').toLowerCase() === 'e') { e.preventDefault(); wkOpenSide(WK.side ? '' : 'session'); return; }
  if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || e.getModifierState('AltGraph')) return;
  if (wkWrites(e) && !e.key.startsWith('Arrow')) return;
  const digit = /^Digit([1-9])$/.exec(e.code), { active } = wkNow;
  if (digit) {
    const s = WK.sessions[digit[1] - 1];
    if (!s) return;
    closeMenu();
    wkActivate(s.chat);
  } else if (e.key === 'ArrowUp' && active) wkToggleBig(active);
  else if (e.key === 'ArrowDown' && active && !e.target.closest('select')) wkMinimize(active);
  else if (e.code === 'KeyN') wkNewSession(wkDock.hidden ? wkDesk.querySelector('.wk-welcome-go') || wkDesk : wkDock.querySelector('.wk-new'));
  else return;
  e.preventDefault();
}

/// Esc stops the reply in the active window, like in a single chat. True when it did.
function wkStop() {
  const w = WK.wins.get(wkNow.active), at = document.activeElement;
  if (!w || !w.view || !w.seen || (at !== document.body && !w.el.contains(at)) || w.$('#stop').hidden) return false;
  w.$('#stop').click();
  return true;
}
