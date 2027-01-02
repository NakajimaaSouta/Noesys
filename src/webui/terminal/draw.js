// What a terminal shows. The server knows what is on its screen and in the lines above, and sends the
// lines that changed (`frame` in src/terminal/screen.rs): here they only become elements.

/// The usual screen with its history, and the one of programs that fill it. `rows` are the elements,
/// the first of them has the number `first`. `rev` says how new they are.
const teSheet = () => ({ el: h('div', { class: 'te-sheet' }), rows: [], first: 0, rev: 0 });

function teMakeView() {
  TE.main = teSheet();
  TE.full = teSheet();
  TE.cursor = h('div', { class: 'te-cursor', hidden: true });
  // Invisible, where the cursor is: it takes what is typed, also from an input method.
  TE.input = h('textarea', { class: 'te-input', 'aria-label': 'Terminal input', autocomplete: 'off', autocorrect: 'off', autocapitalize: 'off', spellcheck: 'false', rows: 1 });
  // How large a character is.
  TE.probe = h('span', {}, 'X'.repeat(100));
  TE.paper = h('div', { class: 'te-paper' }, TE.main.el, TE.full.el, TE.cursor, TE.input, h('div', { class: 'te-probe', 'aria-hidden': 'true' }, TE.probe));
  TE.view = h('div', { class: 'te-view', role: 'group', 'aria-label': 'What the terminal shows', tabindex: -1 }, TE.paper);
  TE.note = h('p', { class: 'te-note', role: 'status', hidden: true });
  let timer = null;
  new ResizeObserver(() => { clearTimeout(timer); timer = setTimeout(teFit, 60); }).observe(TE.view);
  return h('div', { class: 'te-body' }, TE.view, TE.note);
}

// ------------------------------------------------------------------ the stream

/// Follow the terminal that is shown, for as long as somebody can see it. What is drawn of it already
/// stays, with the place the user has scrolled to, and only what is new comes.
async function teFollow() {
  TE.link?.abort();
  TE.link = null;
  if (!TE.open || document.hidden) return;
  const link = (TE.link = new AbortController()), id = TE.id;
  let tries = 0;
  while (TE.link === link) {
    try {
      const headers = S.token ? { Authorization: 'Bearer ' + S.token } : {};
      const have = id ? `?id=${id}&born=${TE.born}&main=${TE.main.rev}&full=${TE.full.rev}` : '';
      const res = await fetch('/api/terminal/live' + have, { headers, signal: link.signal, cache: 'no-store' });
      if (res.status === 401) { await askToken(); continue; }
      if (!res.ok) throw new Error(res.statusText);
      await readSSE(res, (f) => {
        if (TE.link !== link) return;
        tries = 0;
        if (f.screen) teFrame(f.screen);
        if (f.list) teListed(f.list);
      }, link.signal);
    } catch { /* again in a moment */ }
    if (TE.link === link) await new Promise((next) => setTimeout(next, Math.min(500 * 2 ** tries++, 8000)));
  }
}

/// Draw what came.
function teFrame(f) {
  const sheet = f.filled ? TE.full : TE.main, other = f.born !== TE.born;
  if (other) for (const s of [TE.main, TE.full]) { s.el.replaceChildren(); s.rows = []; s.rev = 0; }
  const low = other || TE.screen?.filled !== f.filled || teAtEnd();
  TE.born = f.born;
  sheet.rev = f.rev;
  if (f.all) { sheet.el.replaceChildren(); sheet.rows = []; } else for (const el of sheet.rows.splice(0, f.first - sheet.first)) el.remove();
  sheet.first = f.first;
  for (const el of sheet.rows.splice(f.top + f.rows - f.first)) el.remove();
  const more = document.createDocumentFragment();
  for (const line of f.lines) {
    const at = line[0] - f.first, key = JSON.stringify(line), was = sheet.rows[at];
    if (was?.key === key) continue; // drawn again just as it was: what is selected in it stays so
    const el = teRow(line);
    el.key = key;
    sheet.rows[at] = el;
    if (was) was.replaceWith(el); else more.append(el);
  }
  sheet.el.append(more);
  TE.main.el.hidden = f.filled;
  TE.full.el.hidden = !f.filled;
  delete f.lines;
  TE.screen = f;
  teCursor();
  if (low) TE.view.scrollTop = TE.view.scrollHeight;
  TE.view.classList.toggle('te-mouse', f.mouse > 0);
}

const teAtEnd = () => TE.view.scrollHeight - TE.view.scrollTop - TE.view.clientHeight < 6;

/// A block, a line below or a line before the character. Without a wish of the program it is a line
/// where the user types, and a block in programs that fill the screen.
function teCursor() {
  const f = TE.screen, c = TE.cursor;
  const shape = f.shape > 4 ? 'bar' : f.shape > 2 ? 'under' : f.shape || f.filled ? 'block' : 'bar';
  c.hidden = !f.shown || teNow()?.over != null;
  c.className = `te-cursor ${shape}${f.shape && f.shape % 2 === 0 ? ' still' : ''}`;
  for (const el of [c, TE.input]) {
    el.style.left = `${f.x}ch`;
    el.style.top = `calc(${f.top - f.first + f.y} * var(--te-row))`;
  }
  // It doesn't blink while something happens.
  c.style.animation = 'none';
  clearTimeout(TE.blink);
  TE.blink = setTimeout(() => { c.style.animation = ''; }, 400);
}

