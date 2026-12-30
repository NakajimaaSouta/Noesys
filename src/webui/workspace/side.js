// The side panel of the workspace: what the active session has (the panel of its chat), what
// happened in all of them, and which files they changed. Sessions don't read each other's chats:
// what is written here is what they can know of each other (src/activity.rs).

const WK_TABS = [['session', 'Session'], ['activity', 'Activity'], ['files', 'Files']];
let wkSide = null; // the panel
let wkFeedKind = ''; // the filter of the feed: '' | 'note' | 'files' | 'conflict'
let wkFeedMax = 60;

const wkClashes = () => WK.files.filter((f) => f.clash).length;

/// Open the side panel on a tab, or close it.
function wkOpenSide(tab) {
  WK.side = tab;
  wkDrawSide();
  const w = WK.wins.get(wkNow.active);
  if (tab === 'session' && w && w.view) { w.view.fillPanel(); w.view.loadAgents(); }
  wkDrawTop();
  wkKeep();
}

/// Draw the panel. With `only`, just when that tab is the open one.
function wkDrawSide(only = null) {
  if (!wkSide || (only && only !== WK.side)) { if (only) wkDrawTop(); return; }
  const open = !!WK.side && WK.sessions.length > 0;
  wkSide.hidden = !open;
  $('#workspace').classList.toggle('has-side', open);
  if (!open) return;
  for (const b of wkSide.querySelectorAll('[role="tab"]')) {
    const on = b.dataset.tab === WK.side;
    b.classList.toggle('on', on);
    b.setAttribute('aria-selected', String(on));
    b.tabIndex = on ? 0 : -1;
  }
  const n = wkClashes(), badge = wkSide.querySelector('.wk-clashes');
  badge.hidden = !n;
  badge.textContent = String(n);
  badge.title = plural(n, 'file') + ' changed by more than one session';
  const body = wkSide.querySelector('.wk-side-body');
  body.setAttribute('aria-labelledby', 'wk-tab-' + WK.side);
  if (body.dataset.tab !== WK.side) { body.replaceChildren(); body.dataset.tab = WK.side; body.scrollTop = 0; }
  ({ session: wkDrawPanel, activity: wkDrawFeed, files: wkDrawFiles })[WK.side](body);
}

/// The parts of the side panel, made once.
function wkMakeSide() {
  const tab = ([k, label]) => h('button', { type: 'button', role: 'tab', id: 'wk-tab-' + k, 'data-tab': k, 'aria-controls': 'wk-side-body', onclick: () => wkOpenSide(k) }, label,
    k === 'files' ? h('span', { class: 'wk-clashes', hidden: true }) : null);
  const tabs = h('div', { class: 'wk-tabs', role: 'tablist', 'aria-label': 'Side panel', onkeydown: (e) => {
    const k = WK_TABS.findIndex(([t]) => t === WK.side), to = { ArrowRight: k + 1, ArrowLeft: k - 1 }[e.key];
    if (!WK_TABS[to]) return;
    e.preventDefault();
    wkOpenSide(WK_TABS[to][0]);
    $('#wk-tab-' + WK.side).focus();
  } }, WK_TABS.map(tab));
  wkSide = h('aside', { class: 'wk-side', 'aria-label': 'Side panel', hidden: true },
    h('div', { class: 'wk-side-head' }, tabs, h('button', { type: 'button', class: 'icon-btn sm', html: ICON.x, title: 'Close (Ctrl+Shift+E)', 'aria-label': 'Close the side panel', onclick: () => wkOpenSide('') })),
    h('div', { class: 'wk-side-body', id: 'wk-side-body', role: 'tabpanel' }));
  setInterval(() => { if (WK.open && WK.side && !document.hidden) wkTimes(); }, 30000); // nothing happened "just now" for an hour
  return wkSide;
}

/// When something happened, in words. The side panel keeps them up to date.
const wkTime = (ts) => h('time', { datetime: new Date(ts).toISOString(), title: new Date(ts).toLocaleString() }, relTime(ts));
const wkTimes = () => { for (const t of wkSide.querySelectorAll('time')) t.textContent = relTime(Date.parse(t.dateTime)); };

