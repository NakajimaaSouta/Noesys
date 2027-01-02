// The user's own terminals: a panel below the chat, with a tab for each. The shells run in the
// server (src/terminal.rs). They go on when the panel is closed or the page is reloaded, and every
// window of Noesys shows the same ones.

const TE = {
  open: false,
  tall: 280, // pixels of the panel
  shell: '', // the one that was chosen last, for the next new terminal
  shells: [], // the ones there are on this computer: { id, name }
  list: [], // the terminals: { id, name, title, folder, over }
  id: null, // the one that is shown
  born: 0, // when the one that is drawn was started: its number could be given again
  screen: null, // its last state, without the lines: see `frame` in src/terminal/screen.rs
  link: null, // the stream it comes through
  size: '', // what the server was told last
  busy: false, // a new one is being started
};

const TE_ICON = '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="m7.5 9 3 3-3 3M13 15h4"/></svg>';
const TE_DOWN = '<svg viewBox="0 0 24 24"><path d="m7 10 5 5 5-5"/></svg>';

const teNow = () => TE.list.find((t) => t.id === TE.id) || null;
const teUrl = (id, what = '') => `/api/terminal/${id}${what}`;

/// What a tab is called. Two with the same name get their numbers.
function teName(t) {
  const name = t.title || t.name;
  return TE.list.some((o) => o !== t && (o.title || o.name) === name) ? `${name} (${t.id})` : name;
}

/// Make the panel, and the button that opens it.
function teMake() {
  try {
    const was = JSON.parse(localStorage.getItem('noesys.terminal')) || {};
    if (was.tall > 0) TE.tall = was.tall;
    TE.shell = str(was.shell);
    TE.back = !!was.open; // opened again when something still runs
  } catch { /* never opened */ }
  const btn = (icon, title, run, cls = '') => h('button', { type: 'button', class: 'icon-btn ' + cls, html: icon, title, 'aria-label': title, onclick: run });
  TE.split = h('div', { id: 'te-split', role: 'separator', 'aria-orientation': 'horizontal', 'aria-label': 'Height of the terminal', tabindex: 0, hidden: true });
  TE.tabs = h('div', { class: 'te-tabs', role: 'tablist', 'aria-label': 'Terminals', onkeydown: teTabKeys });
  TE.more = btn(TE_DOWN, 'Choose a shell', teShells, 'te-more');
  TE.box = h('section', { id: 'terminal', 'aria-label': 'Terminal', hidden: true },
    h('div', { class: 'te-strip' }, TE.tabs, btn(ICON.plus, 'New terminal (Ctrl+Shift+`)', () => teNew()), TE.more, h('div', { class: 'spacer' }),
      (TE.clip = btn(ICON.clip, 'Add what is selected, or the last lines, to your message', teAttach)),
      btn(ICON.x, 'Close the panel (Ctrl+`). What runs in it goes on', () => teShow(false))),
    teMakeView());
  $('#column').append(TE.split, TE.box);
  $('#terminal-btn').innerHTML = TE_ICON;
  $('#terminal-btn').onclick = () => teShow(!TE.open);
  teSplitter();
  teHear();
}

/// The app has started: show the terminals again that were there before the page was loaded anew.
async function teStart() {
  if (!TE.back) return;
  try {
    const { list } = await api('/api/terminal');
    if (list.length && !TE.open) teShow(true, false);
  } catch { /* then the button shows what is wrong */ }
}

const teKeep = () => localStorage.setItem('noesys.terminal', JSON.stringify({ open: TE.open, tall: TE.tall, shell: TE.shell }));

/// Open or close the panel. With nothing in it yet, a terminal is started.
async function teShow(on, focus = true) {
  const had = TE.box.contains(document.activeElement);
  TE.open = on;
  TE.box.hidden = TE.split.hidden = !on;
  const btn = $('#terminal-btn');
  btn.classList.toggle('on', on);
  btn.setAttribute('aria-expanded', String(on));
  teTall(TE.tall);
  teKeep();
  teFollow();
  if (!on) {
    if (had) (brBoxed()?.input || btn).focus({ preventScroll: true });
    return;
  }
  if (focus) teFocus();
  try {
    const { shells, list } = await api('/api/terminal');
    TE.shells = shells;
    teListed(list);
    if (!list.length && TE.open) await teNew();
  } catch (e) { teSay(`The terminal could not be opened: ${e.message}`); }
}

/// The folder that the user works in: of the session in front, the project, or the chat.
function teFolder() {
  const now = S.view === 'workspace' ? (WK.wins.get(wkNow.active)?.state?.chat || WK.project) : S.view === 'project' && S.project ? S.project.project : current();
  return (now && now.mode !== 'chat' && now.cwd) || (S.info && S.info.cwd) || '';
}

/// A new terminal, in the shell that was chosen last.
async function teNew(shell = TE.shell) {
  if (TE.busy) return;
  TE.busy = true;
  if (!TE.open) teShow(true).catch(() => {});
  try {
    const { id } = await api('/api/terminal', { method: 'POST', body: { shell, folder: teFolder(), ...teRoom(), light: teLight() } });
    if (shell !== TE.shell) { TE.shell = shell; teKeep(); }
    TE.id = id;
    teFollow();
    teFocus();
  } catch (e) { teSay(`The terminal could not be started: ${e.message}`); } finally { TE.busy = false; }
}

/// A problem: in the panel when nothing is shown there, else in passing.
function teSay(text) {
  if (TE.list.length) toast(text, true); else teNote(text);
}

