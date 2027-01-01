// How each property is shown and edited. The table, the board and the panel use the
// same ones, so a property looks and works the same everywhere.

/// `popup`, and then: `onclose` however it closes, and the keyboard back where it was.
function plPopup(anchor, el, onclose) {
  const key = anchor.dataset.key;
  popup(anchor, el);
  const gone = new MutationObserver(() => {
    if (el.isConnected) return;
    gone.disconnect();
    if (key && document.activeElement === document.body) {
      const back = [...document.querySelectorAll('[data-key]')].find((x) => x.dataset.key === key);
      if (back) back.focus({ preventScroll: true });
    }
    if (onclose) onclose();
  });
  gone.observe($('#menu-root'), { childList: true });
  el.addEventListener('keydown', (e) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const all = [...el.querySelectorAll('button.mi, input[type=text]')], at = all.indexOf(document.activeElement);
    if (at < 0) return;
    e.preventDefault();
    all[(at + (e.key === 'ArrowDown' ? 1 : all.length - 1)) % all.length].focus();
  });
  return el;
}

/// Choose from `options` ([value, what to show]). With `multi` it stays open.
function plChoose(anchor, label, options, isOn, pick, { multi = false, foot = null } = {}) {
  const list = h('div', { class: 'pn-list' });
  const draw = () => {
    const at = [...list.children].indexOf(document.activeElement);
    list.replaceChildren(...options.map(([v, show]) => h('button', { type: 'button', class: 'mi', role: multi ? 'menuitemcheckbox' : 'menuitemradio', 'aria-checked': String(isOn(v)),
      onclick: () => { if (!multi) closeMenu(); pick(v); if (multi) draw(); } },
    h('span', { class: 'pn-opt' }, show), isOn(v) ? h('span', { class: 'tick', html: ICON.check }) : null)));
    if (at >= 0) list.children[at].focus();
  };
  draw();
  plPopup(anchor, h('div', { class: 'menu pn-pop', role: 'menu', 'aria-label': label }, list, foot));
  (list.querySelector('[aria-checked=true]') || list.firstChild).focus();
}

/// A day and maybe a time. It is saved when this closes; Esc leaves it as it was.
/// `base`: the day a time alone belongs to.
function plChooseDate(anchor, label, value, save, { clear = true, base = plToday() } = {}) {
  let cancelled = false;
  const day = h('input', { type: 'date', value: value ? dayOf(value) : '', max: '9999-12-31', 'aria-label': label });
  const time = h('input', { type: 'time', value: timeOf(value), 'aria-label': label + ' time' });
  const set = (d) => { day.value = d; closeMenu(); };
  const quick = (name, n) => h('button', { type: 'button', class: 'mi', onclick: () => set(plAfter(plToday(), n)) }, h('span', {}, name), h('span', { class: 'pn-dim' }, plDate(plAfter(plToday(), n)).toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short' })));
  const box = h('div', { class: 'menu pn-pop pn-datepop', role: 'dialog', 'aria-label': label },
    h('div', { class: 'pn-dates' }, day, time), quick('Today', 0), quick('Tomorrow', 1), quick('In a week', 7),
    clear && value ? h('button', { type: 'button', class: 'mi', onclick: () => { time.value = ''; set(''); } }, 'Clear') : null);
  box.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') cancelled = true;
    if (e.key === 'Enter' && e.target.tagName === 'INPUT') { e.preventDefault(); closeMenu(); }
  });
  plPopup(anchor, box, () => {
    if (cancelled || day.validity.badInput || time.validity.badInput) return; // half typed
    const d = day.value || (time.value ? base : '');
    const v = d && time.value ? `${d}T${time.value}` : d;
    if (v !== (value || '') && (v || clear)) save(v);
  });
  day.focus();
}

// ---- tags

const plTag = (name) => h('span', { class: 'pn-tag c-' + ((plTagOf(name) || {}).color || 'gray') }, name);

