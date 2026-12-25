// List: the tasks as a table. A click on a name opens the task, on any other cell edits it.

const PL_COLS = ['status', 'priority', 'when', 'project', 'tags'];

function drawTable(el) {
  const tasks = plTasks();
  if (!tasks.length) { el.append(plNoTasks()); return; }
  const open = tasks.filter((i) => i.status !== 'done'), done = plDone(tasks);
  // Asked for something in particular: finished tasks are part of the answer.
  const showDone = PL.showDone || !!PL.query || plActive().status.includes('done');
  const rows = [...open, ...(showDone ? done : [])];
  const body = h('tbody', {}, open.slice(0, PL.max).map(plTableRow));
  if (!open.length) body.append(h('tr', {}, h('td', { colspan: String(PL_COLS.length + 1), class: 'pn-hint' }, 'Nothing left to do.')));
  if (done.length) {
    body.append(h('tr', { class: 'pn-group' }, h('td', { colspan: String(PL_COLS.length + 1) },
      h('button', { type: 'button', 'data-key': 'done', 'aria-expanded': String(showDone), onclick: () => { PL.showDone = !showDone; plKeepView(); drawPlanner(); } },
        h('span', { class: 'pn-chev' + (showDone ? ' open' : ''), html: ICON.chev }), 'Done', h('span', { class: 'n' }, String(done.length))))));
    if (showDone) body.append(...done.slice(0, Math.max(0, PL.max - open.length)).map(plTableRow));
  }
  const head = (key, label) => {
    const on = PL.sort && PL.sort.key === key;
    return h('th', { scope: 'col', class: 'pc-' + key, 'aria-sort': on ? (PL.sort.down ? 'descending' : 'ascending') : 'none' },
      h('button', { type: 'button', 'data-key': 'h.' + key, title: 'Sort by ' + label.toLowerCase(), onclick: () => plSort(key) }, label, on ? h('span', { class: 'pn-dir' }, PL.sort.down ? '↓' : '↑') : null));
  };
  el.append(h('div', { class: 'pn-scroll' }, h('table', { class: 'pn-table' },
    h('thead', {}, h('tr', {}, head('title', 'Name'), PL_COLS.map((k) => head(k, PL_PROPS[k].label)))), body)));
  if (rows.length > PL.max) el.append(h('button', { type: 'button', class: 'pill-btn pn-more', 'data-key': 'more', onclick: () => { PL.max += PL_ROWS; drawPlanner(); } }, `Show more (${rows.length - PL.max} left)`));
  el.append(h('p', { class: 'pn-count' }, plural(tasks.length, 'task')));
}

function plTableRow(i) {
  const start = () => { PL.rename = i.id; drawPlanner(); const f = $('.pn-rename'); f.focus(); f.select(); };
  let name;
  if (PL.rename === i.id) {
    const key = 'rename.' + i.id;
    const field = plText(key, i.title, (title) => (title.trim() ? plSet(i, { title }) : false), { tag: 'input', class: 'pn-rename', maxlength: '300', 'aria-label': 'Name' });
    const save = field.onblur;
    field.onblur = () => {
      if (PL.drawing) return;
      PL.rename = null;
      if (!(PL.typed[key] ?? i.title).trim()) delete PL.typed[key]; // no name: the old one stays
      save();
      drawPlanner();
    };
    name = field;
  } else {
    name = [h('button', { type: 'button', class: 'pn-open', 'data-key': `o${i.id}.`, onclick: () => plOpen(i.id), onkeydown: (e) => { if (e.key === 'F2') { e.preventDefault(); start(); } } },
      h('span', { class: 'pn-title' }, PL.typed['rename.' + i.id] ?? i.title), plMarks(i)),
    h('button', { type: 'button', class: 'icon-btn sm pn-ren', html: ICON.edit, title: 'Rename (F2)', 'aria-label': 'Rename ' + i.title, 'data-key': 'r' + i.id, onclick: start })];
  }
  return h('tr', { class: (i.status === 'done' ? 'done' : '') + (PL.open === i.id ? ' on' : ''), 'data-id': i.id },
    h('td', { class: 'pc-title' }, h('div', { class: 'pn-name' }, plCheck(i), name)),
    PL_COLS.map((k) => h('td', { class: 'pc-' + k }, plValue(i, k, 't'))));
}
