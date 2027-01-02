// The line under the tabs: back, reload, the address, and the menu. While something is typed, it
// suggests open tabs, bookmarks and pages that were visited. All of that is on this computer: what
// is typed goes to a search engine only with Enter.

const BR_FILE = /^file:/i;

function brMakeBar() {
  BR.left = brBtn(ICON.left, 'Back (Alt+Left)', () => brSay('back', { tab: BR.active }));
  BR.right = brBtn(ICON.chev, 'Forward (Alt+Right)', () => brSay('forward', { tab: BR.active }));
  BR.again = brBtn(ICON.redo, 'Reload (Ctrl+R)', (e) => (brTab()?.loading ? brSay('stop', { tab: BR.active }) : brReload(e.shiftKey)));
  BR.mark = h('span', { class: 'br-kind' });
  BR.input = h('input', { class: 'br-input', type: 'text', spellcheck: 'false', autocomplete: 'off', placeholder: 'Search, or type an address', 'aria-label': 'Address, or words to search for', role: 'combobox', 'aria-autocomplete': 'both', 'aria-expanded': 'false', 'aria-controls': 'br-drop' });
  BR.said = h('div', { class: 'br-said', 'aria-hidden': 'true' }); // the address without what nobody reads
  BR.star = brBtn(ICON.star, 'Bookmark (Ctrl+D)', brStar);
  BR.field = h('form', { class: 'br-field', onsubmit: (e) => { e.preventDefault(); brEnter(); } }, BR.mark, BR.said, BR.input, BR.star);
  const input = BR.input;
  // The first click selects all of it, the next one puts the caret somewhere.
  let first = false;
  input.addEventListener('pointerdown', () => { first = document.activeElement !== input; });
  input.addEventListener('pointerup', () => { if (first && input.selectionStart === input.selectionEnd) input.select(); first = false; });
  input.addEventListener('focus', () => { BR.field.classList.add('on'); if (!BR.typed) { input.value = brTab()?.url || ''; input.select(); } });
  input.addEventListener('blur', () => { BR.field.classList.remove('on'); brDropShut(); brDrawBar(); });
  input.addEventListener('input', (e) => { BR.typed = true; brSuggest(e.inputType === 'insertText'); });
  input.addEventListener('keydown', brFieldKeys);
  BR.field.addEventListener('mousedown', (e) => { if (e.target !== input && !e.target.closest('button')) { e.preventDefault(); input.focus(); } });
  BR.more = brBtn(ICON.more, 'Browser menu', () => (menuOpen() ? closeMenu() : brMenu()), { 'aria-haspopup': 'menu' });
  BR.clip = brBtn(ICON.clip, 'Add this page to the chat', () => (menuOpen() ? closeMenu() : menu(BR.clip, brTakeEntries())), { 'aria-haspopup': 'menu' });
  return h('div', { class: 'br-bar' }, BR.left, BR.right, BR.again, BR.field, BR.clip, BR.more);
}

const brMarked = (url) => BR.known.bookmarks.find((b) => b.url === url);

