// The windows of the workspace: one for each session, with a chat view of its own (chat.js). They
// stand side by side as layout.js says, or one of them fills the room; the others wait in the
// dock. A window that can't be seen draws nothing. Its reply goes on, on the server.

const WK_NARROW = 700; // in less room than this there is one window at a time

let wkDesk = null; // the element that the windows stand in
let wkArea = { w: 0, h: 0 };

/// How things stand on the screen, worked out by wkArrange.
///   on  chats with a place on the desk, in its order; the largest one hides the rest when `big`
const wkNothing = () => ({ on: [], active: null, big: null, key: 'c1' });
let wkNow = wkNothing();

/// The UI scale: how many pixels of the screen one of the page is.
const wkZoom = (el) => el.getBoundingClientRect().width / el.offsetWidth || 1;

const wkNarrow = () => wkArea.w < WK_NARROW;
const wkCalm = matchMedia('(prefers-reduced-motion: reduce)');

/// The sessions whose windows there is room for, in the order of their places. When there is not
/// enough for all, those that were used last have it.
function wkOnDesk() {
  const open = WK.places.filter((c) => !WK.small.has(c));
  const n = wkNarrow() ? Math.min(1, open.length) : wkRoom(open.length, wkArea.w, wkArea.h);
  if (n === open.length) return open;
  const last = WK.used.filter((c) => open.includes(c)).slice(0, n);
  return open.filter((c) => last.includes(c));
}

/// Whether there is room for an arrangement of `n` windows.
const wkSuits = (key, n) => wkGood(wkFit(key, wkArea.w, wkArea.h), wkFit(wkBest(n, wkArea.w, wkArea.h), wkArea.w, wkArea.h));

/// The arrangement for `n` windows: the chosen one if it has room, else the usual one. The choice
/// is kept, for when there is more room again.
function wkLayoutFor(n) {
  const chosen = WK.pick[n];
  return WK_LAYOUTS[n].some(([key]) => key === chosen) && wkSuits(chosen, n) ? chosen : wkBest(n, wkArea.w, wkArea.h);
}

/// The shares of an arrangement: those that bars were dragged to, on the same terms.
function wkSharesFor(key) {
  const kept = wkCheckShares(key, WK.shares[key]), fit = (shares) => wkFit(key, wkArea.w, wkArea.h, WK_MIN, shares);
  return wkGood(fit(kept), fit(wkShares(key))) ? kept : wkShares(key);
}

// --- one window

/// The sign for a session's state, for the corner of its badge.
const wkSign = (status) => (WK_STATUS[status].icon ? h('i', { class: 'wk-sign ' + status, html: ICON[WK_STATUS[status].icon] }) : null);

/// The mark of a session: its colour and first letter, with the sign for its state.
function wkBadge(s, cls = '', sign = true) {
  const letter = [...s.name.trim()][0] || '?';
  return h('span', { class: `wk-badge wk-${WK_COLORS.includes(s.color) ? s.color : 'slate'} ${cls}`, 'aria-hidden': 'true' }, letter.toUpperCase(), sign ? wkSign(s.status) : null);
}

