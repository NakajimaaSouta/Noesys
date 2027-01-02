// What the browser shows in place of a web page: the start page of a new tab, the history, and why a
// page is gone. And the line above a page that says who may use it.

/// Get what the app remembers: bookmarks, pages that are visited often, search engines.
async function brLoad() {
  try { BR.known = await api('/api/browser'); } catch { return; } // it stays as it was
  brDrawBar();
  if (BR.open && !BR.page && !brTab()?.url) brDrawSheet(true);
}

/// Show a page of ours in place of the tab; '' shows the tab again.
function brPage(name) {
  if (!BR.open) { if (!name) return; brShow(true, false); }
  BR.page = name;
  brDraw();
  brCheck();
}

/// Draw the page of ours, if there is one to show. What is there already stays, unless `again`.
function brDrawSheet(again = false) {
  const t = brTab();
  const want = !BR.open ? '' : BR.page || (!t ? '' : t.dead ? 'dead' : t.url ? '' : 'start');
  const id = want && want + (want === 'history' ? '' : t.id);
  BR.sheet.hidden = !want;
  if (BR.sheetId === id && !again) return;
  BR.sheetId = id;
  if (!want) { BR.sheet.replaceChildren(); return; }
  BR.sheet.replaceChildren({ start: brStartPage, history: brHistoryPage, dead: brDeadPage }[want](t));
  if (!again) BR.sheet.scrollTop = 0;
}

// ------------------------------------------------------------------ a new tab

function brStartPage() {
  const { bookmarks, often, icons } = BR.known;
  const tile = (v, mark) => {
    const open = (e) => { e.preventDefault(); brVisit(v.url, { behind: e.button === 1 || e.ctrlKey || e.metaKey }); };
    const el = h('a', { class: 'br-tile', href: v.url, title: `${v.title}\n${brShort(v.url)}`, onclick: open, onauxclick: (e) => { if (e.button === 1) open(e); } },
      h('span', { class: 'br-big', html: brIcon(icons[v.site]) }), h('span', { class: 'br-t' }, v.title || brShort(v.url)));
    el.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      menu(el, [
        { label: 'Open in a new tab', icon: ICON.plus, run: () => brSay('new', { text: v.url, behind: true }) },
        ...(mark ? [{ label: 'Rename', icon: ICON.edit, run: () => brNameMark(el, v, 'Bookmark') }, { label: 'Remove the bookmark', icon: ICON.trash, run: () => brKeepMark(v.url, '', false) }]
          : [{ label: 'Bookmark it', icon: ICON.star, run: () => brKeepMark(v.url, v.title, true) }, { label: 'Forget this page', icon: ICON.trash, run: () => brForget({ url: v.url }).then(brLoad) }]),
      ]);
    });
    return el;
  };
  const group = (title, list, mark) => (list.length ? [h('h2', {}, title), h('div', { class: 'br-tiles' }, list.map((v) => tile(v, mark)))] : []);
  const empty = !bookmarks.length && !often.length;
  return h('div', { class: 'br-start' },
    ...group('Bookmarks', bookmarks, true), ...group('Visited often', often, false),
    empty ? h('div', { class: 'empty-state' }, h('span', { class: 'es-ic', html: ICON.compass }), h('b', {}, 'Where to?'),
      h('span', {}, 'Type an address or what you look for above. Links in chats open here as well.'),
      brSet('agent') ? h('span', {}, 'The assistant can use this browser too: ask it to look something up, or to try out a page it built.') : null) : null,
    h('div', { class: 'br-low' }, h('button', { type: 'button', class: 'link-btn', onclick: () => brPage('history') }, 'History')));
}

function brDeadPage(t) {
  return h('div', { class: 'empty-state br-dead' }, h('span', { class: 'es-ic', html: ICON.warn }), h('b', {}, 'This page has crashed'),
    h('span', {}, 'It may have used too much memory. What you had typed into it is gone.'),
    h('button', { type: 'button', class: 'btn primary', onclick: () => brReload(false, t.id) }, 'Load it again'));
}

// ------------------------------------------------------------------ history

async function brForget(what) {
  try { await api('/api/browser/history', { method: 'DELETE', body: what }); return true; } catch (e) { toast(e.message, true); return false; }
}