// --- the active session

function wkDrawPanel(body) {
  const w = WK.wins.get(wkNow.active), s = w && wkSession(w.chat);
  if (!s || !w.view) { body.replaceChildren(h('p', { class: 'wk-none' }, 'Open the window of a session to see more about it here.')); return; }
  const panel = w.$('#panel');
  if (body.lastChild !== panel || panel.hidden) { // a chat view empties it when it isn't on the screen
    body.replaceChildren(h('div', { class: 'wk-side-who' }), panel);
    w.view.fillPanel();
    w.view.loadAgents();
  }
  body.firstChild.replaceChildren(wkBadge(s), h('b', {}, s.name), h('span', { class: 'wk-says ' + s.status }, wkSays(s) || WK_STATUS.idle.word));
}

// --- what happened

/// Something new for the feed. An entry that grew (the files of a reply) takes its old place, and
/// one that was taken back goes.
function wkActivityNews(entry) {
  const k = WK.feed.findIndex((x) => x.id === entry.id);
  if (entry.removed) { if (k >= 0) WK.feed.splice(k, 1); }
  else if (k >= 0) WK.feed[k] = entry;
  else {
    WK.feed.push(entry);
    WK.feed.sort((a, b) => a.id - b.id); // the answer to a note can overtake the stream
    if (WK.feed.length > 500) WK.feed.shift();
  }
  wkDrawSide('activity');
  wkDrawTicker();
}

/// When the last part of an entry happened.
const wkLast = (e) => Math.max(e.at, ...(e.files || []).map((f) => f.at || 0));

/// What a reply did to files, those it changed last first. A click on one shows the changes.
function wkEntryFiles(e) {
  const some = [...e.files].sort((a, b) => (b.at || 0) - (a.at || 0)).slice(0, 3), n = e.files.length + (e.more || 0);
  const link = (title, run, text) => h('button', { type: 'button', class: 'link-btn', title, onclick: run }, text);
  const show = (f) => { const known = WK.files.find((x) => x.path === f.path); if (known) wkShowFile(known); else wkOpenSide('files'); };
  return [n === 1 ? some[0].change + ' ' : `changed ${n} files: `, ...some.flatMap((f, k) => [k ? ', ' : '', link(f.path, () => show(f), baseName(f.path))]),
    ...(n > some.length ? [' and ', link('Show all files', () => wkOpenSide('files'), `${n - some.length} more`)] : [])];
}

/// The entry in one sentence, without the name of the session.
function wkEntryText(e) {
  switch (e.kind) {
    case 'opened': return 'was opened';
    case 'closed': return 'was closed';
    case 'started': return 'works on: ' + e.task;
    case 'finished': return { done: 'is done', error: 'failed', stopped: 'was stopped', plan: 'has a plan ready' }[e.outcome] + (e.text && e.outcome !== 'stopped' ? ': ' + wkPlain(e.text) : '');
    case 'files': return h('span', {}, wkEntryFiles(e)).textContent;
    case 'note': return (e.to ? `to ${e.to_name}: ` : '') + e.text;
    case 'conflict': return e.text || `changed ${baseName(e.path)}, which ${e.with_name} changed too`;
    case 'told': return 'was told what the others did';
    default: return e.text || '';
  }
}

const WK_ENTRY_ICON = { opened: 'plus', closed: 'x', started: 'bolt', finished: 'check', files: 'file', note: 'note', conflict: 'warn', told: 'eye' };
const WK_TOPICS = { decision: 'Decision', finding: 'Finding', warning: 'Warning', info: 'Note' };