/// The window of a session. It has a chat view only once somebody has seen it.
function wkMakeWindow(chat) {
  const { root, $: find } = viewElements();
  const w = { chat, root, $: find, view: null, on: false, seen: false, failed: '', loading: true, size: '', end: true, edge: null, anim: null };
  // Of all that a chat has, a window shows the messages and the message box. The view still finds
  // the rest, such as the side panel, which side.js puts where it belongs.
  const box = find('#composer-wrap');
  find('#budget').remove();
  box.querySelector('.footnote').remove();
  root.replaceChildren(find('#messages'), box);
  const btn = (cls, icon, label, run) => h('button', { type: 'button', class: 'wk-btn ' + cls, html: ICON[icon], title: label, 'aria-label': label, onclick: run });
  w.badge = h('span', { class: 'wk-badge-slot' });
  w.name = h('h2', { class: 'wk-name' });
  w.says = h('span', { class: 'wk-says' });
  w.max = btn('max', 'expand', 'Maximize (Alt+Up)', () => wkToggleBig(chat));
  w.bar = h('header', { class: 'wk-bar' }, w.badge, h('div', { class: 'wk-title' }, w.name, w.says), find('#model-btn'),
    h('div', { class: 'wk-btns' },
      btn('opts', 'more', 'Session options', (e) => (menuOpen() ? closeMenu() : wkMenu(e.currentTarget, chat))),
      btn('min', 'minus', 'Minimize (Alt+Down)', () => wkMinimize(chat)), w.max,
      btn('close', 'x', 'Close session', () => wkClose(chat))));
  w.el = h('section', { class: 'wk-win', 'data-chat': chat, hidden: true }, w.bar, root);
  const touch = () => { if (wkNow.active !== chat) wkActivate(chat, { focus: false }); };
  // What is typed belongs to the window that was clicked, wherever in it: the cursor goes along.
  w.el.addEventListener('pointerdown', () => {
    touch();
    if (!w.el.contains(document.activeElement)) document.activeElement?.blur();
  }, true);
  w.el.addEventListener('click', () => { if (w.on && !menuOpen() && !w.el.contains(document.activeElement) && getSelection().isCollapsed) wkFocus(); });
  w.el.addEventListener('focusin', touch);
  w.bar.addEventListener('dblclick', (e) => { if (!e.target.closest('button') && !wkNarrow()) wkToggleBig(chat); });
  w.bar.addEventListener('contextmenu', (e) => { e.preventDefault(); wkMenu(w.bar.querySelector('.opts'), chat); });
  wkDragWindow(w);
  WK.wins.set(chat, w);
  wkDesk.append(w.el);
  return w;
}

/// Start the chat in a window: from now on it follows its session.
function wkStartView(w) {
  const s = wkSession(w.chat);
  w.state = viewState();
  // Enough to send a message before the chat is loaded: without it a new chat would be made.
  w.state.chat = { id: s.chat, title: s.name, model: s.model, agent: s.agent, mode: s.mode, cwd: s.cwd, permission_mode: s.permission_mode, project: WK.id };
  w.view = ChatView(w.state, w.$, {
    wire: wkWire,
    shown: () => WK.open && w.seen,
    pace: () => (wkNow.active === w.chat ? 0 : 150),
    page: (thread) => wkEmptyWindow(w, thread),
    header: (c) => w.root.classList.toggle('mode-chat', c.mode === 'chat'),
    panelOpen: () => WK.open && WK.side === 'session' && wkNow.active === w.chat,
    show: wkAdopt,
    opened() { w.loading = false; w.failed = ''; },
    lost(e) { w.loading = false; w.failed = e.message; w.view.renderThread(); },
  });
  w.view.applyLook();
  w.view.renderHeader();
  w.view.renderThread();
  w.view.openChat(w.chat);
}

/// What a window shows as long as there are no messages in it.
function wkEmptyWindow(w, thread) {
  const { items } = w.state, s = wkSession(w.chat);
  w.root.classList.toggle('is-empty', !items.length);
  if (items.length || !s) return false;
  if (w.failed) {
    thread.append(h('div', { class: 'wk-hello' }, h('p', {}, 'This session can\'t be loaded: ' + w.failed),
      h('button', { type: 'button', class: 'btn', onclick: () => { w.loading = true; w.failed = ''; w.view.renderThread(); w.view.openChat(w.chat); } }, 'Try again')));
    return true;
  }
  if (w.loading) { thread.append(h('div', { class: 'wk-hello' }, h('div', { class: 'typing', 'aria-label': 'Loading' }, h('i'), h('i'), h('i')))); return true; }
  const role = WK_ROLES.find((r) => r.name.toLowerCase() === s.name.trim().toLowerCase());
  const ask = role ? role.ask : ['Give me an overview of this project.', 'What did the other sessions do so far?'];
  const say = (text) => () => { const i = w.$('#input'); i.value = text; w.view.autoGrow(); i.focus(); };
  thread.append(h('div', { class: 'wk-hello' }, wkBadge(s, 'big', false), h('h3', {}, s.name),
    h('button', { type: 'button', class: 'wk-focus' + (s.focus ? '' : ' none'), title: 'Say what this session is for. The other sessions are told it too.', onclick: () => wkEditFocus(w.chat) },
      s.focus || 'Say what this session is for'),
    h('div', { class: 'wk-asks' }, ask.map((text) => h('button', { type: 'button', class: 'wk-ask', onclick: say(text) }, text)))));
  return true;
}