/// The day of a visit, in words.
function brDay(at) {
  const day = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(), ago = Math.round((day(new Date()) - day(new Date(at))) / 864e5);
  return ago <= 0 ? 'Today' : ago === 1 ? 'Yesterday' : new Date(at).toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long', year: ago > 300 ? 'numeric' : undefined });
}

function brHistoryPage() {
  const list = h('div', { class: 'br-list' }), search = h('input', { type: 'search', class: 'st-input', placeholder: 'Search the history', 'aria-label': 'Search the history' });
  let most = 150, asked = 0, timer;
  const draw = async () => {
    const mine = ++asked;
    let got;
    try { got = await api('/api/browser/history?' + new URLSearchParams({ text: search.value.trim(), most: most + 1 })); } catch (e) { list.replaceChildren(h('p', { class: 'muted' }, e.message)); return; }
    if (mine !== asked) return;
    const rows = [];
    let day = '';
    for (const v of got.items.slice(0, most)) {
      if (brDay(v.at) !== day) rows.push(h('h2', {}, (day = brDay(v.at))));
      const row = h('div', { class: 'br-visit' },
        h('time', {}, new Date(v.at).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })),
        h('a', { href: v.url, title: v.url, onclick: (e) => { e.preventDefault(); brVisit(v.url, { behind: e.ctrlKey || e.metaKey }); }, onauxclick: (e) => { if (e.button === 1) { e.preventDefault(); brVisit(v.url, { behind: true }); } } },
          h('span', { class: 'br-pic', html: brIcon(got.icons[v.site]) }), h('span', { class: 'br-t' }, v.title || brShort(v.url)), h('span', { class: 'br-sub' }, v.site)),
        brBtn(ICON.x, 'Forget this page', async () => { if (await brForget({ url: v.url })) row.remove(); }));
      rows.push(row);
    }
    if (!rows.length) rows.push(h('p', { class: 'muted' }, search.value.trim() ? 'Nothing found.' : 'No page was visited yet. What the assistant opens in its own tabs is not listed here.'));
    if (got.items.length > most) rows.push(h('button', { type: 'button', class: 'btn', onclick: () => { most += 300; draw(); } }, 'Show more'));
    list.replaceChildren(...rows);
  };
  search.oninput = () => { clearTimeout(timer); timer = setTimeout(draw, 150); };
  draw();
  return h('div', { class: 'br-history' },
    h('div', { class: 'br-head' }, h('h1', {}, 'History'), search, h('button', { type: 'button', class: 'btn', onclick: brClearDialog }, 'Delete data…'), brBtn(ICON.x, 'Back to the page', () => brPage(''))),
    list);
}

// ------------------------------------------------------------------ the line above a page

/// A notice of a tab, until it goes to another page: { tab, url, text, label, run }.
function brNote(tab, text, label, run) {
  BR.notice = { tab, url: brTab(tab)?.url, text, label, run };
  brDrawNote();
}

function brDrawNote() {
  const t = brTab();
  if (!t) { BR.note.hidden = true; return; }
  const n = BR.notice;
  if (n && (!brTab(n.tab) || brTab(n.tab).url !== n.url)) BR.notice = null;
  const own = BR.notice && BR.notice.tab === t.id ? BR.notice : null;
  const gone = () => { BR.notice = null; brDrawNote(); };
  const says = own ? [ICON.info, own.text, own.label, () => { own.run(); gone(); }]
    : t.lent ? [ICON.shield, 'The assistant may use this tab, with your sign-ins.', 'Take it back', () => brSay('unlend', { tab: t.id })]
    : t.chat ? [ICON.sparkles, t.busy ? 'The assistant is working in this tab.' : brSet('share') ? 'A tab of the assistant.' : 'A tab of the assistant. You are not signed in here: it has cookies of its own.', t.url && !BR.page ? 'Open in a tab of mine' : '', () => brSay('new', { text: t.url })] : null;
  const key = says ? says.slice(1, 3).join('|') + t.id : '';
  BR.note.hidden = !says;
  BR.note.classList.toggle('busy', !!t.busy);
  if (BR.note.dataset.key === key) return;
  BR.note.dataset.key = key;
  if (!says) { BR.note.replaceChildren(); return; }
  const [icon, text, label, run] = says;
  BR.note.replaceChildren(h('span', { class: 'br-pic', html: icon }), h('span', { class: 'br-t' }, text),
    label ? h('button', { type: 'button', class: 'link-btn', onclick: run }, label) : '', own ? brBtn(ICON.x, 'Close', gone) : '');
}