function brDrawBar() {
  if (!BR.open) return;
  const t = brTab() || { url: '' }, url = t.url, shows = !!url;
  BR.left.disabled = !t.back;
  BR.right.disabled = !t.forward;
  BR.again.disabled = !shows;
  const label = t.loading ? 'Stop' : 'Reload (Ctrl+R)';
  if (BR.again.title !== label) { BR.again.innerHTML = t.loading ? ICON.x : ICON.redo; BR.again.title = label; BR.again.setAttribute('aria-label', label); }
  BR.clip.disabled = !brShows();
  const marked = !!brMarked(url);
  BR.star.hidden = !shows;
  BR.star.classList.toggle('on', marked);
  BR.star.setAttribute('aria-pressed', String(marked));
  const near = /^https?:\/\/(localhost|127\.|10\.|192\.168\.|\[::1\])/i.test(url);
  const open = /^http:/i.test(url) && !near; // anybody on the way can read and change it
  const kind = open ? 'warn' : BR_FILE.test(url) ? 'file' : shows ? 'globe' : 'search';
  if (BR.mark.dataset.kind !== kind) { BR.mark.dataset.kind = kind; BR.mark.innerHTML = ICON[kind]; }
  BR.mark.title = open ? 'This connection is not secure: others on the way can read what you type here' : '';
  const short = brShort(url), host = BR_FILE.test(url) ? '' : short.split(/[/?#]/)[0];
  BR.said.replaceChildren(host ? h('b', {}, host) : '', short.slice(host.length));
  if (document.activeElement !== BR.input) { BR.typed = false; BR.input.value = url; }
  BR.field.classList.toggle('empty', !shows);
}

/// Put the keyboard into the address field.
function brAddress() {
  if (!BR.open) return;
  BR.typed = false;
  BR.input.focus();
  BR.input.value = brTab()?.url || '';
  BR.input.select();
}

/// The web page gets the keyboard.
function brInto() {
  BR.box.focus({ preventScroll: true });
  BR.promised = true;
  brSay('focus');
}

function brReload(fresh = false, tab = BR.active) { brSay('reload', { tab, fresh }); }

/// Go to what is in the field: an address, or words to search for.
function brVisit(text, { behind = false, apart = false } = {}) {
  if (!text.trim()) return;
  BR.typed = false;
  brDropShut();
  if (apart || behind || BR.active == null) brSay('new', { text, behind });
  else brSay('go', { tab: BR.active, text });
  if (!behind) {
    BR.page = '';
    BR.input.blur();
    brInto();
  }
}

// ------------------------------------------------------------------ suggestions

/// The list under the field. `at`: the row that Enter takes, -1 for what is typed.
const brList = { el: null, rows: [], at: 0, asked: 0, typed: '' };

async function brSuggest(adding) {
  const typed = BR.input.value, asked = ++brList.asked;
  brList.typed = typed;
  if (!typed.trim()) { brDropShut(); return; }
  let got;
  try { got = await api('/api/browser/find?' + new URLSearchParams({ text: typed })); } catch { got = { items: [], icons: {} }; }
  if (asked !== brList.asked || document.activeElement !== BR.input) return;
  const words = typed.toLowerCase().split(/\s+/).filter(Boolean);
  const open = BR.tabs.filter((t) => t.id !== BR.active && t.url && words.every((w) => `${brShort(t.url)} ${t.title}`.toLowerCase().includes(w))).slice(0, 2);
  // The rest of an address that was visited before, marked, so that typing on replaces it.
  const ends = adding && BR.input.selectionStart === typed.length ? got.items.map((v) => brRest(typed, v.url)).find(Boolean) : '';
  const goes = ends ? typed + ends : got.opens ? typed : '';
  if (ends) { BR.input.value = typed + ends; BR.input.setSelectionRange(typed.length, typed.length + ends.length); }
  const engine = BR.known.engines.find((x) => x.id === brSet('engine'));
  const search = { icon: ICON.search, text: typed.trim(), sub: engine ? `Search with ${engine.name}` : 'Search', go: typed.trim(), search: true };
  const there = goes && { icon: ICON.globe, text: brShort(goes), sub: 'Open', go: goes };
  brList.rows = [
    ...(there ? [there] : [search]),
    ...open.map((t) => ({ icon: brIcon(BR.icons.get(t.id)), text: t.title || brShort(t.url), sub: 'Open in a tab', tab: t.id, url: t.url })),
    ...got.items.filter((v) => !goes || brShort(v.url) !== brShort(goes)).filter((v) => !open.some((t) => t.url === v.url))
      .map((v) => ({ icon: brIcon(got.icons[v.site]), text: v.title || brShort(v.url), sub: brShort(v.url), url: v.url, go: v.url, star: !!brMarked(v.url) })),
  ].slice(0, 8);
  brList.at = 0;
  brDrawList();
}

const brIcon = (src) => (src ? `<img src="${esc(src)}" alt="">` : ICON.globe);

/// What has to be added to the typed text to get an address: first its host, then the rest of it.
function brRest(typed, url) {
  const short = brShort(url), from = typed.toLowerCase().replace(/^https?:\/\/(www\.)?|^www\./, '');
  const whole = from.includes('/') ? short : short.split('/')[0];
  return from && whole.length > from.length && whole.toLowerCase().startsWith(from) && !/\s/.test(whole) ? whole.slice(from.length) : '';
}

function brDrawList() {
  if (!brList.el) {
    // With the mouse, the field keeps the keyboard.
    brList.el = h('div', { class: 'br-drop', id: 'br-drop', role: 'listbox', 'aria-label': 'Suggestions', onmousedown: (e) => e.preventDefault() });
    BR.field.append(brList.el);
  }
  brList.el.replaceChildren(...brList.rows.map((r, i) => h('div', {
    class: 'br-row' + (i === brList.at ? ' hl' : ''), role: 'option', id: 'br-row-' + i, 'aria-selected': String(i === brList.at),
    onclick: (e) => brRun(r, { behind: e.ctrlKey || e.metaKey }), onauxclick: (e) => { if (e.button === 1) brRun(r, { behind: true }); },
  }, h('span', { class: 'br-pic', html: r.icon }), h('span', { class: 'br-t' }, r.text), h('span', { class: 'br-sub' }, r.sub), r.star ? h('span', { class: 'br-starred', html: ICON.star }) : null)));
  BR.input.setAttribute('aria-expanded', 'true');
  BR.input.setAttribute('aria-activedescendant', 'br-row-' + brList.at);
  brSoon();
}

function brDropShut() {
  brList.asked++;
  if (!brList.el) return;
  brList.el.remove();
  Object.assign(brList, { el: null, rows: [], at: 0 });
  BR.input.setAttribute('aria-expanded', 'false');
  BR.input.removeAttribute('aria-activedescendant');
  brSoon();
}

function brRun(row, how = {}) {
  if (row.tab && !how.behind) { brDropShut(); BR.input.blur(); brSay('select', { tab: row.tab }); brInto(); return; }
  brVisit(row.search ? '? ' + row.go : row.go || row.url, how);
}

/// Enter: the row that is marked, or what stands in the field.
function brEnter(how = {}) {
  const row = brList.rows[brList.at], typed = BR.input.value;
  // The first row is what was typed; by the time of Enter there may be more of it.
  if (row && brList.at > 0) brRun(row, how);
  else brVisit(typed, how);
}

function brFieldKeys(e) {
  if (e.isComposing) return;
  const n = brList.rows.length, by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (by && n && !e.ctrlKey && !e.altKey) {
    e.preventDefault();
    brList.at = (brList.at + by + n) % n;
    const row = brList.rows[brList.at];
    BR.input.value = brList.at ? row.url : brList.typed;
    brDrawList();
  } else if (e.key === 'Enter' && e.altKey) {
    e.preventDefault();
    brEnter({ apart: true });
  } else if (e.key === 'Escape') {
    e.preventDefault();
    e.stopPropagation(); // it would stop the reply
    if (brList.el) { BR.input.value = brList.typed; brDropShut(); return; }
    BR.typed = false;
    BR.input.blur();
    if (brShows()) brInto();
  }
}

// ------------------------------------------------------------------ bookmarks

async function brKeepMark(url, title, on) {
  try {
    BR.known.bookmarks = (await api('/api/browser/bookmarks', { method: 'PUT', body: { url, title, on } })).bookmarks;
  } catch (e) { toast(e.message, true); return false; }
  brDrawBar();
  brLoad();
  return true;
}

/// Bookmark the page, then ask for a better name. `inside`: it was asked for in the web page, which
/// gets the keyboard back.
async function brStar(inside) {
  const t = brTab();
  if (!t || !t.url) return;
  const had = brMarked(t.url);
  if (!had && !(await brKeepMark(t.url, t.title || brShort(t.url), true))) return;
  brNameMark(BR.star, brMarked(t.url), had ? 'Bookmark' : 'Bookmark added', inside === true);
}

function brNameMark(anchor, mark, title, inside = false) {
  if (!mark) return;
  const name = h('input', { class: 'st-input', value: mark.title, 'aria-label': 'Name' });
  const end = () => { closeMenu(); if (inside) brInto(); };
  const keep = (e) => { e.preventDefault(); end(); if (name.value.trim() && name.value !== mark.title) brKeepMark(mark.url, name.value.trim(), true); };
  popup(anchor, h('form', { class: 'menu br-name-mark', onsubmit: keep, onkeydown: (e) => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); end(); } } },
    h('b', {}, title), name,
    h('div', { class: 'br-btns' },
      h('button', { type: 'button', class: 'btn', onclick: () => { end(); brKeepMark(mark.url, '', false); } }, 'Remove'),
      h('button', { type: 'submit', class: 'btn primary' }, 'Done'))));
  setTimeout(() => { name.focus(); name.select(); }, 30);
}

