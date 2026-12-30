// The dock at the bottom of the workspace: a button for each session, whether its window is open
// or not, the menu of a session, and how one is made. Like a taskbar: a click opens a window or
// brings it to the front, a click on the active one minimizes it.

let wkDock = null; // the bar
const wkItems = new Map(); // chat → { el, button, badge, name, says }

const wkDockButton = (chat) => wkItems.get(chat)?.button;

/// Where the button of a session is on the screen, for windows that go there or come from there.
function wkDockRect(chat) {
  const el = wkDockButton(chat), r = el && el.getBoundingClientRect();
  return r && r.width ? r : null;
}

/// Bring all buttons up to date, in the order of the sessions.
function wkDrawDock() {
  if (!wkDock) return;
  const list = wkDock.querySelector('.wk-items'), chats = new Set(WK.sessions.map((s) => s.chat));
  for (const [chat, it] of wkItems) if (!chats.has(chat)) { it.el.remove(); wkItems.delete(chat); }
  for (const s of WK.sessions) { if (!wkItems.has(s.chat)) wkMakeItem(s.chat); wkDrawItem(s); }
  setKids(list, WK.sessions.map((s) => wkItems.get(s.chat).el));
  const n = WK.sessions.length, full = n >= WK.limit, add = wkDock.querySelector('.wk-new');
  add.setAttribute('aria-disabled', String(full));
  add.title = full ? wkFullText() : 'New session (Alt+N)';
  add.querySelector('.n').textContent = `${n} of ${WK.limit}`;
  wkDock.hidden = !n;
  wkMarkDock();
}

const wkFullText = () => `This project has its ${WK.limit} sessions. Close one to make room: its chat is kept.`;

function wkMakeItem(chat) {
  const badge = h('span', { class: 'wk-badge-slot' }), name = h('b', {}), says = h('small', {});
  const button = h('button', { type: 'button', class: 'wk-tab', 'aria-describedby': 'wk-peek',
    onclick: () => { wkPeek(null); if (wkNow.active === chat && !wkNarrow()) wkMinimize(chat); else wkActivate(chat); },
    oncontextmenu: (e) => { e.preventDefault(); wkPeek(null); wkMenu(button, chat, true); },
    onkeydown: (e) => { if (e.key === 'F2') { e.preventDefault(); wkRename(chat); } } }, badge, h('span', { class: 'wk-tab-t' }, name, says));
  const el = h('li', { class: 'wk-item', 'data-chat': chat }, button);
  // A closer look, while the pointer rests on it or the keyboard is there.
  let timer;
  const wait = (ms) => { clearTimeout(timer); timer = setTimeout(() => wkPeek(chat), ms); };
  const leave = () => { clearTimeout(timer); wkPeek(null); };
  button.addEventListener('pointerenter', (e) => { if (e.pointerType === 'mouse') wait(450); });
  button.addEventListener('pointerleave', leave);
  button.addEventListener('pointerdown', leave);
  button.addEventListener('focus', () => { if (button.matches(':focus-visible')) wait(150); });
  button.addEventListener('blur', leave);
  wkDragItem(el, button, chat);
  wkItems.set(chat, { el, button, badge, name, says });
}

function wkDrawItem(s) {
  const it = wkItems.get(s.chat);
  if (!it) return;
  const says = wkSays(s);
  if (it.shown !== [s.name, s.color, s.status].join()) { // not at each step: the sign turns
    it.shown = [s.name, s.color, s.status].join();
    it.badge.replaceChildren(wkBadge(s));
    it.name.textContent = s.name;
    wkMarkChats();
  }
  it.says.textContent = says || WK_STATUS.idle.word;
  for (const c of WK_COLORS) it.el.classList.toggle('wk-' + c, c === s.color);
  for (const st of Object.keys(WK_STATUS)) it.el.classList.toggle(st, st === s.status);
  wkMarkItem(s.chat);
  if (wkPeeked === s.chat) wkPeek(s.chat);
}

