// Looking through what a chat changed: keep or undo each part, then commit the files.
'use strict';

/// The review that is open: its chat, and how to load it again. There is one at a time.
let REVIEW = null;

/// The chat's files may be different now: a reply has ended, or was reverted.
const reviewNews = (chat) => { if (REVIEW && REVIEW.chat === chat) REVIEW.load(); };

/// `busy()`: a reply is running. `changed()`: files on disk were changed here.
/// `all`: what the chat changed in total, for "Show everything".
function reviewDialog(chat, { busy = () => false, changed = () => {}, all = [] } = {}) {
  const url = `/api/chats/${chat}/review`;
  const list = h('div', { class: 'rw-list' }, h('div', { class: 'typing', 'aria-label': 'Loading' }, h('i'), h('i'), h('i')));
  const status = h('p', { class: 'rw-sum', role: 'status' });
  const keepAll = h('button', { type: 'button', class: 'btn', onclick: () => act(null, 'keep', open()) }, 'Keep all');
  const message = h('textarea', { class: 'st-textarea rw-msg', rows: '2', maxlength: '10000', placeholder: 'What does this commit do?', 'aria-label': 'Commit message', oninput: () => foot(),
    onkeydown: (e) => { if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !go.disabled) { e.preventDefault(); commit(); } } });
  const go = h('button', { type: 'button', class: 'btn primary', onclick: () => commit() });
  const where = h('span', { class: 'rw-where' });
  const problem = h('div', { class: 'error-box rw-problem', role: 'alert', hidden: true });
  const bottom = h('div', { class: 'rw-foot', hidden: true }, message, h('div', { class: 'rw-go' }, where, go));
  const m = modal('Review changes', h('div', { class: 'rw' }, h('div', { class: 'rw-top' }, status, keepAll), list, problem, bottom), { onclose: () => { if (REVIEW === mine) REVIEW = null; } });
  m.el.classList.add('diff-modal', 'review-modal');

  let data = null, working = false, asked = 0;
  /// What the user opened, closed and unticked, by file.
  const shut = new Map(), out = new Set();
  const open = () => data.files.filter((f) => f.open);
  const chosen = () => data.files.filter((f) => f.commit && !out.has(f.file));
  const seen = (files) => files.map(({ file, print }) => ({ file, print }));
  const mine = REVIEW = { chat, load };

  async function load() {
    const n = ++asked;
    try {
      const d = await api(url);
      if (n === asked && !working) { data = d; draw(); }
    } catch (e) { if (!data) list.replaceChildren(h('div', { class: 'error-box' }, e.message)); else fail(e.message); }
  }

  function fail(text) {
    problem.textContent = text;
    problem.hidden = !text;
    if (text) problem.scrollIntoView({ block: 'nearest' });
  }

  /// Send a decision or a commit. The answer is the whole review as it is now.
  async function send(path, body, then) {
    if (working) return;
    working = true;
    asked++;
    fail('');
    draw();
    let failed = null;
    try { data = await api(path, { method: 'POST', body }); } catch (e) { failed = e; }
    working = false;
    if (!m.el.isConnected) return void (failed && toast(failed.message, true));
    draw();
    if (failed) { await load(); fail(failed.message); } else then();
  }

  /// `part`: its number, or null for whole files. `from`: the button, to stay near it.
  function act(part, step, files, from) {
    const at = from ? [...list.querySelectorAll('[data-act]')].indexOf(from) : -1;
    return send(url, { step, part, files: seen(files) }, () => {
      if (step !== 'keep') changed();
      const next = [...list.querySelectorAll('[data-act]')];
      if (at >= 0) (next[Math.min(at, next.length - 1)] || message).focus();
    });
  }

  function commit() {
    const files = chosen();
    send(`/api/chats/${chat}/commit`, { files: seen(files), message: message.value }, () => {
      message.value = '';
      foot();
      toast(`Committed ${plural(files.length, 'file')} as ${data.commit}`);
    });
  }

  function foot() {
    const n = data && data.git ? chosen().length : 0;
    bottom.hidden = !(data && data.git && data.files.some((f) => f.commit));
    go.textContent = working ? 'Working…' : n ? `Commit ${plural(n, 'file')}` : 'Commit';
    go.disabled = working || busy() || !n || !message.value.trim();
  }

  function drawPart(f, p, i) {
    const lines = p.diff.split('\n');
    // The first line that is different, not the first one shown.
    const line = Number(/\+(\d+) @@/.exec(lines[0])[1]) + lines.slice(1).findIndex((l) => l[0] !== ' ');
    const what = `${baseName(f.path)}, line ${line}`;
    const button = (step, label, title) => h('button', { type: 'button', class: 'link-btn', 'data-act': step, disabled: working || busy(), title, 'aria-label': `${label}: ${what}`, onclick: (e) => act(i, step, [f], e.currentTarget) }, label);
    return h('section', { class: 'rw-part', 'aria-label': what },
      h('div', { class: 'rw-bar' }, h('span', {}, `Line ${line}`),
        // The buttons of the file do the same when this is all of it.
        ...(f.parts.length > 1 ? [button('undo', 'Undo', 'Put back the lines from before'), button('keep', 'Keep', 'Accept this part')] : [])),
      diffLines({ diff: lines.slice(1).join('\n') }));
  }

  function drawFile(f) {
    const off = working || busy();
    const button = (step, label, title) => h('button', { type: 'button', class: 'link-btn', 'data-act': step, disabled: off, title, 'aria-label': `${label}: ${f.path}`, onclick: (e) => { e.preventDefault(); act(null, step, [f], e.currentTarget); } }, label);
    const state = f.open ? null : h('span', { class: 'rw-state' }, h('span', { html: f.undone ? ICON.undo : ICON.check }), f.undone ? 'Undone' : 'Kept');
    const head = [
      f.commit ? h('input', { type: 'checkbox', class: 'rw-pick', checked: !out.has(f.file), disabled: off, title: 'Include in the commit', 'aria-label': 'Include in the commit: ' + f.path,
        onclick: (e) => e.stopPropagation(), onchange: (e) => { if (e.target.checked) out.delete(f.file); else out.add(f.file); foot(); } }) : null,
      f.open ? h('span', { class: 'pl-chev', html: ICON.chev }) : null,
      h('span', { class: 'df-path', title: f.path }, h('bdi', {}, f.path)),
      f.kind === 'edited' || (f.undone && !f.open) ? null : h('span', { class: 'badge' }, f.kind),
      f.shared ? h('span', { class: 'ch-shared', title: 'Another chat may have changed this file too. Its changes are shown here as well.' }, h('span', { html: ICON.warn }), 'shared') : null,
      state, f.open && !f.note ? h('span', { class: 'df-n' }, ...plusMinus(f)) : null,
      h('span', { class: 'rw-act' }, f.back ? button('back', 'Take back', 'Take the last step in this file back') : null,
        f.open ? button('undo', f.parts.length > 1 ? 'Undo all' : 'Undo', 'Put the whole file back') : null,
        f.open ? button('keep', f.parts.length > 1 ? 'Keep all' : 'Keep', 'Accept the whole file') : null)];
    if (!f.open) return h('div', { class: 'df-file rw-done' }, h('div', { class: 'rw-head' }, head));
    // Its parts are drawn when it is opened: there can be many long files.
    const d = h('details', { class: 'df-file' }, h('summary', { class: 'rw-head' }, head));
    const fill = () => { if (d.open && d.children.length < 2) d.append(...(f.note ? [h('p', { class: 'df-note' }, f.note)] : f.parts.map((p, i) => drawPart(f, p, i)))); };
    d.open = !(shut.get(f.file) ?? data.files.length > 5);
    fill();
    d.addEventListener('toggle', () => { shut.set(f.file, !d.open); fill(); });
    return d;
  }

  function draw() {
    if (!data) return;
    const body = m.el.querySelector('.modal-body'), top = body.scrollTop;
    const n = open().length, git = data.git;
    keepAll.hidden = n < 2;
    keepAll.disabled = working || busy();
    status.textContent = busy() ? 'A reply is running. You can decide when it is done.'
      : n ? `${plural(n, 'file')} to look at. Undo puts lines back on disk, Keep accepts them.`
        : data.files.some((f) => f.commit) ? 'Everything is looked at and ready to commit.' : 'Nothing left to look at.';
    list.replaceChildren(...data.files.map(drawFile));
    if (!n && all.length) list.append(h('button', { type: 'button', class: 'link-btn rw-all', onclick: () => diffDialog(all) }, 'Show everything this chat changed'));
    if (git) where.textContent = [git.branch ? 'On ' + git.branch : '', git.others ? `${plural(git.others, 'other changed file')} will be left out` : ''].filter(Boolean).join(' · ');
    if (data.problem) list.append(h('p', { class: 'df-note' }, 'To commit from here, Git has to work in this folder. It said: ' + data.problem));
    foot();
    body.scrollTop = top;
  }

  load();
}
