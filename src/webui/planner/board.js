// Board: the tasks by status. Dragging a card, or its menu, changes the status.

/// Cards shown per column; "Show more" adds as many again.
const PL_CARDS = 50;

function drawBoard(el) {
  const tasks = plTasks(), only = plActive().status;
  el.append(h('div', { class: 'pn-board' }, PL_STATUS.map(([status, label]) => {
    const all = status === 'done' ? plDone(tasks) : tasks.filter((i) => i.status === status);
    const max = PL.cards[status] || PL_CARDS, hidden = only.length && !only.includes(status);
    const col = h('section', { class: 'pn-col', 'aria-label': label, 'data-status': status },
      h('h2', {}, plStatus(status), h('span', { class: 'n' }, hidden ? '' : String(all.length))),
      h('div', { class: 'pn-coladd' }, h('span', { html: ICON.plus }),
        plAddField('input', 'col.' + status, (title) => plAddTask(title, { ...plPreset(), status }), { maxlength: '300', 'aria-label': `Add a task to ${label}`, placeholder: 'New task' })),
      h('div', { class: 'pn-cards' }, all.slice(0, max).map(plCard),
        all.length > max ? h('button', { type: 'button', class: 'pill-btn', 'data-key': 'more.' + status, onclick: () => { PL.cards[status] = max + PL_CARDS; drawPlanner(); } }, `Show more (${all.length - max} left)`) : null,
        all.length ? null : h('p', { class: 'pn-none' }, hidden ? 'Hidden by the status filter' : 'No tasks')));
    const ours = (e) => [...e.dataTransfer.types].includes('application/x-noesys-task');
    col.addEventListener('dragover', (e) => { if (ours(e)) { e.preventDefault(); e.dataTransfer.dropEffect = 'move'; col.classList.add('over'); } });
    col.addEventListener('dragleave', (e) => { if (!col.contains(e.relatedTarget)) col.classList.remove('over'); });
    col.addEventListener('drop', (e) => {
      if (!ours(e)) return;
      e.preventDefault();
      col.classList.remove('over');
      const i = plFind(e.dataTransfer.getData('application/x-noesys-task'));
      if (i && i.status !== status) plSet(i, { status });
    });
    return col;
  })));
}

function plCard(i) {
  const meta = [i.when ? plWhenEl(i) : null, ...plChips(i, 3)].filter(Boolean);
  const card = h('div', { class: 'pn-card' + (i.status === 'done' ? ' done' : '') + (PL.open === i.id ? ' on' : ''), draggable: 'true',
    onclick: (e) => { if (!e.target.closest('button')) plOpen(i.id); } },
  h('button', { class: 'pn-open', 'data-key': `o${i.id}.`, onclick: () => plOpen(i.id) }, h('span', { class: 'pn-title' }, i.title)),
  h('button', { class: 'icon-btn sm', html: ICON.more, 'aria-label': 'Move ' + i.title, title: 'Move or delete', 'data-key': 'm' + i.id,
    onclick: (e) => menu(e.currentTarget, [{ heading: 'Move to' },
      ...PL_STATUS.map(([status, label]) => ({ label, checked: i.status === status, run: () => { if (i.status !== status) plSet(i, { status }); } })),
      { sep: true }, { label: 'Delete', icon: ICON.trash, danger: true, run: () => plDelete(i) }]) }),
  meta.length ? h('div', { class: 'pn-meta' }, meta) : null);
  card.addEventListener('dragstart', (e) => { e.dataTransfer.setData('application/x-noesys-task', i.id); e.dataTransfer.effectAllowed = 'move'; card.classList.add('drag'); });
  card.addEventListener('dragend', () => card.classList.remove('drag'));
  return card;
}