/// The list of chats in the sidebar says the same: which one is active, and which are at work.
function wkMarkChats() {
  if (S.view !== 'workspace') return;
  for (const a of $('#chat-list').querySelectorAll('.chat-item')) {
    const s = wkSession(a.dataset.chat), dot = a.querySelector('.busy-dot');
    a.classList.toggle('active', !!s && s.chat === wkNow.active);
    if (s && dot && s.status !== 'running') dot.remove();
    if (s && !dot && s.status === 'running') a.querySelector('.pin-btn').before(h('span', { class: 'busy-dot' }));
  }
}

/// Which windows are open, and which is the active one.
function wkMarkDock() {
  for (const chat of wkItems.keys()) wkMarkItem(chat);
  wkMarkChats();
}

function wkMarkItem(chat) {
  const it = wkItems.get(chat), s = wkSession(chat), open = wkNow.on.includes(chat), active = wkNow.active === chat;
  if (!s) return;
  it.el.classList.toggle('open', open);
  it.el.classList.toggle('active', active);
  if (active) it.button.setAttribute('aria-current', 'true'); else it.button.removeAttribute('aria-current');
  it.button.setAttribute('aria-label', `${s.name}. ${WK_STATUS[s.status].word}${wkBusy(s) && wkSays(s) !== WK_STATUS[s.status].word ? ': ' + wkSays(s) : ''}. ${active ? 'Active window' : open ? 'Window open' : 'Minimized'}`);
}

/// Drag a button to another place in the dock. The menu offers the same.
function wkDragItem(el, button, chat) {
  button.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || e.pointerType === 'touch' || WK.sessions.length < 2) return;
    let rects, from, to;
    const zoom = wkZoom(wkDock);
    const els = () => WK.sessions.map((s) => wkItems.get(s.chat).el);
    wkDrag(e, {
      start() {
        rects = els().map((x) => x.getBoundingClientRect());
        from = to = WK.sessions.findIndex((s) => s.chat === chat);
        el.classList.add('dragged');
        return from >= 0;
      },
      move(ev, dx) {
        const mid = rects[from].left + rects[from].width / 2 + dx, step = rects[from].width + 6 * zoom;
        to = rects.filter((r, k) => k !== from && r.left + r.width / 2 < mid).length;
        els().forEach((x, k) => {
          const by = k === from ? dx : k > from && k <= to ? -step : k < from && k >= to ? step : 0;
          x.style.transform = by ? `translateX(${by / zoom}px)` : '';
        });
      },
      end(ok) {
        for (const x of els()) x.style.transform = '';
        el.classList.remove('dragged');
        if (ok) wkReorder(chat, to);
      },
    });
  });
}

// --- a closer look at a session: what it was asked, what it does, how it ended

let wkPeeked = null;
function wkPeek(chat) {
  const card = $('#wk-peek'), s = chat && wkSession(chat), at = s && !menuOpen() && wkDockRect(chat);
  wkPeeked = at ? chat : null;
  card.hidden = !at;
  if (!at) { card.replaceChildren(); return; }
  const line = (label, text) => (text ? h('div', { class: 'wk-peek-l' }, h('span', {}, label), h('p', {}, text)) : null);
  const { outcome } = s;
  card.replaceChildren(...[
    h('div', { class: 'wk-peek-h' }, wkBadge(s), h('b', {}, s.name), h('span', { class: 'wk-says ' + s.status }, wkSays(s) || WK_STATUS.idle.word)),
    s.focus ? h('p', { class: 'wk-peek-f' }, s.focus) : null,
    line('Task', s.task),
    !wkBusy(s) && outcome ? line(outcome.kind === 'error' ? 'Error' : 'Answer', wkPlain(outcome.text)) : null,
    s.files ? line('Files', plural(s.files, 'file') + ' changed in its last reply') : null,
  ].filter(Boolean));
  const box = $('#workspace').getBoundingClientRect(), zoom = wkZoom($('#workspace'));
  const left = Math.max(8, Math.min((at.left + at.width / 2 - box.left) / zoom - card.offsetWidth / 2, box.width / zoom - card.offsetWidth - 8));
  Object.assign(card.style, { left: left + 'px', bottom: (box.bottom - at.top) / zoom + 8 + 'px' });
}