/// Choose tags, make one (`create`), and with the button beside a tag rename, colour or delete it.
function plChooseTags(anchor, isOn, pick, create) {
  const box = h('div', { class: 'menu pn-pop pn-tagpop', role: 'dialog', 'aria-label': 'Tags' });
  const q = h('input', { type: 'text', class: 'pn-input', maxlength: '40', 'aria-label': 'Find a tag', placeholder: create ? 'Find or create a tag' : 'Find a tag' });
  const list = h('div', { class: 'pn-list' });
  const typed = () => q.value.trim().replace(/^#+/, '').replace(/,/g, ' ').trim();
  const choose = async (name) => { q.value = ''; q.focus(); await pick(name); drawList(); };
  const found = () => PL.tags.filter((t) => t.name.toLowerCase().includes(typed().toLowerCase())).sort((a, b) => a.name.localeCompare(b.name));
  const drawList = () => {
    const tags = found(), isNew = create && typed() && !plTagOf(typed());
    list.replaceChildren(...tags.map((t) => h('div', { class: 'pn-tagrow' },
      h('button', { type: 'button', class: 'mi', role: 'menuitemcheckbox', 'aria-checked': String(isOn(t.name)), 'aria-label': t.name, onclick: () => choose(t.name) },
        plTag(t.name), isOn(t.name) ? h('span', { class: 'tick', html: ICON.check }) : null),
      h('button', { type: 'button', class: 'icon-btn sm', html: ICON.more, 'aria-label': 'Edit tag ' + t.name, title: 'Rename, colour, delete', onclick: () => edit(t) }))),
    isNew ? h('button', { type: 'button', class: 'mi', onclick: () => choose(typed()) }, h('span', { class: 'pn-dim' }, 'Create'), h('span', { class: 'pn-tag c-gray' }, typed())) : '',
    !tags.length && !isNew ? h('p', { class: 'pn-hint' }, PL.tags.length ? 'No tag matches.' : create ? 'Type a name to make the first tag.' : 'There are no tags yet.') : '');
  };
  const back = () => { box.replaceChildren(q, list); drawList(); q.focus(); };
  const edit = (tag) => {
    const name = h('input', { type: 'text', class: 'pn-input', maxlength: '40', value: tag.name, 'aria-label': 'Tag name' });
    const send = async (...a) => { if (await plTagSend(tag.name, ...a) && box.isConnected) back(); };
    const rename = () => { const v = name.value.trim(); if (v && v !== tag.name) send('PATCH', { name: v }); else back(); };
    name.onkeydown = (e) => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); rename(); } };
    const uses = PL.items.filter((i) => i.tags.includes(tag.name)).length;
    box.replaceChildren(h('div', { class: 'pn-tagedit' }, name, h('button', { type: 'button', class: 'btn', onclick: rename }, 'Save')),
      h('div', { class: 'pn-colors', role: 'group', 'aria-label': 'Colour' }, PL.colors.map((c) => h('button', { type: 'button', class: `pn-color c-${c}` + (c === tag.color ? ' on' : ''), title: c, 'aria-label': c, 'aria-pressed': String(c === tag.color),
        onclick: () => send('PATCH', { color: c }) }))),
      h('button', { type: 'button', class: 'mi danger', onclick: async () => {
        if (!uses) { send('DELETE'); return; }
        closeMenu();
        if (await confirm2('Delete the tag?', `"${tag.name}" will be taken off ${plural(uses, 'item')}. The items stay.`)) plTagSend(tag.name, 'DELETE');
      } }, h('span', { html: ICON.trash }), 'Delete tag'));
    name.focus(); name.select();
  };
  q.oninput = drawList;
  q.onkeydown = (e) => {
    if (e.key !== 'Enter' || e.isComposing) return;
    e.preventDefault();
    const name = typed() && ((plTagOf(typed()) || {}).name || (create ? typed() : (found()[0] || {}).name));
    if (name) choose(name);
  };
  drawList();
  box.append(q, list);
  plPopup(anchor, box);
  q.focus();
}

// ---- the properties