/// Bring the title of a window up to date.
function wkDrawTitle(w, s) {
  w.badge.replaceChildren(wkBadge(s));
  w.name.textContent = s.name;
  w.name.title = s.focus ? `${s.name}\n${s.focus}` : s.name;
  w.says.textContent = wkSays(s);
  w.says.className = 'wk-says ' + s.status;
  w.says.title = w.says.textContent;
  w.el.setAttribute('aria-label', `Session ${s.name}`);
  for (const c of WK_COLORS) w.el.classList.toggle('wk-' + c, c === s.color);
}

/// Something about a session changed: show it wherever it is shown.
function wkDrawSession(chat) {
  const s = wkSession(chat), w = WK.wins.get(chat);
  if (!s) return;
  if (w) wkDrawTitle(w, s);
  wkDrawItem(s);
  if (WK.open) wkDrawName();
}

// --- all of them

/// Remember where someone reads in a window, before it moves or goes: at the end, or what stands
/// at the upper edge. With another width the same place is at another height.
function wkHold(w) {
  const sc = w.$('#messages');
  if (!w.seen || w.el.hidden || !sc.clientHeight) return;
  w.end = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 90;
  if (w.end) return;
  const edge = sc.getBoundingClientRect().top, way = []; // the number of the message, of the paragraph in it, …
  let el = w.$('#thread');
  for (let k; (k = [...el.children].findIndex((x) => x.getBoundingClientRect().bottom > edge)) >= 0;) {
    way.push(k);
    el = el.children[k];
    if (el.offsetHeight < 160) break;
  }
  const r = el.getBoundingClientRect();
  w.edge = { way, into: (edge - r.top) / (r.height || 1) };
}

/// Show that place again.
function wkReturn(w, zoom) {
  const sc = w.$('#messages');
  if (w.end || !w.edge) { sc.scrollTop = sc.scrollHeight; return; }
  let el = w.$('#thread');
  for (const k of w.edge.way) { if (!el.children[k]) break; el = el.children[k]; }
  const r = el.getBoundingClientRect();
  sc.scrollTop += (r.top + r.height * w.edge.into - sc.getBoundingClientRect().top) / zoom;
}

/// The windows follow each other in the page as they do on the desk: that is the way Tab goes.
function wkOrder(on) {
  on.forEach((chat, k) => {
    const w = WK.wins.get(chat), at = wkDesk.children[k];
    if (at === w.el) return;
    if (wkDesk.moveBefore) { wkDesk.moveBefore(w.el, at); return; }
    const focus = w.el.contains(document.activeElement) ? document.activeElement : null, top = w.$('#messages').scrollTop;
    wkDesk.insertBefore(w.el, at); // this forgets both
    w.$('#messages').scrollTop = top;
    if (focus) focus.focus({ preventScroll: true });
  });
}