// --- the menu of a session

function wkMenu(anchor, chat, above = false) {
  const s = wkSession(chat), w = WK.wins.get(chat);
  if (!s) return;
  const at = WK.sessions.indexOf(s), open = wkNow.on.includes(chat), narrow = wkNarrow();
  const view = w && w.view, c = view ? view.current() : null;
  const others = wkNow.big || narrow ? [] : wkNow.on.filter((x) => x !== chat);
  const colors = h('div', { class: 'wk-swatches', role: 'group', 'aria-label': 'Color' }, wkSwatches(s.color, (color) => { closeMenu(); wkPatch(chat, { color }); }));
  menu(anchor, [
    { heading: s.name },
    { label: 'Rename', icon: ICON.edit, run: () => wkRename(chat) },
    { label: s.focus ? 'Change what it is for' : 'Say what it is for', icon: ICON.compass, run: () => wkEditFocus(chat) },
    { el: colors },
    { sep: true },
    ...(narrow ? [] : [
      open ? { label: 'Minimize', sub: 'It goes on working', icon: ICON.minus, run: () => wkMinimize(chat) } : { label: 'Open the window', icon: ICON.expand, run: () => wkActivate(chat) },
      open && wkNow.on.length > 1 ? { label: wkNow.big === chat ? 'Restore' : 'Maximize', icon: wkNow.big === chat ? ICON.shrink : ICON.expand, run: () => wkToggleBig(chat) } : null,
    ]),
    !open || !others.length ? null : others.length === 1 ? { label: 'Swap places with ' + wkSession(others[0]).name, icon: ICON.swap, run: () => wkSwap(chat, others[0]) }
      : { label: 'Swap places with…', icon: ICON.swap, run: () => menu(anchor, [{ heading: 'Swap places with' }, ...others.map((x) => ({ label: wkSession(x).name, icon: ICON.swap, run: () => wkSwap(chat, x) }))], { above }) },
    at > 0 ? { label: 'Move left in the dock', icon: ICON.left, run: () => wkReorder(chat, at - 1) } : null,
    at < WK.sessions.length - 1 ? { label: 'Move right in the dock', icon: ICON.chev, run: () => wkReorder(chat, at + 1) } : null,
    { sep: true },
    ...(c ? [
      { label: 'Model', sub: w.$('#model-label').textContent, icon: ICON.cube, run: () => view.modelPicker(anchor) }, // in a narrow window its button gives way to the name
      { el: h('div', { class: 'wk-mode' }, h('span', { html: ICON.bolt }), 'Mode', w.$('#mode-seg')) },
      w.state.items.length > 2 ? { label: 'Compact', sub: view.contextText() || 'Summarise the chat to free up context', icon: ICON.minus, run: () => view.compactChat(w.state.chat) } : null,
    ] : []),
    { label: 'Duplicate', sub: 'A new session that knows the same', icon: ICON.copy, run: () => wkDuplicate(chat) },
    { label: 'Export as Markdown', icon: ICON.down, run: () => exportChat(chat) },
    { label: 'Open on its own', sub: 'As a single chat', icon: ICON.chat, run: () => { location.hash = '#/c/' + chat; } },
    { sep: true },
    { label: 'Close session', sub: 'Its chat is kept', icon: ICON.x, run: () => wkClose(chat) },
  ].filter(Boolean), { cls: 'wk-menu', above });
}

/// The colours to choose from, as buttons.
const wkSwatches = (now, pick) => WK_COLORS.map((c) => h('button', { type: 'button', class: `wk-swatch wk-${c}` + (c === now ? ' on' : ''), title: c, 'aria-label': c, 'aria-pressed': String(c === now),
  html: c === now ? ICON.check : '', onclick: (e) => pick(c, e.currentTarget) }));

async function wkRename(chat) {
  const s = wkSession(chat);
  const name = s && await prompt2('Rename session', 'Name', s.name, 'Its chat gets the same name.');
  if (name && name.trim() && name.trim() !== s.name) wkPatch(chat, { title: name.trim() });
}