const plStatus = (s) => h('span', { class: 'pn-status s-' + s }, PL_STATUS.find((x) => x[0] === s)[1]);
const plPriority = (p) => (p === 'none' ? null : h('span', { class: 'pn-prio p-' + p }, PL_PRIORITY.find((x) => x[0] === p)[1]));
const plProject = (name) => h('span', { class: 'pn-proj' }, h('span', { html: ICON.folder }), h('span', { class: 'pn-cut' }, name));
const plWhenEl = (i, text = plWhen(i.when)) => h('span', { class: 'pn-when' + (plOverdue(i) ? ' late' : ''), title: plOverdue(i) ? 'Overdue' : null }, text);
const plRepeatName = (r) => PL_REPEAT.find((x) => x[0] === r)[1];
const plRepeatText = (i) => 'Repeats ' + plRepeatName(i.repeat).replace(/^E/, 'e') + (i.until ? ', until ' + plWhen(i.until) : '');
const plKinds = [['task', 'Task'], ['event', 'Event']];
const plProjects = () => [['', 'No project'], ...S.projects.map((p) => [p.id, plProject(p.name)])];

/// `show`: the value, null for none. `edit`: opens its editor at `anchor`.
const PL_PROPS = {
  status: { label: 'Status', show: (i) => plStatus(i.status),
    edit: (i, a) => plChoose(a, 'Status', PL_STATUS.map(([k]) => [k, plStatus(k)]), (v) => v === i.status, (status) => plFinish(i, status)) },
  priority: { label: 'Priority', show: (i) => plPriority(i.priority),
    edit: (i, a) => plChoose(a, 'Priority', [...PL_PRIORITY].reverse().map(([k, name]) => [k, plPriority(k) || name]), (v) => v === i.priority, (priority) => plSet(i, { priority })) },
  when: { label: 'Due', show: (i) => i.when && plWhenEl(i),
    edit: (i, a) => plChooseDate(a, i.kind === 'event' ? 'Starts' : 'Due', i.when, (when) => plSet(i, i.id === 'new' && i.end ? { when, end: plMoved(i.when, when, i.end) } : { when }), { clear: i.kind === 'task' }) },
  start: { label: 'Start', show: (i) => i.start && plWhen(i.start), edit: (i, a) => plChooseDate(a, 'Start', i.start, (start) => plSet(i, { start })) },
  repeat: { label: 'Repeats', show: (i) => i.repeat && plRepeatName(i.repeat),
    edit: (i, a) => plChoose(a, 'Repeats', PL_REPEAT, (v) => v === (i.repeat || 'none'), (repeat) => plSet(i, { repeat, ...(repeat !== 'none' && !i.when ? { when: plToday() } : {}) })) },
  until: { label: 'Until', show: (i) => i.until && plWhen(i.until),
    edit: (i, a) => plChooseDate(a, 'Until', i.until, (until) => plSet(i, { until: dayOf(until) })) },
  end: { label: 'Ends', show: (i) => i.end && plWhen(i.end), edit: (i, a) => plChooseDate(a, 'Ends', i.end, (end) => plSet(i, { end }), { base: dayOf(i.when) }) },
  project: { label: 'Project', show: (i) => { const p = plProjectOf(i); return p && plProject(p.name); },
    edit: (i, a) => plChoose(a, 'Project', plProjects(), (v) => v === (plProjectOf(i) ? i.project : ''), (project) => plSet(i, { project })) },
  tags: { label: 'Tags', show: (i) => (i.tags.length ? i.tags.map(plTag) : null),
    edit: (i, a) => {
      const now = () => (plFind(i.id) || i).tags;
      const has = (name) => now().some((t) => plSame(t, name));
      plChooseTags(a, has, (name) => plSet(i, () => ({ tags: has(name) ? now().filter((t) => !plSame(t, name)) : [...now(), name] })), true);
    } },
  kind: { label: 'Type', show: (i) => plKinds.find((k) => k[0] === i.kind)[1],
    edit: (i, a) => plChoose(a, 'Type', plKinds, (v) => v === i.kind, (kind) => {
      if (kind === i.kind) return;
      // An event needs a day; a task has no end, and an event no start of the work.
      plSet(i, kind === 'event' ? { kind, start: '', ...(i.when ? {} : { when: plToday() }) } : { kind, end: '' });
    }) },
};

/// Where the end goes when the start moves from `from` to `to`, so that an event stays
/// as long. The server does it for what is saved; this is for a draft.
function plMoved(from, to, end) {
  const ms = (w) => Date.parse((w.length > 10 ? w : w + 'T00:00') + ':00Z'); // as if UTC: no clock change in between
  if (!from || !to || !end || from.length !== to.length || end.length !== to.length) return '';
  return new Date(ms(end) + ms(to) - ms(from)).toISOString().slice(0, to.length);
}