/// Put every window where it belongs. `move`: let it be seen how they get there. `hold`: look
/// where people read in them, else it is known already.
function wkArrange(move = true, hold = true) {
  if (!WK.open || !WK.ready || !wkArea.w) return;
  const on = wkOnDesk(), active = WK.used.find((c) => on.includes(c)) || null;
  if (on.length === 1 && WK.big === on[0] && !wkNarrow()) WK.big = null; // alone it fills the desk anyway
  const big = !wkNarrow() && on.length > 1 && WK.big && on.includes(WK.big) ? WK.big : null;
  const key = on.length ? wkLayoutFor(on.length) : 'c1';
  const { rects, bars } = on.length ? wkPlaces(key, wkSharesFor(key), wkArea.w, wkArea.h) : { rects: [], bars: [] };
  const other = wkNow.active !== active;
  move = move && !wkCalm.matches;
  wkOrder(on);

  // First look at all of them, then change them: each switch between the two costs a layout.
  const from = new Map();
  for (const w of WK.wins.values()) {
    if (hold) wkHold(w);
    if (!w.el.hidden) from.set(w, w.el.getBoundingClientRect());
  }
  const zoom = wkZoom(wkDesk);
  wkNow = { on, active, big, key };

  const changed = new Set(); // windows that come into view or have another size
  for (const w of WK.wins.values()) {
    const k = on.indexOf(w.chat), was = w.on, seen = w.seen;
    w.on = k >= 0;
    w.seen = w.on && (!big || big === w.chat);
    w.el.inert = !w.seen;
    w.el.classList.toggle('active', w.chat === active);
    w.el.classList.toggle('big', w.chat === big);
    w.el.classList.toggle('covered', w.on && !w.seen);
    if (!w.on) { if (was) wkLeaveDesk(w, move, zoom); continue; }
    const r = big === w.chat ? { x: 0, y: 0, w: wkArea.w, h: wkArea.h } : rects[k];
    w.el.hidden = false;
    w.el.classList.remove('leaving');
    if (!was && w.anim) { w.anim.cancel(); w.anim = null; } // it was on its way into the dock
    if (!seen || w.size !== r.w + 'x' + r.h) changed.add(w);
    w.size = r.w + 'x' + r.h;
    Object.assign(w.el.style, { left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
    const [icon, label] = big === w.chat ? ['shrink', 'Restore (Alt+Up)'] : ['expand', 'Maximize (Alt+Up)'];
    if (w.max.title !== label) { w.max.innerHTML = ICON[icon]; w.max.title = label; w.max.setAttribute('aria-label', label); }
  }
  wkDesk.classList.toggle('narrow', wkNarrow());
  wkDesk.classList.toggle('alone', on.length < 2);
  wkDrawBars(big || wkNarrow() ? [] : bars);
  wkDrawBare(on.length);

  // The active one first: it is the one that is waited for.
  for (const c of [active, ...on]) {
    const w = WK.wins.get(c);
    if (!w || !w.seen || !changed.delete(w)) continue;
    if (!w.view) wkStartView(w); else w.view.wake();
    wkReturn(w, zoom);
  }
  if (move) for (const w of WK.wins.values()) if (w.on) wkGlide(w, from.get(w), zoom);
  wkMarkDock();
  wkDrawArranged();
  if (other) wkDrawSide('session');
}

/// Let a window be seen on its way from where it was: from its old place, or out of the dock.
function wkGlide(w, was, zoom) {
  const now = w.el.getBoundingClientRect(), moving = w.anim && w.anim.playState === 'running';
  if (was && !moving && Math.abs(was.left - now.left) + Math.abs(was.top - now.top) + Math.abs(was.width - now.width) + Math.abs(was.height - now.height) < 2) return;
  if (w.anim) w.anim.cancel();
  const to = w.el.getBoundingClientRect(); // without the movement that was cancelled
  const start = was || wkDockRect(w.chat);
  const frames = start
    ? [{ transform: `translate(${(start.left - to.left) / zoom}px, ${(start.top - to.top) / zoom}px) scale(${start.width / to.width}, ${start.height / to.height})`, opacity: was ? 1 : .2 }, { transform: 'none', opacity: 1 }]
    : [{ transform: 'scale(.96)', opacity: 0 }, { transform: 'none', opacity: 1 }];
  w.anim = w.el.animate(frames, { duration: 240, easing: 'cubic-bezier(.2, .8, .2, 1)' });
}

/// A window leaves the desk, into the dock.
function wkLeaveDesk(w, move, zoom) {
  const item = move && wkDockRect(w.chat), was = w.el.getBoundingClientRect();
  if (w.anim) w.anim.cancel();
  w.anim = null;
  if (!item) { w.el.hidden = true; return; }
  w.el.classList.add('leaving');
  const to = w.el.getBoundingClientRect();
  const place = (r) => `translate(${(r.left - to.left) / zoom}px, ${(r.top - to.top) / zoom}px) scale(${r.width / to.width}, ${r.height / to.height})`;
  w.anim = w.el.animate([{ transform: place(was), opacity: 1 }, { transform: place(item), opacity: 0 }], { duration: 170, easing: 'cubic-bezier(.4, 0, 1, 1)', fill: 'forwards' });
  // This can come some time after the last picture of the movement, so the window stays as it is there.
  const { anim } = w;
  anim.onfinish = () => {
    if (!w.on) w.el.hidden = true; // it can be back already
    anim.cancel();
  };
}

/// A session is gone from the workspace: nothing of its window goes on.
function wkDropWindow(w) {
  if (w.view) w.view.dispose();
  if (w.anim) w.anim.cancel();
  WK.wins.delete(w.chat);
  if (!w.seen || !WK.open || wkCalm.matches) { w.el.remove(); return; }
  w.el.inert = true;
  w.el.classList.add('closed');
  setTimeout(() => w.el.remove(), 140);
}

/// Bring a session to the front: open its window if it waits in the dock. When a window fills
/// the desk, this one does now.
function wkActivate(chat, { focus = true } = {}) {
  if (!wkSession(chat)) return;
  wkWant = null;
  if (WK.big && !WK.small.has(WK.big)) WK.big = chat;
  WK.small.delete(chat);
  wkUse(chat);
  wkArrange();
  wkSeen(chat);
  wkHush(chat);
  if (focus) wkFocus();
  wkKeep();
}

/// Put the cursor into the message box of the active window. Not on a touch screen, where the
/// keyboard would come up, and not while a dialog is open.
function wkFocus() {
  const w = WK.wins.get(wkNow.active);
  if (w && WK.open && !matchMedia('(pointer: coarse)').matches && !$('#modal-root').firstChild) w.$('#input').focus({ preventScroll: true });
}

/// Minimize a session: it goes on, in the dock. The one used before is active then.
function wkMinimize(chat) {
  if (wkNarrow() || !wkNow.on.includes(chat)) return;
  const had = WK.wins.get(chat).el.contains(document.activeElement);
  WK.small.add(chat);
  wkArrange();
  if (had) { if (wkNow.active) wkFocus(); else wkDockButton(chat)?.focus(); }
  wkKeep();
}

/// Fill the desk with a window, or give the others their places back.
function wkToggleBig(chat) {
  if (wkNarrow() || (wkNow.on.length < 2 && !wkNow.big)) return;
  WK.big = wkNow.big === chat ? null : chat;
  WK.small.delete(chat);
  wkUse(chat);
  wkArrange();
  wkKeep();
}

/// Two windows change places.
function wkSwap(a, b) {
  WK.places = WK.places.map((c) => (c === a ? b : c === b ? a : c));
  wkArrange();
  wkKeep();
}

/// A new window shall not make all of them tiny: when there is no comfortable room for it, the
/// one that was used longest ago goes to the dock.
function wkMakeRoom() {
  if (!wkArea.w || wkNarrow()) return;
  const open = WK.used.filter((c) => !WK.small.has(c));
  const n = wkRoom(open.length, wkArea.w, wkArea.h, WK_COMFORT);
  for (const c of open.slice(Math.max(n, 1))) WK.small.add(c);
}

/// What the desk says when no window is on it.
function wkDrawBare(n) {
  let el = wkDesk.querySelector('.wk-bare');
  if (n || !WK.sessions.length) { if (el) el.remove(); return; }
  if (el) return;
  el = h('div', { class: 'wk-bare' }, h('b', {}, 'All sessions are in the dock'), h('span', {}, 'They go on working. Choose one below to open its window.'),
    h('button', { type: 'button', class: 'btn', onclick: () => { WK.small.clear(); wkMakeRoom(); wkArrange(); wkFocus(); wkKeep(); } }, 'Open the windows'));
  wkDesk.append(el);
}

// --- the bars between windows

const wkBars = new Map(); // 'group:at' → its element

function wkDrawBars(bars) {
  const ids = new Set(bars.map((b) => `${b.group}:${b.at}`));
  for (const [id, el] of wkBars) if (!ids.has(id)) { el.remove(); wkBars.delete(id); }
  for (const b of bars) {
    const id = `${b.group}:${b.at}`;
    let el = wkBars.get(id);
    if (!el) { wkBars.set(id, (el = wkMakeBar())); wkDesk.append(el); }
    el.spec = b;
    el.className = 'wk-split ' + (b.across ? 'col' : 'row');
    el.setAttribute('aria-orientation', b.across ? 'vertical' : 'horizontal');
    const shares = wkSharesFor(wkNow.key), list = b.group == null ? shares.o : shares.i[b.group];
    el.setAttribute('aria-valuenow', String(Math.round((list[b.at] / (list[b.at] + list[b.at + 1])) * 100)));
    Object.assign(el.style, { left: b.x + 'px', top: b.y + 'px', width: b.w + 'px', height: b.h + 'px' });
  }
}

function wkMakeBar() {
  const el = h('div', { role: 'separator', tabindex: '0', 'aria-valuemin': '0', 'aria-valuemax': '100', 'aria-label': 'Size of the windows', title: 'Drag to resize, double-click for the usual size' });
  const now = () => wkSharesFor(wkNow.key);
  /// Move the bar by so many pixels, seen from the shares `from`.
  const moveBy = (px, from) => {
    const { across, group } = el.spec, parts = (group == null ? from.o : from.i[group]).length;
    const length = (across ? wkArea.w : wkArea.h) - WK_GAP * (parts - 1);
    WK.shares[wkNow.key] = wkMoveBar(from, el.spec, px / length, WK_MIN[across ? 0 : 1] / length);
    wkArrange(false, false);
  };
  const hold = () => { for (const w of WK.wins.values()) wkHold(w); };
  el.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    e.preventDefault(); // the cursor stays where it is
    const from = now(), { key } = wkNow, kept = WK.shares[key], { across } = el.spec;
    const zoom = wkZoom(wkDesk);
    let by = 0, frame = 0;
    // A window can come or go meanwhile: then this bar is another one, or gone.
    const draw = () => { frame = 0; if (el.isConnected && wkNow.key === key) moveBy(by / zoom, from); };
    wkDrag(e, {
      slack: 1,
      cursor: across ? 'col' : 'row',
      start() {
        hold();
        el.classList.add('held');
        wkDesk.classList.add('sizing');
        return true;
      },
      move(ev, dx, dy) { by = across ? dx : dy; frame = frame || requestAnimationFrame(draw); },
      end(ok) {
        cancelAnimationFrame(frame);
        el.classList.remove('held');
        wkDesk.classList.remove('sizing');
        if (ok) draw();
        else {
          if (kept) WK.shares[key] = kept; else delete WK.shares[key];
          wkArrange(false, false);
        }
        wkKeep();
      },
    });
  });
  const usual = () => { delete WK.shares[wkNow.key]; wkArrange(); wkKeep(); };
  el.addEventListener('dblclick', usual);
  el.addEventListener('keydown', (e) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    const [less, more] = el.spec.across ? ['ArrowLeft', 'ArrowRight'] : ['ArrowUp', 'ArrowDown'];
    const step = e.shiftKey ? 80 : 16;
    hold();
    if (e.key === less) moveBy(-step, now());
    else if (e.key === more) moveBy(step, now());
    else if (e.key === 'Home') moveBy(-1e5, now());
    else if (e.key === 'End') moveBy(1e5, now());
    else if (e.key === 'Enter') usual();
    else return;
    e.preventDefault();
    wkKeep();
  });
  return el;
}