async function wkEditFocus(chat) {
  const s = wkSession(chat);
  const focus = s && await prompt2('What is ' + s.name + ' for?', 'It works on', s.focus, 'One line, such as "The settings page". The other sessions are told it, so that they stay out of each other\'s way.');
  if (focus == null || focus.trim() === s.focus) return;
  await wkPatch(chat, { focus: focus.trim() });
  const w = WK.wins.get(chat);
  if (w && w.view && !w.state.items.length) w.view.renderThread();
}

// --- making, opening and closing sessions

const wkFreeColor = () => WK_COLORS.find((c) => !WK.sessions.some((s) => s.color === c)) || WK_COLORS[0];
const wkFreeRoles = () => WK_ROLES.filter((r) => !WK.sessions.some((s) => s.name.toLowerCase() === r.name.toLowerCase()));

/// Make a session. Without `open` its window waits in the dock.
async function wkCreate(body, open = true) {
  if (WK.sessions.length >= WK.limit) { toast(wkFullText(), true); return null; }
  const { id } = WK;
  try {
    const { session } = await wkApi('sessions', 'POST', body);
    if (WK.id !== id) return null; // the user went on to another project
    if (!wkSession(session.chat)) { WK.sessions = [...WK.sessions, session]; wkRunOf(session); } // else the stream was faster
    wkTidy();
    WK.small.add(session.chat);
    wkDrawAll();
    if (open) {
      WK.small.delete(session.chat);
      wkUse(session.chat);
      wkMakeRoom();
      wkActivate(session.chat);
    }
    loadChats();
    return session;
  } catch (e) { toast(e.message, true); return null; }
}

/// The small form for a new session.
function wkNewSession(anchor) {
  if (WK.sessions.length >= WK.limit) { toast(wkFullText(), true); return; }
  const roles = wkFreeRoles(), first = roles[0];
  let color = first && !WK.sessions.some((s) => s.color === first.color) ? first.color : wkFreeColor();
  const name = h('input', { value: first ? first.name : 'Session ' + (WK.sessions.length + 1), maxlength: '100', id: 'wk-new-name', autocomplete: 'off' });
  const focus = h('input', { value: first ? first.focus : '', placeholder: 'Such as: the settings page', maxlength: '200', id: 'wk-new-focus', autocomplete: 'off' });
  const swatches = h('div', { class: 'wk-swatches', role: 'group', 'aria-label': 'Color' });
  const paint = () => swatches.replaceChildren(...wkSwatches(color, (c) => { color = c; paint(); swatches.querySelector('.on').focus(); }));
  const take = (r) => { name.value = r.name; focus.value = r.focus; if (!WK.sessions.some((s) => s.color === r.color)) color = r.color; paint(); name.focus(); name.select(); };
  // A focus that came with a suggested name goes when another name is typed.
  name.oninput = () => { if (WK_ROLES.some((r) => r.focus === focus.value && r.name !== name.value.trim())) focus.value = ''; };
  const form = h('form', { class: 'menu wk-form', role: 'dialog', 'aria-label': 'New session', onkeydown: (e) => { if (e.key === 'Escape') { e.stopPropagation(); closeMenu(); wkFocus(); } }, onsubmit: (e) => {
    e.preventDefault();
    closeMenu();
    wkCreate({ title: name.value.trim() || undefined, color, focus: focus.value.trim() });
  } },
    h('div', { class: 'field' }, h('label', { for: 'wk-new-name' }, 'Name'), name,
      roles.length > 1 ? h('div', { class: 'wk-chips' }, roles.map((r) => h('button', { type: 'button', class: 'pill-btn', onclick: () => take(r) }, r.name))) : null),
    h('div', { class: 'field' }, h('label', { for: 'wk-new-focus' }, 'What it is for'), focus, h('div', { class: 'help' }, 'The other sessions are told this.')),
    h('div', { class: 'field' }, h('span', { class: 'wk-label' }, 'Color'), swatches),
    h('div', { class: 'wk-form-end' },
      h('button', { type: 'button', class: 'link-btn', onclick: () => { closeMenu(); wkOpenChat(); } }, 'Open an existing chat…'),
      h('button', { type: 'submit', class: 'btn primary' }, 'Start session')));
  paint();
  popup(anchor, form, true);
  name.focus();
  name.select();
}

