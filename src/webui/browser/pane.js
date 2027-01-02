// The built-in browser: a pane beside the chat, with tabs of its own. Only the app on Windows has
// it (src/browser/view.rs).
//
// The web pages are no part of this page. Each is a window of the system, which the app lays over
// the room that is left for it here. So this page says where that room is, and where a menu or a
// notice lies over it: there, the window gets a hole. Under a dialog the window goes away, and a
// picture of the tab takes its place.

/// Is there a browser in this app?
const BR_HAS = !!window.__NOESYS_BROWSER__;

/// What Settings → Browser starts with. The app reads the same (Settings in src/browser.rs).
const BR_USUAL = { engine: 'google', links: 'here', restore: true, strict: false, passwords: false, agent: true, show: true, share: false };

const BR = {
  open: false,
  wide: false, // the user wants it over the chat, not beside it
  part: 0.55, // of the room that the chat and the browser share
  tabs: [], // as the app has them: { id, url, title, loading, back, forward, audio, muted, zoom, chat, lent, busy, dead }
  active: null,
  closed: false, // there is a closed tab to open again
  icons: new Map(), // the icons of the tabs, by id
  page: '', // 'history': shown in place of the tab
  known: { bookmarks: [], often: [], engines: [], icons: {} }, // what the app remembers, see pages.js
  inside: false, // the keyboard is in a web page
  promised: false, // it goes there as soon as the page can be seen
  room: '', // what the app was told last
  covered: false, // by a dialog: the tab is away, and its picture is here
  shut: null, // the reply during which the user closed the pane: { chat, turn }
};

const brSay = (what, more = {}) => window.ipc?.postMessage(JSON.stringify({ do: what, ...more }));
const brSet = (k) => ({ ...BR_USUAL, ...S.ui.browser })[k];
const brTab = (id = BR.active) => BR.tabs.find((t) => t.id === id) || null;