// --- moving a window

/// Follow the pointer from `e` on. `start` is called once it has really moved, and says no with
/// false; `end(ok)` when it was let go, or not ok when the movement was given up with Esc.
function wkDrag(e, { start, move, end, slack = 6, cursor = '' }) {
  const x0 = e.clientX, y0 = e.clientY, id = e.pointerId;
  let on = false;
  const onMove = (ev) => {
    if (ev.pointerId !== id) return;
    if (!on) {
      if (Math.hypot(ev.clientX - x0, ev.clientY - y0) < slack) return;
      if (start(ev) === false) { stop(false); return; }
      on = true;
      document.body.classList.add('wk-dragging');
      document.body.dataset.wkCursor = cursor;
    }
    ev.preventDefault();
    move(ev, ev.clientX - x0, ev.clientY - y0);
  };
  // The click that comes with letting go is not meant for what is under the pointer.
  const eat = (ev) => { ev.stopPropagation(); ev.preventDefault(); };
  const swallow = () => {
    window.addEventListener('click', eat, { capture: true, once: true });
    setTimeout(() => window.removeEventListener('click', eat, true), 50);
  };
  const later = (ev) => { // given up, but the button is still held
    for (const type of ['pointerup', 'pointercancel', 'pointerdown']) window.removeEventListener(type, later, true);
    if (ev.type === 'pointerup') swallow();
  };
  const stop = (ok, held = false) => {
    window.removeEventListener('pointermove', onMove);
    window.removeEventListener('pointerup', onUp);
    window.removeEventListener('pointercancel', onCancel);
    window.removeEventListener('keydown', onKey, true);
    document.body.classList.remove('wk-dragging');
    if (!on) return;
    on = false;
    end(ok);
    if (ok) swallow();
    else if (held) for (const type of ['pointerup', 'pointercancel', 'pointerdown']) window.addEventListener(type, later, true);
  };
  const onUp = (ev) => { if (ev.pointerId === id) stop(true); };
  const onCancel = (ev) => { if (ev.pointerId === id) stop(false); };
  const onKey = (ev) => { if (ev.key === 'Escape' && on) { ev.preventDefault(); ev.stopPropagation(); stop(false, true); } };
  window.addEventListener('pointermove', onMove);
  window.addEventListener('pointerup', onUp);
  window.addEventListener('pointercancel', onCancel);
  window.addEventListener('keydown', onKey, true);
}