function wkEntry(e) {
  const bad = e.outcome === 'error' ? ' failed' : e.kind === 'conflict' || e.topic === 'warning' ? ' bad' : '';
  const text = e.kind === 'files' ? wkEntryFiles(e) : wkEntryText(e), long = e.kind === 'told' ? e.text : '';
  return h('li', { class: `wk-entry ${e.kind}` + bad },
    e.chat ? wkBadge(e, 'small', false) : h('span', { class: 'wk-badge small wk-you', 'aria-hidden': 'true', html: ICON.user }),
    h('div', { class: 'wk-entry-t' },
      h('p', {}, h('b', {}, e.chat ? e.name : 'You'), ' ', e.kind === 'note' ? h('span', { class: 'badge' }, WK_TOPICS[e.topic] || 'Note') : null, e.kind === 'note' ? ' ' : null, text),
      long ? h('details', {}, h('summary', {}, 'What it was told'), h('pre', {}, long)) : null,
      h('div', { class: 'wk-entry-end' }, wkTime(wkLast(e)),
        e.kind === 'note' && !e.chat ? h('button', { type: 'button', class: 'link-btn', title: 'Sessions that were told it already hear with their next message that it no longer counts', onclick: () => wkTakeBack(e) }, 'Take back') : null)),
    h('span', { class: 'wk-entry-i', 'aria-hidden': 'true', html: ICON[{ error: 'x', plan: 'note', stopped: 'minus' }[e.outcome] || WK_ENTRY_ICON[e.kind]] || '' }));
}

/// Take a note of the user back. Its text goes into the box when that is empty, to write it anew.
async function wkTakeBack(e) {
  try { await wkApi('sessions-notes/' + e.id, 'DELETE'); } catch (x) { toast(x.message, true); return; }
  wkActivityNews({ ...e, removed: true });
  const box = wkSide.querySelector('.wk-tell textarea');
  if (!box) return;
  if (!box.value) box.value = e.text;
  box.focus();
}

/// The lines of the feed. One stays as long as its entry is the same, with what is open, selected or focused in it.
const wkLines = new WeakMap();

function wkDrawFeed(body) {
  if (!body.firstChild) {
    const kinds = [['', 'All'], ['note', 'Notes'], ['files', 'Files'], ['conflict', 'Conflicts']];
    const to = h('select', { class: 'st-select', 'aria-label': 'Who is told' });
    const text = h('textarea', { rows: '2', placeholder: 'Tell the sessions something, such as a decision', 'aria-label': 'Message to the sessions', maxlength: '2000' });
    const send = async (e) => {
      e.preventDefault();
      if (!text.value.trim()) { text.focus(); return; }
      const v = text.value;
      text.value = '';
      try { const { entry } = await wkApi('sessions-notes', 'POST', { text: v.trim(), ...(to.value ? { to: to.value } : {}) }); wkActivityNews(entry); } catch (x) { toast(x.message, true); if (!text.value) text.value = v; }
    };
    text.onkeydown = (e) => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); text.form.requestSubmit(); } };
    body.append(
      h('form', { class: 'wk-tell', onsubmit: send }, text,
        h('div', { class: 'wk-tell-row' }, to, h('button', { type: 'submit', class: 'btn primary' }, 'Tell them')),
        h('p', { class: 'wk-help' }, 'They read it before their next step. It doesn\'t start a reply.')),
      h('div', { class: 'wk-kinds', role: 'group', 'aria-label': 'Show' }, kinds.map(([k, label]) => h('button', { type: 'button', class: 'pill-btn', 'data-kind': k, onclick: () => { wkFeedKind = k; wkFeedMax = 60; wkDrawSide('activity'); } }, label))),
      h('ol', { class: 'wk-feed' }), h('p', { class: 'wk-none' }), h('button', { type: 'button', class: 'btn wk-more', onclick: () => { wkFeedMax += 100; wkDrawSide('activity'); } }, 'Show earlier'));
  }
  const to = body.querySelector('select'), chosen = to.value;
  to.replaceChildren(h('option', { value: '' }, 'All sessions'), ...WK.sessions.map((s) => h('option', { value: s.chat }, 'Only ' + s.name)));
  to.value = WK.sessions.some((s) => s.chat === chosen) ? chosen : '';
  for (const b of body.querySelectorAll('[data-kind]')) { const on = b.dataset.kind === wkFeedKind; b.classList.toggle('on', on); b.setAttribute('aria-pressed', String(on)); }
  const list = WK.feed.filter((e) => !wkFeedKind || e.kind === wkFeedKind).reverse();
  const feed = body.querySelector('.wk-feed'), none = body.querySelector('p.wk-none');
  const open = new Set([...feed.querySelectorAll('details[open]')].map((d) => d.closest('li').dataset.id));
  setKids(feed, list.slice(0, wkFeedMax).map((e) => {
    let li = wkLines.get(e);
    if (li) return li;
    wkLines.set(e, (li = wkEntry(e)));
    li.dataset.id = String(e.id);
    if (open.has(li.dataset.id)) li.querySelector('details').open = true; // after a new connection it is told again
    return li;
  }));
  wkTimes();
  none.hidden = !!list.length;
  none.textContent = { '': 'Nothing happened yet. Here you see what each session does, and what they are told about each other.', note: 'No notes yet. Sessions leave them when they decide or find something the others need.',
    files: 'No session changed a file yet.', conflict: 'No conflicts. When two sessions work on the same file, it shows here.' }[wkFeedKind];
  body.querySelector('.wk-more').hidden = list.length <= wkFeedMax;
}