/// An address as it is read: without "https://www." and the "/" at the end.
function brShort(url) {
  let s = String(url || '').replace(/^https?:\/\/(www\.)?/i, '').replace(/^file:\/\/\//i, '').replace(/\/$/, '');
  try { s = decodeURI(s); } catch { /* not UTF-8 */ }
  return s;
}

/// Ask the app for something that comes back as { got: { n, … } }.
const brAsks = new Map();
let brAsked = 0;
function brGet(what, more = {}, seconds = 30) {
  return new Promise((resolve, reject) => {
    const n = ++brAsked;
    const timer = setTimeout(() => { brAsks.delete(n); reject(new Error('the page does not answer')); }, seconds * 1000);
    brAsks.set(n, (got) => { clearTimeout(timer); brAsks.delete(n); if (got.error) reject(new Error(got.error)); else resolve(got); });
    brSay(what, { ...more, n });
  });
}

// ------------------------------------------------------------------ the pane

/// Make the pane. It is empty until it is opened for the first time.
function brMake() {
  const btn = $('#browser-btn');
  btn.hidden = !BR_HAS;
  if (!BR_HAS) return;
  btn.onclick = () => brShow(!BR.open);
  try {
    const was = JSON.parse(localStorage.getItem('noesys.browser')) || {};
    BR.wide = !!was.wide;
    if (was.part > 0.1 && was.part < 0.9) BR.part = was.part;
    BR.back = !!was.open; // opened again once the tabs are known
  } catch { /* never opened */ }
  BR.view = h('div', { class: 'br-view', role: 'tabpanel', 'aria-label': 'Web page' },
    (BR.still = h('img', { class: 'br-still', alt: '', hidden: true })), (BR.sheet = h('div', { class: 'br-sheet', hidden: true })));
  BR.note = h('div', { class: 'br-note', role: 'status', hidden: true });
  BR.split = h('div', { id: 'br-split', role: 'separator', 'aria-orientation': 'vertical', 'aria-label': 'Width of the browser', tabindex: 0, hidden: true });
  BR.box = h('section', { id: 'browser', 'aria-label': 'Browser', tabindex: -1, hidden: true }, brMakeStrip(), brMakeBar(), BR.note, BR.view);
  $('#app').append(BR.split, BR.box);
  brSplitter();
  BR.box.addEventListener('keydown', brPaneKeys);
  document.addEventListener('keydown', brKeys);
  document.addEventListener('click', brLink);
  document.addEventListener('auxclick', brLink);
  brWatch();
  window.__noesysBrowser = brHear;
}

/// The settings are there: tell the app that this page is, and how it looks.
function brStart() {
  if (!BR_HAS) return;
  brLook();
  brSay('hello');
}

/// Open or close the pane. The tabs stay, with what is written or playing in them.
function brShow(on, empty = true) {
  if (!BR_HAS || on === BR.open) return;
  BR.open = on;
  const chat = brChatShown();
  BR.shut = !on && chat ? { chat, turn: brTurn(chat) } : null;
  BR.box.hidden = BR.split.hidden = !on;
  // The buttons of the window are in its corner, whoever that belongs to.
  (on ? BR.strip : $('#topbar')).append($('#win-controls'));
  const btn = $('#browser-btn');
  btn.classList.toggle('on', on);
  btn.setAttribute('aria-expanded', String(on));
  if (on) {
    if (empty && !BR.tabs.length) { brSay('new'); BR.wants = true; }
    brLoad();
  } else {
    BR.page = '';
    closeMenu();
    brDropShut();
  }
  brKeep();
  brFit();
  brDraw();
  brCheck();
}

const brKeep = () => localStorage.setItem('noesys.browser', JSON.stringify({ open: BR.open, wide: BR.wide, part: BR.part }));

/// Over the chat instead of beside it, and back.
function brWide(on) {
  BR.wide = on;
  brKeep();
  brFit();
}

/// Beside the chat there must be room for both; else the browser lies over it.
function brFit() {
  if (!BR.box) return;
  const c = document.body.classList;
  const side = c.contains('sb-closed') || innerWidth <= 860 ? 0 : 260;
  BR.tight = innerWidth / (+S.ui.ui_scale || 1) - side < 700;
  const over = BR.open && (BR.wide || BR.tight);
  c.toggle('br-here', BR.open);
  c.toggle('br-over', over);
  $('#main').inert = over;
  BR.box.style.setProperty('--br-grow', BR.part / (1 - BR.part));
  BR.split.setAttribute('aria-valuenow', Math.round(BR.part * 100));
  BR.size.hidden = BR.tight;
  BR.size.title = over ? 'Show the chat beside it' : 'Over the whole window';
  BR.size.setAttribute('aria-label', BR.size.title);
  BR.size.innerHTML = over ? BR_SMALL : BR_LARGE;
  brSqueeze();
}

/// With the browser beside it, the chat is narrower than the window says: what has no room next to
/// it lies over it, as in a small window.
function brSqueeze() {
  const main = $('#main'), width = BR.open ? BR.box.offsetWidth + 'px' : '';
  if (document.documentElement.style.getPropertyValue('--br-w') !== width) document.documentElement.style.setProperty('--br-w', width);
  const narrow = BR.open && !document.body.classList.contains('br-over') && main.clientWidth < 840;
  if (main.classList.contains('narrow') === narrow) return;
  main.classList.toggle('narrow', narrow);
  fitPanel();
}

/// The bar between chat and browser: pulled with the mouse, moved with the arrows.
function brSplitter() {
  const set = (part) => { BR.part = Math.min(0.8, Math.max(0.25, part)); brFit(); };
  BR.split.addEventListener('pointerdown', (e) => {
    if (e.button) return;
    e.preventDefault();
    BR.split.setPointerCapture(e.pointerId);
    document.body.classList.add('br-pulled');
    const left = $('#main').getBoundingClientRect().left, all = BR.box.getBoundingClientRect().right - left;
    const grip = e.clientX - BR.split.getBoundingClientRect().left;
    const move = (ev) => set(1 - (ev.clientX - grip - left) / all);
    const end = () => {
      BR.split.removeEventListener('pointermove', move);
      for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) BR.split.removeEventListener(type, end);
      document.body.classList.remove('br-pulled');
      brKeep();
    };
    BR.split.addEventListener('pointermove', move);
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) BR.split.addEventListener(type, end);
  });
  BR.split.addEventListener('dblclick', () => { set(0.55); brKeep(); });
  BR.split.addEventListener('keydown', (e) => {
    const by = { ArrowLeft: 0.03, ArrowRight: -0.03 }[e.key];
    if (!by) return;
    e.preventDefault();
    set(BR.part + by);
    brKeep();
  });
}

// ------------------------------------------------------------------ the room for the tab

/// What can lie over a web page, apart from dialogs.
const BR_OVER = '#menu-root > *, #toast.show, #wk-notices > *, .br-drop, #pn-detail, .wk-ghost';

/// Does something cover the whole window?
const brCovers = () => !!$('#modal-root').firstElementChild || !!$('.welcome') || getComputedStyle($('#scrim')).display !== 'none';

/// Is there a web page to be seen, and no page of ours in its place?
function brShows() {
  const t = brTab();
  return BR.open && !BR.page && !!t && !!t.url && !t.dead;
}