// ------------------------------------------------------------------ one line

/// The 256 colors: the theme's own 16, a cube of 216, and 24 shades of grey.
function teColor(c, of) {
  if (typeof c === 'string') return c;
  if (c < 16) return `var(--${of}${c})`;
  if (c > 231) { const g = (c - 232) * 10 + 8; return `rgb(${g},${g},${g})`; }
  const part = (n) => (n ? n * 40 + 55 : 0), n = c - 16;
  return `rgb(${part(Math.floor(n / 36))},${part(Math.floor(n / 6) % 6)},${part(n % 6)})`;
}

/// [number, goes on in the next, ...pieces]. A piece is plain text, or [text, color, background, marks, cells].
function teRow([, , ...pieces]) {
  const row = document.createElement('div');
  row.className = 'te-row';
  for (const p of pieces) {
    if (typeof p === 'string') { row.append(p); continue; }
    const [text, fg, bg, marks, cells] = p, el = document.createElement('span'), s = el.style;
    el.textContent = text;
    const swapped = marks & 16;
    let front = fg == null ? null : teColor(fg, 't'), back = bg == null ? null : teColor(bg, swapped ? 't' : 'b');
    if (swapped) [front, back] = [back || 'var(--te-bg)', front || 'var(--te-fg)'];
    if (front) s.color = front;
    if (back) s.background = back;
    let cls = bg != null && !swapped ? 'te-on' : '';
    if (marks & 1) s.fontWeight = '600';
    if (marks & 2) cls += ' te-dim';
    if (marks & 4) s.fontStyle = 'italic';
    if (marks & 72) s.textDecoration = `${marks & 8 ? 'underline' : ''} ${marks & 64 ? 'line-through' : ''}`;
    if (marks & 32) s.color = 'transparent';
    if (cells) { cls += ' te-cell'; if (cells > 1) s.width = `${cells}ch`; }
    if (cls) el.className = cls.trim();
    row.append(el);
  }
  return row;
}

// ------------------------------------------------------------------ its size

const teLight = () => document.documentElement.dataset.theme === 'light';

/// How many columns and rows there is room for.
function teRoom() {
  const one = TE.probe.getBoundingClientRect(), all = TE.view.getBoundingClientRect(), look = getComputedStyle(TE.view);
  const scale = all.width / TE.view.offsetWidth || 1;
  const wide = TE.view.clientWidth - parseFloat(look.paddingLeft) - parseFloat(look.paddingRight);
  const high = TE.view.clientHeight - parseFloat(look.paddingTop) - parseFloat(look.paddingBottom);
  if (!one.width || wide < 20) return { cols: 80, rows: 12 }; // not to be seen yet
  return { cols: Math.max(2, Math.floor((wide * scale * 100) / one.width)), rows: Math.max(1, Math.floor((high * scale) / one.height)) };
}

/// Tell the program when the panel has another size, or the page another theme.
function teFit() {
  if (!TE.open || !TE.id || !TE.view.clientHeight) return;
  const room = { ...teRoom(), light: teLight() }, size = JSON.stringify([TE.id, room]), f = TE.screen;
  if (size === TE.size && f && f.cols === room.cols && f.rows === room.rows) return;
  TE.size = size;
  api(teUrl(TE.id, '/size'), { method: 'POST', body: room }).catch(() => { TE.size = ''; });
}

// ------------------------------------------------------------------ its text

/// The text from one place to another. What is only broken because the panel is narrow is one line.
function teBetween(rows, range) {
  let text = '';
  rows.forEach((el, i) => {
    const part = document.createRange();
    part.selectNodeContents(el);
    if (range && el.contains(range.startContainer)) part.setStart(range.startContainer, range.startOffset);
    if (range && el.contains(range.endContainer)) part.setEnd(range.endContainer, range.endOffset);
    const line = part.toString(), on = JSON.parse(el.key)[1];
    text += on ? line : line.trimEnd() + (i < rows.length - 1 ? '\n' : '');
  });
  return text;
}

const teRows = () => (TE.screen?.filled ? TE.full : TE.main).rows;

/// The last lines.
function teText(most) {
  const rows = teRows();
  return teBetween(rows.slice(-most - TE.screen.rows)).trimEnd().split('\n').slice(-most).join('\n');
}

/// What the user has selected in it, or ''.
function teSelected() {
  const s = getSelection();
  if (!s.rangeCount || s.isCollapsed || !TE.paper.contains(s.anchorNode) || TE.input.contains(s.anchorNode)) return '';
  const range = s.getRangeAt(0);
  return teBetween(teRows().filter((el) => range.intersectsNode(el)), range);
}