/// Drag a window by its title onto another: they change places. The menu offers the same.
function wkDragWindow(w) {
  w.bar.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || e.target.closest('button') || wkNow.on.length < 2 || wkNow.big || wkNarrow()) return;
    let ghost, over = null;
    const zoom = wkZoom(wkDesk);
    const aim = (el) => {
      if (over === el) return;
      if (over) over.classList.remove('target');
      over = el;
      if (over) over.classList.add('target');
    };
    wkDrag(e, {
      start() {
        const s = wkSession(w.chat);
        if (!s) return false;
        ghost = h('div', { class: 'wk-ghost' }, wkBadge(s, '', false), s.name);
        document.body.append(ghost);
        w.el.classList.add('moved');
        return true;
      },
      move(ev) {
        ghost.style.transform = `translate(${ev.clientX / zoom + 12}px, ${ev.clientY / zoom + 10}px)`;
        const el = document.elementFromPoint(ev.clientX, ev.clientY)?.closest('.wk-win');
        aim(el && el !== w.el ? el : null);
      },
      end(ok) {
        const to = over && over.dataset.chat;
        aim(null);
        ghost.remove();
        w.el.classList.remove('moved');
        // Either of them can be closed by now, in another tab.
        if (ok && to && [w.chat, to].every((c) => wkNow.on.includes(c))) wkSwap(w.chat, to);
      },
    });
  });
}