/// The room in pixels of the screen, with the places where something else is in front.
function brRoom() {
  if (!brShows() || BR.covered) return null;
  const k = devicePixelRatio, r = BR.view.getBoundingClientRect();
  const x = Math.round(r.left * k), y = Math.round(r.top * k);
  const room = { x, y, w: Math.round(r.right * k) - x, h: Math.round(r.bottom * k) - y, holes: [] };
  for (const el of document.querySelectorAll(BR_OVER)) {
    const o = el.getBoundingClientRect();
    const [left, top] = [Math.floor(o.left * k) - x, Math.floor(o.top * k) - y];
    const [right, bottom] = [Math.ceil(o.right * k) - x, Math.ceil(o.bottom * k) - y];
    if (!o.width || !o.height || right <= 0 || bottom <= 0 || left >= room.w || top >= room.h) continue;
    const round = parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0;
    room.holes.push([left, top, right - left, bottom - top, Math.round(round * k * (+S.ui.ui_scale || 1))]);
  }
  return room;
}

/// Look whether the room is another one now.
function brCheck() {
  if (!BR.box) return;
  const covers = BR.open && brCovers(), begins = covers && !BR.covering;
  if (begins) { BR.covering = true; BR.covered = !brShows(); }
  if (!covers && BR.covering) {
    BR.covering = BR.covered = false;
    setTimeout(() => { if (!BR.covered) BR.still.hidden = true; }, 250); // the tab is back in front of it
  }
  const room = brRoom(), now = JSON.stringify(room);
  if (now !== BR.room) { BR.room = now; brSay('room', { room }); }
  // Now that the tab has no hole any more where the menu was.
  if (begins && !BR.covered) brFreeze();
}

/// A dialog opens: the tab leaves as soon as there is a picture of it, or soon without one.
function brFreeze() {
  brSay('freeze', { tab: BR.active });
  setTimeout(() => { if (BR.covering && !BR.covered) { BR.covered = true; brCheck(); } }, 300);
}

async function brFrozen({ tab, src }) {
  if (!BR.covering || tab !== BR.active) return;
  BR.still.src = src;
  try { await BR.still.decode(); } catch { return; }
  if (!BR.covering) return;
  BR.still.hidden = false;
  BR.covered = true;
  brCheck();
}

/// Check again with every frame for a moment: menus and notices move while they open.
let brFrames = 0;
function brSoon() {
  if (!BR.open) return;
  const idle = !brFrames;
  brFrames = 20;
  const step = () => { brCheck(); if (--brFrames > 0) requestAnimationFrame(step); };
  if (idle) requestAnimationFrame(step);
}

function brWatch() {
  new ResizeObserver(brSoon).observe(BR.view);
  new ResizeObserver(brSqueeze).observe($('#main'));
  const seer = new MutationObserver(brSoon), all = { childList: true, subtree: true, attributes: true };
  for (const root of ['#modal-root', '#menu-root', '#toast']) seer.observe($(root), all);
  new MutationObserver((list) => {
    // The notices of the sessions come later, in a box of their own.
    for (const m of list) for (const el of m.addedNodes) if (el.id === 'wk-notices') seer.observe(el, all);
    brFit();
    brSoon();
  }).observe(document.body, { childList: true, attributes: true, attributeFilter: ['class', 'style'] });
  new MutationObserver(brLook).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  window.addEventListener('resize', () => { brFit(); brCheck(); brSoon(); });
  // The keyboard is in this page, whether it was in a web page or on its way there.
  const here = () => { if (BR.promised) brSay('focused'); BR.inside = BR.promised = false; };
  window.addEventListener('focus', here);
  document.addEventListener('focusin', (e) => { if (e.target !== BR.box) here(); });
}

/// Web pages get the same light or dark look, and no white flash before they are there.
function brLook() {
  const color = (getComputedStyle(BR.view).backgroundColor.match(/[\d.]+/g) || []).slice(0, 3).map((n) => Math.round(+n));
  brSay('look', { dark: document.documentElement.dataset.theme !== 'light', color: color.length === 3 ? color : [255, 255, 255] });
}

// ------------------------------------------------------------------ what the app says