/// Choose a chat of the project that becomes a session.
async function wkOpenChat() {
  let chats;
  try { ({ chats } = await api('/api/projects/' + WK.id)); } catch (e) { toast(e.message, true); return; }
  const free = chats.filter((c) => !wkSession(c.id));
  const m = modal('Open a chat as a session', h('div', {},
    h('p', { style: 'margin-top:0' }, free.length ? 'It keeps its history and goes on where it was.' : 'Every chat of this project is open already.'),
    h('div', { class: 'move-list' }, free.map((c) => h('button', { type: 'button', class: 'st-action', onclick: () => { m.close(); wkCreate({ chat: c.id, color: wkFreeColor() }); } },
      h('span', { html: ICON.chat }), h('span', { class: 'wk-pick' }, h('b', {}, c.title), h('small', {}, 'Last message ' + relTime(c.updated))))))), { small: true });
}

/// A copy of a session, as a session of its own.
async function wkDuplicate(chat) {
  if (WK.sessions.length >= WK.limit) { toast(wkFullText(), true); return; }
  try { wkAdopt(await api(`/api/chats/${chat}/branch`, { method: 'POST', body: { index: null } })); } catch (e) { toast(e.message, true); }
}

/// A chat that was copied from one in a window: it opens beside it, if there is room for one more.
function wkAdopt(meta) {
  if (meta.project !== WK.id) { loadChats(); return; } // the user went on to another project
  if (WK.sessions.length < WK.limit) { wkCreate({ chat: meta.id, color: wkFreeColor() }); return; }
  loadChats();
  wkTell({ kind: 'info', title: 'The copy is in the sidebar', text: wkFullText(), action: ['Open it on its own', () => { location.hash = '#/c/' + meta.id; }] });
}

/// Close a session. Its chat is kept; what happens to a reply that still runs is up to the user.
async function wkClose(chat) {
  const s = wkSession(chat), w = WK.wins.get(chat);
  if (!s) return;
  const typed = w && w.view && (w.$('#input').value.trim() || w.state.attachments.length);
  const busy = wkBusy(s) || !!(w && w.view && w.state.busy); // a message that was sent just now counts too
  let stop = false;
  if (busy || typed) {
    const what = await wkAskClose(s, busy, typed);
    if (!what) return;
    stop = what === 'stop';
  }
  try {
    if (stop) await (w && w.view ? w.view.stop() : api(`/api/chats/${chat}/stop`, { method: 'POST' })).catch(() => {}); // it was over already
    else if (w && w.view) await w.view.arrived(); // a chat without a message is not kept
    const { kept } = await wkApi('sessions/' + chat, 'DELETE');
    WK.sessions = WK.sessions.filter((x) => x.chat !== chat);
    wkDrawAll();
    if (wkNow.active) wkFocus();
    if (kept) wkTell({ kind: 'info', session: s, title: `${s.name} is closed`, text: 'Its chat is still in the project.', action: ['Open again', () => wkCreate({ chat, color: s.color, focus: s.focus })] });
    loadChats();
  } catch (e) { toast(e.message, true); }
}

function wkAskClose(s, busy, typed) {
  return new Promise((resolve) => {
    const done = (v) => { resolve(v); m.close(); };
    const m = modal(`Close ${s.name}?`, h('div', {},
      h('p', { style: 'margin-top:0' }, busy ? 'It is still working. Its chat is kept either way, and you find the answer there.' : 'Its chat is kept.', typed ? ' The message you began to write is lost.' : ''),
      h('div', { class: 'modal-actions' },
        h('button', { type: 'button', class: 'btn', onclick: () => done(null) }, 'Cancel'),
        busy ? h('button', { type: 'button', class: 'btn danger', onclick: () => done('stop') }, 'Stop and close') : null,
        h('button', { type: 'button', class: 'btn primary', onclick: () => done('close') }, busy ? 'Close, let it finish' : 'Close'))), { small: true, onclose: () => resolve(null) });
    m.el.querySelector('.btn.primary').focus();
  });
}
