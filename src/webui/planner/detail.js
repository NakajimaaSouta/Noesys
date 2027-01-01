// The panel with everything about one task or event. It saves each change by itself;
// only something new waits for its Add button.

/// `day`: the one that was clicked, of an event that repeats.
function plOpen(id, day = '') {
  PL.at = day;
  if (PL.open !== id) { PL.notesOpen = false; plPanel().scrollTop = 0; }
  PL.open = id;
  drawPlanner();
  plPanel().focus({ preventScroll: true });
}

/// The panel for something new, with what the page or the caller (`v`) says about it.
function plNew(v = {}) {
  const shown = PL.month === plToday().slice(0, 7) ? plToday() : PL.month + '-01'; // so that it shows in the calendar
  const preset = PL.tab === 'today' ? { when: plToday() } : PL.tab === 'calendar' ? { ...plPreset(), when: shown } : PL.tab === 'project' ? { project: PL.project } : PL.tab === 'trash' ? {} : plPreset();
  PL.draft = { id: 'new', kind: 'task', title: '', notes: '', when: null, start: null, end: null, repeat: null, until: null, skip: [], status: 'todo', priority: 'none', tags: [], project: '', subtasks: [], comments: [], ...preset, ...v };
  for (const k of ['title.new', 'notes.new']) delete PL.typed[k];
  plOpen('new');
  plPanel().querySelector('.pn-dtitle').focus();
}

/// Close it; false when it wasn't open. (Esc, see `bind` in app.js.)
function plClose() {
  const id = PL.open;
  if (!id || !plHere()) return false;
  const at = document.activeElement;
  if (at && plPanel().contains(at)) at.blur(); // saves what is being typed
  PL.open = PL.draft = null;
  drawPlanner();
  const back = PL.body.querySelector(`[data-key^="o${id}."]`) || (PL.back && PL.body.querySelector(`[data-key="${PL.back}"]`)) || $('[data-key=new]');
  PL.back = '';
  if (back) back.focus({ preventScroll: true });
  return true;
}

/// The planner is no longer shown.
function plLeave() {
  const el = $('#pn-detail');
  if (el) el.remove();
  $('#main').classList.remove('pn-split');
  PL.open = PL.draft = PL.rename = null;
}

function plPanel() {
  return $('#pn-detail') || $('#main').appendChild(h('aside', { id: 'pn-detail', tabindex: '-1', hidden: true, 'aria-label': 'Details' }));
}

function drawDetail() {
  const el = plPanel();
  const i = PL.open && PL.tab !== 'trash' ? plFind(PL.open) : null;
  if (!i && PL.items) PL.open = PL.draft = null; // deleted meanwhile
  el.hidden = !i;
  $('#main').classList.toggle('pn-split', !!i);
  if (!i) { el.replaceChildren(); return; }
  const isNew = i.id === 'new', task = i.kind === 'task';

  const title = plText('title.' + i.id, i.title, (t) => (isNew || t.trim() ? plSet(i, { title: t.trim().replace(/\s+/g, ' ') }) : false),
    { class: 'pn-dtitle', rows: '1', maxlength: '300', 'aria-label': 'Title', placeholder: isNew ? 'What is it?' : 'Title' });
  const saveTitle = title.onblur, keys = title.onkeydown;
  title.onblur = () => {
    if (!PL.drawing && !isNew && !title.value.trim()) { delete PL.typed['title.' + i.id]; title.value = i.title; } // no name: the old one stays
    saveTitle();
  };
  if (isNew) title.onkeydown = (e) => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); plAdd(); } else keys(e); };

  const prop = (key, label) => [h('div', { class: 'pn-plabel' }, label || PL_PROPS[key].label), h('div', { class: 'pn-pval' }, plValue(i, key, 'd', label))];
  const props = h('div', { class: 'pn-props' }, (task
    ? [prop('status'), prop('priority'), prop('when'), prop('start'), prop('repeat'), i.repeat ? prop('until') : [], prop('project'), prop('tags'), prop('kind')]
    : [prop('when', 'Starts'), prop('end'), prop('repeat'), i.repeat ? prop('until') : [], prop('project'), prop('tags'), prop('kind')]).flat());

  el.replaceChildren(
    h('div', { class: 'pn-dhead' },
      h('span', { class: 'pn-dim' }, isNew ? (task ? 'New task' : 'New event') : task ? 'Task' : 'Event'), h('span', { class: 'spacer' }),
      isNew ? null : h('button', { type: 'button', class: 'icon-btn sm', html: ICON.trash, title: 'Delete', 'aria-label': 'Delete', onclick: () => plDelete(i) }),
      h('button', { type: 'button', class: 'icon-btn sm', html: ICON.x, title: 'Close (Esc)', 'aria-label': 'Close', onclick: plClose })),
    title, props, isNew || !plRepeats(i) ? '' : plSkips(i), plNotes(i),
    ...(isNew ? [h('div', { class: 'pn-dadd' }, h('button', { type: 'button', class: 'btn', onclick: plClose }, 'Cancel'), h('button', { type: 'button', class: 'btn primary', 'data-key': 'add', onclick: plAdd }, 'Add'))]
      : [task || i.subtasks.length ? plSubtasks(i) : '', plComments(i),
        h('p', { class: 'pn-made' }, `Added ${relTime(i.created)}${i.source === 'noesys' ? ' by Noesys' : ''} · Edited ${relTime(i.updated)}`)]));
}

