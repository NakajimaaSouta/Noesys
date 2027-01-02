// The keyboard and the mouse in a terminal. Ctrl with a letter belongs to the shell there, and Ctrl+Shift
// with a letter to the app, as in most terminals.

const TE_MAC = /Mac/.test(navigator.platform);

// ------------------------------------------------------------------ sending

const teTyped = new Map(); // by terminal: what is still to be sent

/// Send text to the terminal that is shown. One request after the other, so that nothing overtakes.
async function teSend(text) {
  const { id } = TE, sending = teTyped.has(id);
  if (!text || !id) return;
  teTyped.set(id, (teTyped.get(id) || '') + text);
  if (!TE.screen?.filled) TE.view.scrollTop = TE.view.scrollHeight;
  if (sending) return; // it is taken along
  while (teTyped.get(id)) {
    const [part] = teTyped.get(id).match(/^.{1,50000}/su);
    teTyped.set(id, teTyped.get(id).slice(part.length));
    try { await api(teUrl(id, '/input'), { method: 'POST', body: { text: part } }); } catch (e) { if (!e.status) toast('Noesys does not answer', true); } // else it has just ended
  }
  teTyped.delete(id);
}

/// What a key sends, as xterm does it. Null: it is text, which comes by itself.
function teCode(e, wants) {
  const { key, shiftKey: shift, ctrlKey: ctrl } = e, alt = e.altKey && !TE_MAC;
  if (e.getModifierState('AltGraph')) return null;
  const mods = 1 + shift + 2 * alt + 4 * ctrl, plain = mods === 1;
  const arrow = { ArrowUp: 'A', ArrowDown: 'B', ArrowRight: 'C', ArrowLeft: 'D', End: 'F', Home: 'H' }[key];
  if (arrow) return plain ? (wants?.arrows ? '\x1bO' : '\x1b[') + arrow : `\x1b[1;${mods}${arrow}`;
  const number = { Insert: 2, Delete: 3, PageUp: 5, PageDown: 6, F5: 15, F6: 17, F7: 18, F8: 19, F9: 20, F10: 21, F11: 23, F12: 24 }[key];
  if (number) return plain ? `\x1b[${number}~` : `\x1b[${number};${mods}~`;
  if (/^F[1-4]$/.test(key)) { const f = 'PQRS'[key[1] - 1]; return plain ? '\x1bO' + f : `\x1b[1;${mods}${f}`; }
  const before = alt ? '\x1b' : '';
  if (key === 'Enter') return before + '\r';
  if (key === 'Backspace') return before + (ctrl ? '\b' : '\x7f');
  if (key === 'Tab') return shift ? '\x1b[Z' : '\t';
  if (key === 'Escape') return before + '\x1b';
  if (key.length !== 1) return null;
  if (ctrl) {
    if (/^[a-z[\\\]^_@]$/i.test(key)) return before + String.fromCharCode(key.toUpperCase().charCodeAt(0) & 31);
    return { ' ': before + '\0', '/': before + '\x1f' }[key] ?? null;
  }
  return alt ? before + key : null;
}

const teFocus = () => TE.input.focus({ preventScroll: true });

/// A key while the keyboard is in the terminal.
function teKey(e) {
  if (e.isComposing || e.keyCode === 229) { e.stopPropagation(); return; }
  if (TE.picked) teMenuGone();
  const key = e.key.toLowerCase(), mod = e.ctrlKey || e.metaKey;
  if (e.code === 'Backquote' && e.ctrlKey) return; // opens and closes the panel, see teHear
  if (mod && !e.altKey && ((key === 'c' && (e.shiftKey || e.metaKey || teSelected())) || (key === 'insert' && e.ctrlKey))) { e.preventDefault(); e.stopPropagation(); teCopy(); return; }
  if ((mod && !e.altKey && key === 'v') || (e.shiftKey && key === 'insert')) { e.stopPropagation(); teFocus(); return; } // comes as `paste`
  if (e.metaKey || (e.altKey && e.key === 'F4') || (e.ctrlKey && !e.altKey && ((e.shiftKey && /^[a-z]$/.test(key)) || /^\d$/.test(key)))) return; // the app's
  e.stopPropagation(); // or else Esc would stop the assistant
  if (e.shiftKey && !e.ctrlKey && !e.altKey && !TE.screen?.filled && /^Page(Up|Down)$/.test(e.key)) {
    e.preventDefault();
    TE.view.scrollBy(0, (e.key === 'PageUp' ? -0.9 : 0.9) * TE.view.clientHeight);
    return;
  }
  if (['Shift', 'Control', 'Alt', 'Meta', 'AltGraph', 'CapsLock'].includes(e.key)) return;
  if (document.activeElement !== TE.input) { getSelection().removeAllRanges(); teFocus(); } // the letter goes there, too
  const code = teCode(e, TE.screen);
  if (code == null) return;
  e.preventDefault();
  teSend(code);
}