function teNote(text) {
  TE.note.textContent = text;
  TE.note.hidden = !text;
}

/// The terminals as they are now. One whose shell has ended is gone by itself.
function teListed(list) {
  const was = TE.list.findIndex((t) => t.id === TE.id), had = TE.list.length;
  TE.list = list;
  if (!teNow() && !TE.busy) {
    TE.id = list.length ? list[Math.min(Math.max(was, 0), list.length - 1)].id : null;
    if (had && !list.length) { teShow(false); return; } // the last one was closed
    teFollow();
  }
  const now = teNow();
  if (now) teNote(now.over == null ? '' : `${now.name} ended at once, with code ${now.over}.`);
  teDrawTabs();
}

/// The tabs stay the same elements: some programs change their title all the time, also in the middle
/// of a click.
function teDrawTabs() {
  const focused = TE.tabs.contains(document.activeElement), had = new Map([...TE.tabs.children].map((el) => [el.te, el]));
  const all = TE.list.map((t) => {
    const on = t.id === TE.id, name = teName(t), ended = t.over != null, el = had.get(t.id) || teTab(t.id);
    el.className = 'te-tab' + (on ? ' on' : '') + (ended ? ' over' : '');
    el.tabIndex = on ? 0 : -1;
    el.title = `${name}\n${t.folder}${ended ? `\nEnded with code ${t.over}` : ''}`;
    el.setAttribute('aria-selected', String(on));
    el.firstChild.textContent = name;
    el.lastChild.setAttribute('aria-label', `End ${name}`);
    return el;
  });
  if (all.length !== had.size || all.some((el) => !el.isConnected)) TE.tabs.replaceChildren(...all);
  const on = TE.tabs.querySelector('.on');
  if (on) { on.scrollIntoView({ block: 'nearest', inline: 'nearest' }); if (focused) on.focus(); }
}

function teTab(id) {
  const el = h('div', { role: 'tab', onclick: () => tePick(id), onauxclick: (e) => { if (e.button === 1) teClose(id); } },
    h('span', { class: 'te-name' }),
    h('button', { type: 'button', class: 'te-x', html: ICON.x, title: 'End this terminal', tabindex: -1, onclick: (e) => { e.stopPropagation(); teClose(id); } }));
  el.te = id;
  return el;
}

function teTabKeys(e) {
  const k = TE.list.findIndex((t) => t.id === TE.id);
  const to = { ArrowLeft: k - 1, ArrowRight: k + 1, Home: 0, End: TE.list.length - 1 }[e.key];
  if (TE.list[to]) { e.preventDefault(); tePick(TE.list[to].id, false); } else if (e.key === 'Delete') teClose(TE.id);
  else if (e.key === 'Enter') teFocus();
}

function tePick(id, focus = true) {
  if (id !== TE.id) {
    TE.id = id;
    teDrawTabs();
    teFollow();
  }
  if (focus) teFocus();
}

const teClose = (id) => api(teUrl(id), { method: 'DELETE' }).catch((e) => toast(e.message, true));

/// The shells to choose from.
function teShells() {
  const usual = TE.shells.find((s) => s.id === TE.shell) || TE.shells[0];
  menu(TE.more, TE.shells.map((s) => ({ label: s.name, icon: TE_ICON, checked: s === usual, run: () => teNew(s.id) })), { above: true });
}

/// Put what is selected into the message, or else what the terminal shows last.
function teAttach() {
  const t = teNow();
  if (!t) { toast('Open a terminal first'); return; }
  const text = teSelected() || (TE.screen ? teText(200) : '');
  if (!text.trim()) { toast('This terminal is still empty'); return; }
  brAttach(new File([text], `Terminal ${t.id}.txt`, { type: 'text/plain' }));
}

// ------------------------------------------------------------------ its height

/// The chat above it keeps some room too.
function teTall(tall) {
  const most = $('#column').clientHeight - 200;
  TE.box.style.height = Math.max(96, Math.min(tall, most)) + 'px';
  // For the browser when it is over the chat: the terminal stays in view below it.
  document.documentElement.style.setProperty('--te-h', TE.open ? TE.box.offsetHeight + TE.split.offsetHeight + 'px' : '0px');
}

/// The bar above it: pulled with the mouse, moved with the arrows.
function teSplitter() {
  const ends = ['pointerup', 'pointercancel', 'lostpointercapture'];
  TE.split.addEventListener('pointerdown', (e) => {
    if (e.button) return;
    e.preventDefault();
    TE.split.setPointerCapture(e.pointerId);
    document.body.classList.add('te-pulled');
    const scale = +S.ui.ui_scale || 1, from = e.clientY, tall = TE.box.offsetHeight;
    const move = (ev) => { teTall(tall + (from - ev.clientY) / scale); };
    const end = () => {
      TE.split.removeEventListener('pointermove', move);
      for (const type of ends) TE.split.removeEventListener(type, end);
      document.body.classList.remove('te-pulled');
      TE.tall = TE.box.offsetHeight;
      teKeep();
    };
    TE.split.addEventListener('pointermove', move);
    for (const type of ends) TE.split.addEventListener(type, end);
  });
  TE.split.addEventListener('keydown', (e) => {
    const by = { ArrowUp: 24, ArrowDown: -24 }[e.key];
    if (!by) return;
    e.preventDefault();
    teTall(TE.box.offsetHeight + by);
    TE.tall = TE.box.offsetHeight;
    teKeep();
  });
  addEventListener('resize', () => { if (TE.open) teTall(TE.tall); });
}