/// The value of a property; a click edits it. `place` tells apart the same one shown twice.
function plValue(i, key, place, label = PL_PROPS[key].label) {
  const p = PL_PROPS[key], shown = p.show(i);
  const b = h('button', { type: 'button', class: 'pn-val' + (shown ? '' : ' none'), 'data-key': `${place}.${key}.${i.id}`, 'aria-haspopup': 'true' }, shown || 'Empty');
  b.setAttribute('aria-label', `${label}: ${b.textContent}`);
  if (key === 'tags' && shown) b.setAttribute('aria-label', 'Tags: ' + i.tags.join(', '));
  b.onclick = () => p.edit(plFind(i.id) || i, b);
  return b;
}

/// What a task has besides its properties.
function plMarks(i) {
  const mark = (icon, title, n) => h('span', { class: 'pn-mark', title }, h('span', { html: icon }), n);
  const done = i.subtasks.filter((s) => s.done).length;
  return [
    i.repeat ? mark(ICON.redo, plRepeatText(i)) : null,
    i.subtasks.length ? mark(ICON.review, `${done} of ${plural(i.subtasks.length, 'subtask')} done`, `${done}/${i.subtasks.length}`) : null,
    i.comments.length ? mark(ICON.chat, plural(i.comments.length, 'comment'), String(i.comments.length)) : null,
    i.notes ? mark(ICON.note, 'Has a description') : null,
  ];
}

/// Give a task a status. One that repeats goes to its next date when it is done.
async function plFinish(i, status) {
  const now = await plSet(i, { status });
  if (now && status === 'done' && now.repeat && now.status !== 'done') toast(`Done. Next: ${plWhen(now.when)}`);
}

/// The box that finishes a task, or opens it again.
function plCheck(i) {
  const done = i.status === 'done';
  return h('button', { type: 'button', class: 'pn-check' + (done ? ' on' : ''), role: 'checkbox', 'aria-checked': String(done), 'aria-label': 'Done: ' + i.title,
    'data-key': 'c' + i.id, html: done ? ICON.check : '', onclick: () => plFinish(i, done ? 'todo' : 'done') });
}

/// A field for text. What is typed is kept in PL.typed until `save(text)` agrees, so
/// that a redraw doesn't lose it. When saving fails the old text comes back, or with
/// `wait` or `keep` (longer texts) what was typed stays. It saves when it is left, and with
/// `wait` also that many ms after the last key. `enter`: Enter saves. Esc
/// takes back what was typed, but not with `wait`: there most of it is saved already.
function plText(key, saved, save, { tag = 'textarea', wait = 0, keep = false, enter = true, ...attrs } = {}) {
  const el = h(tag, { 'data-key': key, ...attrs });
  el.value = PL.typed[key] ?? saved;
  const commit = async () => {
    clearTimeout(PL.timers[key]);
    const v = PL.typed[key];
    if (v == null) return;
    if (v.trim() === PL.saved[key].trim() || await save(v)) {
      PL.saved[key] = v;
      const at = document.activeElement;
      if (PL.typed[key] === v && !(at && at.dataset.key === key)) delete PL.typed[key];
    } else if (!wait && !keep) {
      delete PL.typed[key];
      drawPlanner();
    }
  };
  PL.saved[key] = saved;
  el.oninput = () => {
    PL.typed[key] = el.value;
    clearTimeout(PL.timers[key]);
    if (wait) PL.timers[key] = setTimeout(commit, wait);
  };
  el.onblur = () => (PL.drawing ? null : commit());
  el.onkeydown = (e) => {
    if (e.isComposing) return;
    if (e.key === 'Enter' && enter && !e.shiftKey) { e.preventDefault(); el.blur(); }
    if (e.key === 'Escape') {
      e.stopPropagation(); // the panel stays open
      if (!wait) { delete PL.typed[key]; el.value = saved; }
      el.blur();
    }
  };
  return el;
}
PL.timers = {};
PL.saved = {}; // what the server has, by the same key