let plAddingNew = false;
async function plAdd() {
  const d = PL.draft;
  if (!d || plAddingNew) return;
  const typed = (key, old) => (PL.typed[key] ?? old).trim();
  const v = { repeat: d.repeat || 'none', until: d.until || '', kind: d.kind, title: typed('title.new', d.title), notes: typed('notes.new', d.notes), when: d.when || '', project: d.project, tags: d.tags };
  Object.assign(v, d.kind === 'event' ? { end: d.end || '' } : { start: d.start || '', status: d.status, priority: d.priority });
  if (!v.title) { toast('Give it a title', true); plPanel().querySelector('.pn-dtitle').focus(); return; }
  plAddingNew = true;
  const item = await plSend('', { method: 'POST', body: v });
  plAddingNew = false;
  if (!item || PL.draft !== d) return;
  for (const k of ['title.new', 'notes.new']) { clearTimeout(PL.timers[k]); delete PL.typed[k]; }
  PL.draft = null;
  plOpen(item.id); // to go on with subtasks and comments
}

/// Leave the clicked day out of a repeating event, and put days back.
function plSkips(i) {
  const on = PL.at && plOccurrences(i, PL.at, PL.at).some((x) => dayOf(x.when) === PL.at);
  if (!on && !i.skip?.length) return '';
  return h('div', { class: 'pn-skips' },
    on ? h('button', { type: 'button', class: 'pill-btn', 'data-key': 'skip', title: 'Leave out only this day. Other changes here count for all days.', onclick: () => plSet(i, { skip: [PL.at] }) }, `Skip ${plDayName(PL.at)}`) : null,
    (i.skip || []).map((d) => h('button', { type: 'button', class: 'pill-btn', 'data-key': 'unskip.' + d, title: 'Put this day back', 'aria-label': 'Put back ' + plDayName(d), onclick: () => plSet(i, { unskip: [d] }) },
      h('s', {}, plDayName(d)), h('span', { html: ICON.undo }))));
}

const plPart = (title, ...kids) => h('section', { class: 'pn-part' }, h('h3', {}, title), ...kids);

/// The description: Markdown to read, and its text after a click.
function plNotes(i) {
  const key = 'notes.' + i.id, isNew = i.id === 'new';
  const edit = () => { PL.notesOpen = true; drawPlanner(); const f = $('.pn-notes'); f.focus(); };
  if (!PL.notesOpen && !isNew && PL.typed[key] == null) {
    return plPart(['Description', i.notes ? h('button', { type: 'button', class: 'pill-btn', 'data-key': 'n' + i.id, onclick: edit }, 'Edit') : null],
      i.notes ? h('div', { class: 'md pn-md', html: md(i.notes), onclick: (e) => { if (!e.target.closest('a, button, img') && !String(getSelection())) edit(); } })
        : h('button', { type: 'button', class: 'pn-ghost', 'data-key': 'n' + i.id, onclick: edit }, 'Add a description…'));
  }
  const f = plText(key, i.notes, (notes) => plSet(i, { notes }), { class: 'pn-notes', wait: 800, enter: false, rows: '3', maxlength: '10000', 'aria-label': 'Description', placeholder: 'Write a description. Markdown works.' });
  const save = f.onblur;
  f.onblur = async () => {
    if (PL.drawing) return;
    PL.notesOpen = false;
    await save();
    drawPlanner(); // if it couldn't be saved, the text is still in its field
  };
  return plPart('Description', f);
}