function brHear(m) {
  if (m.tabs) brTabsCame(m);
  if (m.icon) { BR.icons.set(m.icon.tab, m.icon.src || ''); brDrawTabs(); }
  if (m.toast) toast(m.toast, !!m.error);
  if (m.still) brFrozen(m.still);
  if (m.got) brAsks.get(m.got.n)?.(m.got);
  if (m.focused != null) { BR.inside = true; BR.promised = false; closeMenu(); brDropShut(); document.activeElement?.blur(); }
  else if (m.focused === null) BR.inside = false; // it is in this page
  if (m.key) ({ address: brAddress, star: () => brStar(true), history: () => brPage('history'), toggle: () => brShow(false), take: () => brTake('text'), terminal: () => teToggle(false) })[m.key]?.();
  if (m.popup) brNote(m.popup.tab, `This page wants to open ${brShort(m.popup.url) || 'a window'}`, 'Open', () => brSay('new', { text: m.popup.url }));
  if (m.quote) brQuote(m.quote);
  if (m.unsaved != null) brUnsaved(m.unsaved);
  if (m.visit) api('/api/browser/history', { method: 'POST', body: m.visit }).catch(() => {});
  if (m.works) brWorks(m.works);
}

function brTabsCame({ tabs, active, closed }) {
  const had = BR.tabs.length, before = brTab(), again = BR.back && tabs.length > 0;
  Object.assign(BR, { tabs, active, closed });
  for (const id of BR.icons.keys()) if (!brTab(id)) BR.icons.delete(id);
  BR.back = false;
  if (again) brShow(true);
  if (tabs.length) BR.wants = false;
  else if (had && !BR.wants) brShow(false); // the last one was closed
  const now = brTab();
  if (!now || !before || now.id !== before.id) {
    BR.page = '';
    brDropShut();
    BR.typed = false;
    if (now && !now.url && BR.open && !again) brAddress(); // the start of the app leaves the keyboard to the chat
  }
  brDraw();
  brCheck();
}

/// The assistant works in a tab. Show it when its chat is the one on the screen; the keyboard stays
/// where it is, and a page that the user looks at stays too.
function brWorks({ chat, tab }) {
  if (!brSet('show') || brChatShown() !== chat) return;
  if (BR.shut && BR.shut.chat === chat && BR.shut.turn === brTurn(chat)) return;
  const now = brTab(), free = !BR.open || !now || !now.url || (now.chat && !now.lent);
  if (!free || BR.inside || (BR.open && BR.box.contains(document.activeElement))) return;
  brSay('select', { tab });
  brShow(true, false);
}

/// A tab is to be closed, but something on its page isn't saved.
async function brUnsaved(id) {
  const t = brTab(id);
  if (!t) return;
  if (await confirm2('Close this tab?', `What you changed on “${brTitle(t)}” may not be saved.`, 'Close it')) brSay('close', { tab: id, sure: true });
  else brInto();
}

// ------------------------------------------------------------------ to and from the chat

/// The chat on the screen: its id, and how far it has got.
const brChatShown = () => wkShown();
function brTurn(chat) {
  const state = WK.open ? WK.wins.get(chat)?.state : S;
  return state ? state.items.length : 0;
}

/// The view on the screen that has a message box: the session in front, or the open chat. Null: this
/// page has none.
function brBoxed() {
  const w = S.view === 'workspace' ? WK.wins.get(wkNow.active) : null;
  if (w && w.view) return { view: w.view, input: w.$('#input') };
  return isPage(S.view) ? null : { view: main, input: $('#input') };
}

/// The view whose message box gets something: that one, or else a new chat.
function brTarget() {
  if (!brBoxed()) newChat();
  return brBoxed();
}

async function brAttach(file) {
  const { view, input } = brTarget();
  await view.addFiles([file]);
  if (document.body.classList.contains('br-over')) toast('Added to your message');
  else input.focus({ preventScroll: true });
}