// ------------------------------------------------------------------ copy and paste

function teCopy() {
  const text = teSelected();
  if (!text) return;
  copyText(text);
  getSelection().removeAllRanges();
  teFocus();
}

/// Pasted text. Programs that want it get a mark before and after it, so they know that nobody typed
/// it. Others run line by line what is pasted, and so the user is asked first.
async function tePaste(text) {
  const id = TE.id, marked = TE.screen?.paste;
  text = text.replace(/\r\n?|\n/g, '\r').replace(/[\0-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '');
  if (!marked) text = text.replace(/\r+$/, '');
  const lines = text.split('\r').length;
  if (!marked && lines > 1 && !(await confirm2(`Paste ${lines} lines?`, 'The shell runs each line as soon as it is pasted.', 'Paste'))) { teFocus(); return; }
  if (TE.id !== id) return;
  teSend(marked ? `\x1b[200~${text}\x1b[201~` : text);
  teFocus();
}

/// The menu of the right mouse button is the browser's own. It works on a text field: so the field
/// goes below the mouse, with what is selected.
function teMenuHere(e) {
  if (TE.screen?.mouse && !e.shiftKey) { e.preventDefault(); return; }
  const text = teSelected(), paper = TE.paper.getBoundingClientRect(), scale = paper.width / TE.paper.offsetWidth || 1;
  TE.picked = text;
  TE.input.value = text;
  TE.input.classList.add('te-menu');
  TE.input.style.left = (e.clientX - paper.left) / scale - 12 + 'px';
  TE.input.style.top = (e.clientY - paper.top) / scale - 12 + 'px';
  teFocus();
  TE.input.select();
  setTimeout(() => addEventListener('pointerdown', teMenuGone, { once: true }), 0);
}

function teMenuGone() {
  TE.picked = '';
  TE.input.value = '';
  TE.input.classList.remove('te-menu');
  if (TE.screen) teCursor(); // takes the field back to its place
}

// ------------------------------------------------------------------ the mouse

/// Tell the program about the mouse, when it wants that. With Shift the mouse selects as usual.
function teMouse(e, what) {
  const f = TE.screen;
  if (!f?.mouse || (e.shiftKey && what !== 'up')) return false;
  const box = teRows()[f.top - f.first]?.getBoundingClientRect(), one = TE.probe.getBoundingClientRect();
  if (!box) return false;
  const x = Math.min(f.cols, Math.max(1, Math.floor(((e.clientX - box.left) * 100) / one.width) + 1));
  const y = Math.min(f.rows, Math.max(1, Math.floor((e.clientY - box.top) / one.height) + 1));
  if (what === 'move' && (f.mouse < (e.buttons ? 1002 : 1003) || TE.cell === `${x},${y}`)) return true;
  TE.cell = `${x},${y}`;
  const held = e.buttons & 1 ? 0 : e.buttons & 4 ? 1 : e.buttons & 2 ? 2 : 3;
  const button = (what === 'wheel' ? (e.deltaY < 0 ? 64 : 65) : what === 'move' ? 32 + held : e.button) + 8 * e.altKey + 16 * e.ctrlKey;
  if (f.far) teSend(`\x1b[<${button};${x};${y}${what === 'up' ? 'm' : 'M'}`);
  else if (x < 95 && y < 95) teSend('\x1b[M' + String.fromCharCode(32 + (what === 'up' ? 3 : button), 32 + x, 32 + y));
  return true;
}

/// The wheel goes to the program, or moves its text, or else scrolls through the history.
function teWheel(e) {
  const f = TE.screen;
  if (!f || e.ctrlKey || (!f.mouse && !f.filled)) return;
  e.preventDefault();
  TE.turned = (TE.turned || 0) + (e.deltaMode ? e.deltaY * 33 : e.deltaY);
  const steps = Math.trunc(TE.turned / 50);
  if (!steps) return;
  TE.turned -= steps * 50;
  for (let i = 0; i < Math.min(Math.abs(steps), 10); i++) if (!teMouse(e, 'wheel')) teSend((f.arrows ? '\x1bO' : '\x1b[') + (steps < 0 ? 'A' : 'B'));
}

// ------------------------------------------------------------------ addresses

/// The web address below the mouse, also when it goes over several lines: { url, range }.
function teLinkAt(e) {
  const rows = teRows(), row = e.target.closest?.('.te-row');
  const caret = row && (document.caretPositionFromPoint?.(e.clientX, e.clientY) || document.caretRangeFromPoint?.(e.clientX, e.clientY));
  let from = rows.indexOf(row);
  if (!caret || from < 0) return null;
  const goesOn = (i) => i >= 0 && i < rows.length - 1 && JSON.parse(rows[i].key)[1];
  let to = from;
  const before = document.createRange();
  before.setStart(row, 0);
  before.setEnd(caret.offsetNode || caret.startContainer, caret.offset ?? caret.startOffset);
  let at = before.toString().length;
  while (goesOn(from - 1)) at += rows[--from].textContent.length;
  while (goesOn(to)) to++;
  const line = rows.slice(from, to + 1), text = line.map((el) => el.textContent).join('');
  for (const m of text.matchAll(/https?:\/\/[^\s"'<>`│]+/gi)) {
    const url = m[0].replace(/[.,;:!?)\]}]+$/, (end) => (/^\)/.test(end) && m[0].includes('(') ? ')' : ''));
    if (at < m.index || at > m.index + url.length) continue;
    const range = document.createRange(), set = (which, n) => {
      const walk = document.createTreeWalker(TE.paper, NodeFilter.SHOW_TEXT);
      walk.currentNode = line[0];
      for (let node; (node = walk.nextNode()); n -= node.length) if (n <= node.length) { range[which](node, n); return; }
    };
    set('setStart', m.index);
    set('setEnd', m.index + url.length);
    // The nearest character can be far from the mouse: behind the end of the line.
    const hit = [...range.getClientRects()].some((r) => e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom);
    return hit ? { url, range } : null;
  }
  return null;
}