// --- files

function wkDrawFiles(body) {
  const files = [...WK.files].sort((a, b) => b.clash - a.clash || b.at - a.at);
  if (!files.length) { body.replaceChildren(h('p', { class: 'wk-none' }, 'No session changed a file yet. When two of them change the same file, it is marked here.')); return; }
  const focused = document.activeElement?.dataset?.file;
  body.replaceChildren(h('ul', { class: 'wk-files' }, files.map((f) => h('li', {},
    h('button', { type: 'button', class: 'wk-file' + (f.clash ? ' clash' : ''), 'data-file': f.path, onclick: () => wkShowFile(f), title: f.path },
      h('span', { class: 'wk-file-t' }, h('b', {}, baseName(f.path)), h('small', {}, h('bdi', {}, f.path))),
      h('span', { class: 'wk-file-by' }, f.by.slice(0, 3).map((b) => wkBadge(b, 'small', false))),
      h('small', { class: 'wk-file-n' }, f.clash ? h('span', { class: 'wk-clash', html: ICON.warn + '<span>Changed by ' + (f.by.length > 1 ? plural(f.by.length, 'session') : 'another session too') + '</span>' })
        : f.change + ' by ' + (f.by[0] ? f.by[0].name : 'a session'), ' · ', wkTime(f.at)))))));
  if (focused) body.querySelector(`[data-file="${CSS.escape(focused)}"]`)?.focus();
}

/// What each session did to a file.
async function wkShowFile(f) {
  const box = h('div', {}, h('div', { class: 'typing', 'aria-label': 'Loading' }, h('i'), h('i'), h('i')));
  modal(baseName(f.path), box).el.classList.add('diff-modal');
  // Each chat says where a file is from its own folder, and here it is said from the project's.
  const full = (path, from) => (/^([a-z]:|[\\/])/i.test(path) ? path : from + '/' + path).replace(/[\\/]+/g, '/');
  const want = full(f.path, WK.project.cwd);
  const parts = await Promise.all(f.by.map(async (b) => {
    let found, problem = '';
    try {
      const { files, cwd } = await api(`/api/chats/${b.chat}/diff`);
      found = files.find((x) => full(x.path, cwd) === want) || files.find((x) => full(x.path, cwd).toLowerCase() === want.toLowerCase());
    } catch (e) { problem = e.message; }
    const head = h('div', { class: 'wk-diff-who' }, wkBadge(b, 'small', false), h('b', {}, b.name), h('span', { class: 'muted small' }, relTime(b.at)), h('span', { class: 'spacer' }), found ? h('span', { class: 'df-n' }, ...plusMinus(found)) : null);
    const body = found && !found.note ? diffLines(found)
      : h('p', { class: 'df-note' }, problem || (found ? found.note : 'It changed the file, but nothing of that is left in it, or the change was taken back.'));
    return h('section', { class: 'df-file' }, head, body);
  }));
  box.replaceChildren(h('p', { class: 'small muted', style: 'margin:0 0 10px' }, f.path + (f.clash ? '. More than one session changed this file: check that the changes fit together.' : '')), ...parts);
}