/// A name for a file from this page, as it stands above the message box.
function brFileName(tab, end) {
  const title = (tab.title || brShort(tab.url)).replace(/[\\/:*?"<>|`\s]+/g, ' ').trim();
  return (title.length > 48 ? title.slice(0, 47).trim() + '…' : title || 'Web page') + end;
}

/// The page in front as an attachment: its text, or a picture of what is to be seen.
async function brTake(what) {
  const tab = brTab();
  if (!brShows()) { toast('Open a page first'); return; }
  try {
    const got = await brGet('take', { tab: tab.id, what });
    if (got.text != null) return await brAttach(new File([got.text], brFileName(tab, '.md'), { type: 'text/markdown' }));
    const bytes = Uint8Array.from(atob(got.image.split(',')[1]), (c) => c.charCodeAt(0));
    await brAttach(new File([bytes], brFileName(tab, '.jpg'), { type: 'image/jpeg' }));
  } catch (e) { toast(`The page could not be added: ${e.message}`, true); }
}

const brQuote = ({ text, url, title }) =>
  brAttach(new File([`From ${title ? title + ', ' : ''}${url}\n\n${text.trim()}`], brFileName({ url, title }, ' (selection).md'), { type: 'text/markdown' }));

/// Open an address, in the tab that is empty or already has it, else in a new one.
function brGo(text, { behind = false } = {}) {
  const same = BR.tabs.find((t) => t.url === text && !t.chat), now = brTab();
  if (same && !behind) brSay('select', { tab: same.id });
  else if (now && !now.url && !behind) brSay('go', { tab: now.id, text });
  else brSay('new', { text, behind });
  BR.page = '';
  brShow(true, false);
  brDraw();
}

/// A link in a chat opens here, when the user wants that; with Shift, as in any browser, in a window
/// of its own. Links in a dialog, such as the one of the settings, go to the user's own browser.
function brLink(e) {
  const a = e.target.closest?.('a[href]');
  if (!a || e.defaultPrevented || e.shiftKey || e.altKey || e.button > 1 || !/^https?:/i.test(a.getAttribute('href'))) return;
  if (brSet('links') !== 'here' || a.closest('#modal-root')) return;
  e.preventDefault();
  brGo(a.href, { behind: e.button === 1 || e.ctrlKey || e.metaKey });
}

// ------------------------------------------------------------------ keys

/// Anywhere in the app.
function brKeys(e) {
  const mod = e.ctrlKey || e.metaKey, k = (e.key || '').toLowerCase();
  if (!mod || e.altKey || e.defaultPrevented) return;
  if (e.shiftKey && k === 'b') { e.preventDefault(); brShow(!BR.open); }
  else if (!e.shiftKey && k === 't') { e.preventDefault(); brNew(); }
  else if (!e.shiftKey && k === 'l' && BR.open) { e.preventDefault(); brAddress(); }
}

/// With the keyboard in the pane, the keys are those of a browser. In a web page the app listens to
/// the same ones (`shortcut` in src/browser/view.rs).
function brPaneKeys(e) {
  const k = (e.key || '').toLowerCase(), tab = BR.active, t = brTab();
  const name = (e.ctrlKey || e.metaKey ? 'ctrl+' : '') + (e.altKey ? 'alt+' : '') + (e.shiftKey ? 'shift+' : '') + k;
  const step = (by) => { const n = BR.tabs.length, i = BR.tabs.findIndex((x) => x.id === tab); if (n) brSay('select', { tab: BR.tabs[(i + by + n) % n].id }); };
  const zoom = (by) => t && brSay('zoom', { tab, percent: by ? brZoomStep(t.zoom, by) : 100 });
  const run = {
    'ctrl+w': () => brSay('close', { tab }), 'ctrl+f4': () => brSay('close', { tab }), 'ctrl+shift+t': () => brSay('reopen'),
    'alt+d': brAddress, f6: brAddress,
    'ctrl+r': () => brReload(), f5: () => brReload(), 'ctrl+shift+r': () => brReload(true), 'ctrl+f5': () => brReload(true),
    'alt+arrowleft': () => brSay('back', { tab }), 'alt+arrowright': () => brSay('forward', { tab }),
    'ctrl+tab': () => step(1), 'ctrl+pagedown': () => step(1), 'ctrl+shift+tab': () => step(-1), 'ctrl+pageup': () => step(-1),
    'ctrl+f': () => brSay('find', { tab }), 'ctrl+p': () => brSay('print', { tab }),
    'ctrl+h': () => brPage('history'), 'ctrl+j': () => brSay('downloads', { tab }), 'ctrl+d': brStar,
    f12: () => brSay('tools', { tab }), 'ctrl+shift+i': () => brSay('tools', { tab }),
    'ctrl++': () => zoom(1), 'ctrl+=': () => zoom(1), 'ctrl+-': () => zoom(-1), 'ctrl+0': () => zoom(0),
  }[name] || (/^ctrl\+[1-9]$/.test(name) && (() => { const to = k === '9' ? BR.tabs.at(-1) : BR.tabs[k - 1]; if (to) brSay('select', { tab: to.id }); }));
  if (!run) return;
  e.preventDefault();
  e.stopPropagation();
  run();
}

/// The steps of a browser's zoom.
const BR_ZOOM = [25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500];
const brZoomStep = (now, by) => (by > 0 ? BR_ZOOM.find((z) => z > now) : BR_ZOOM.findLast((z) => z < now)) || now;

/// A new tab, with the keyboard in its address field.
function brNew() {
  const now = brTab();
  if (BR.open && now && !now.url) { brPage(''); brAddress(); return; }
  brSay('new');
  BR.wants = true;
  brShow(true, false);
}

/// Draw everything of the pane.
function brDraw() {
  if (!BR.open) return;
  brDrawTabs();
  brDrawBar();
  brDrawNote();
  brDrawSheet();
}