// ------------------------------------------------------------------ the menu

const brTakeEntries = () => [
  { heading: 'Add to your message' },
  { label: 'The text of this page', icon: ICON.file, run: () => brTake('text') },
  { label: 'A picture of what you see', icon: ICON.image, run: () => brTake('picture') },
];

function brMenu() {
  const t = brTab() || { url: '' }, tab = t.id, shows = brShows();
  const percent = h('span', { class: 'br-percent' }, `${t.zoom || 100}%`);
  const zoom = (by) => { t.zoom = by ? brZoomStep(t.zoom || 100, by) : 100; percent.textContent = t.zoom + '%'; brSay('zoom', { tab, percent: t.zoom }); };
  menu(BR.more, [
    { label: 'New tab', icon: ICON.plus, run: brNew },
    BR.closed && { label: 'Reopen the closed tab', icon: ICON.undo, run: () => brSay('reopen') },
    { sep: true },
    { label: 'History', icon: ICON.calendar, run: () => brPage('history') },
    shows && { label: 'Downloads', icon: ICON.down, run: () => brSay('downloads', { tab }) },
    ...(shows ? [
      { sep: true },
      { el: h('div', { class: 'br-zoom' }, h('span', {}, 'Zoom'), brBtn(ICON.minus, 'Smaller', () => zoom(-1)), percent, brBtn(ICON.plus, 'Larger', () => zoom(1)),
        h('button', { type: 'button', class: 'link-btn', onclick: () => zoom(0) }, 'Reset')) },
      { label: 'Find on this page', icon: ICON.search, run: () => brSay('find', { tab }) },
      { label: 'Print', icon: ICON.file, run: () => brSay('print', { tab }) },
      { label: 'Open in your own browser', icon: ICON.globe, run: () => window.open(t.url, '_blank', 'noopener') },
      { label: 'Developer tools', icon: ICON.code, run: () => brSay('tools', { tab }) },
    ] : []),
    { sep: true },
    { label: 'Browser settings', icon: ICON.gear, run: () => openSettings('browser') },
  ].filter(Boolean), { cls: 'br-menu' });
}