function plSubtasks(i) {
  const done = i.subtasks.filter((s) => s.done).length;
  return plPart(['Subtasks', i.subtasks.length ? h('span', { class: 'n' }, `${done}/${i.subtasks.length}`) : null],
    i.subtasks.map((s) => {
      const key = 'sub.' + s.id;
      const f = plText(key, s.title, (title) => (title.trim() ? plSet(i, { set_subtasks: [{ id: s.id, title }] }) : plSet(i, { delete_subtasks: [s.id] })),
        { class: 'pn-stitle', rows: '1', maxlength: '300', 'aria-label': 'Subtask' });
      return h('div', { class: 'pn-sub' + (s.done ? ' done' : '') },
        h('button', { type: 'button', class: 'pn-check' + (s.done ? ' on' : ''), role: 'checkbox', 'aria-checked': String(s.done), 'aria-label': 'Done: ' + s.title, 'data-key': 'c' + s.id,
          html: s.done ? ICON.check : '', onclick: () => plSet(i, { set_subtasks: [{ id: s.id, done: !s.done }] }) }),
        f, h('button', { type: 'button', class: 'icon-btn sm', html: ICON.x, title: 'Delete', 'aria-label': 'Delete subtask ' + s.title, onclick: () => plSet(i, { delete_subtasks: [s.id] }) }));
    }),
    h('div', { class: 'pn-sub' }, h('span', { class: 'pn-plus', html: ICON.plus }),
      plAddField('input', 'addsub.' + i.id, (t) => plSet(i, { add_subtasks: [t] }), { class: 'pn-stitle', maxlength: '300', 'aria-label': 'Add a subtask', placeholder: 'Add a subtask' })));
}

function plComments(i) {
  const add = plAddField('textarea', 'addcom.' + i.id, (comment) => plSet(i, { comment }), { rows: '1', maxlength: '5000', 'aria-label': 'Add a comment', placeholder: 'Add a comment' });
  return plPart(['Comments', i.comments.length ? h('span', { class: 'n' }, String(i.comments.length)) : null],
    i.comments.map((c) => {
      const key = 'com.' + c.id, editing = PL.typed[key] != null;
      const edit = () => { PL.typed[key] = c.text; drawPlanner(); $('.pn-cedit').focus(); };
      return h('div', { class: 'pn-comment' },
        h('div', { class: 'pn-chead' }, h('b', {}, c.source === 'noesys' ? 'Noesys' : 'You'), h('span', { class: 'pn-dim', title: new Date(c.created).toLocaleString() }, relTime(c.created)), h('span', { class: 'spacer' }),
          h('button', { type: 'button', class: 'icon-btn sm', html: ICON.more, title: 'Edit or delete', 'aria-label': 'Edit or delete the comment', 'data-key': 'cm' + c.id, onclick: (e) => menu(e.currentTarget, [
            { label: 'Edit', icon: ICON.edit, run: edit },
            { label: 'Delete', icon: ICON.trash, danger: true, run: () => plSet(i, { delete_comments: [c.id] }) }]) })),
        editing ? plCommentEdit(i, c, key) : h('div', { class: 'md pn-md', html: md(c.text) }));
    }),
    h('div', { class: 'pn-addcom' }, add, h('button', { type: 'button', class: 'icon-btn sm', html: ICON.up, title: 'Send (Enter)', 'aria-label': 'Send the comment', onclick: () => add.submit2() })));
}

function plCommentEdit(i, c, key) {
  const f = plText(key, c.text, (text) => (text.trim() ? plSet(i, { set_comments: [{ id: c.id, text }] }) : false), { keep: true, class: 'pn-notes pn-cedit', rows: '1', maxlength: '5000', 'aria-label': 'Edit the comment' });
  const save = f.onblur;
  f.onblur = async () => {
    if (PL.drawing) return;
    if (!(PL.typed[key] ?? '').trim()) delete PL.typed[key]; // emptied: it stays as it was
    await save();
    drawPlanner();
  };
  return f;
}