/// Show what a click would open.
function teHover(e) {
  const link = !TE.screen?.mouse && !e.buttons ? teLinkAt(e) : null;
  if (link?.url === TE.hovered) return;
  TE.hovered = link?.url;
  TE.view.classList.toggle('te-link', !!link);
  TE.view.title = link ? 'Open ' + link.url : '';
  if (link && window.Highlight) CSS.highlights.set('te-link', new Highlight(link.range)); else CSS.highlights?.delete('te-link');
}

function teOpen(url) {
  if (BR_HAS && brSet('links') === 'here') brGo(url); else window.open(url, '_blank', 'noopener');
}

// ------------------------------------------------------------------ listening

function teHear() {
  const { view, input } = TE;
  view.addEventListener('keydown', teKey);
  input.addEventListener('input', (e) => { if (!e.isComposing && !TE.picked) { teSend(input.value); input.value = ''; } });
  input.addEventListener('compositionstart', () => input.classList.add('te-composing'));
  input.addEventListener('compositionend', () => { input.classList.remove('te-composing'); teSend(input.value); input.value = ''; });
  input.addEventListener('paste', (e) => { e.preventDefault(); teMenuGone(); tePaste(e.clipboardData.getData('text/plain')); });
  input.addEventListener('focus', () => { view.classList.add('te-in'); teFit(); });
  input.addEventListener('blur', () => view.classList.remove('te-in'));
  const copied = (e) => {
    const text = TE.picked || teSelected();
    if (!text) return;
    e.preventDefault();
    e.stopPropagation();
    e.clipboardData.setData('text/plain', text);
  };
  view.addEventListener('copy', copied);
  view.addEventListener('contextmenu', teMenuHere);
  view.addEventListener('wheel', teWheel, { passive: false });
  view.addEventListener('mousedown', (e) => {
    TE.pressed = teMouse(e, 'down');
    if (TE.pressed || e.button === 1) e.preventDefault();
    if (TE.pressed) teFocus();
  });
  view.addEventListener('mousemove', (e) => { teHover(e); if (TE.screen?.mouse) teMouse(e, 'move'); });
  view.addEventListener('mouseleave', () => { TE.hovered = null; view.classList.remove('te-link'); view.title = ''; CSS.highlights?.delete('te-link'); });
  addEventListener('mouseup', (e) => {
    if (TE.pressed) teMouse(e, 'up');
    else if (e.button === 0 && view.contains(e.target) && !teSelected()) {
      const link = teLinkAt(e);
      if (link && TE.hovered === link.url) teOpen(link.url); else teFocus();
    }
    TE.pressed = false;
  });
  // Anywhere in the app: Ctrl+` goes into the terminal and out of it again, with Shift it opens one more.
  document.addEventListener('keydown', (e) => {
    if (e.code !== 'Backquote' || !e.ctrlKey || e.altKey || e.metaKey || e.isComposing || $('#modal-root').firstChild) return;
    e.preventDefault();
    teToggle(e.shiftKey);
  });
  document.addEventListener('visibilitychange', () => { if (TE.open) teFollow(); });
  new MutationObserver(teFit).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
}

/// Into the terminal; or, when the keyboard is there already, close the panel.
function teToggle(more) {
  if (more && TE.open) teNew();
  else if (TE.open && !TE.box.contains(document.activeElement)) teFocus();
  else teShow(!TE.open);
}
