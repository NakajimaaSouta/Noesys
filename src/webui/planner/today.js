// Today: what is late, what is on today, and beside it the next days.

const plSection = (title, list, { cls = '', day } = {}) => (list.length ? h('section', { class: 'pn-sec ' + cls },
  h('h2', {}, title, h('span', { class: 'n' }, String(list.length))), h('div', { class: 'pn-rows' }, list.map((i) => plRow(i, day)))) : null);

function drawToday(el) {
  const today = plToday();
  const all = plExpand(PL.items, today, plAfter(today, 7)).sort(plOrder);
  const late = all.filter((i) => plOverdue(i) && dayOf(i.when) < today);
  const due = all.filter((i) => plOnDay(i, today));
  // Events first, then what is open, then what is done.
  const step = (i) => (i.kind === 'event' ? 0 : i.status !== 'done' ? 1 : 2);
  const now = due.sort((a, b) => step(a) - step(b));
  const doing = all.filter((i) => i.kind === 'task' && i.status === 'doing' && !late.includes(i) && !now.includes(i));
  const main = h('div', {}, plSection('Overdue', late, { cls: 'late' }),
    plSection('Today', now, { day: today }) || h('section', { class: 'pn-sec' }, h('h2', {}, 'Today'), h('p', { class: 'pn-none' }, 'Nothing is planned for today.')),
    plSection('In progress', doing));
  // Each thing once, on its first day: an event of several days says until when.
  const next = [];
  for (let n = 1; n <= 7; n++) {
    const day = plAfter(today, n);
    const list = all.filter((i) => i.when && dayOf(i.when) === day && !(i.kind === 'task' && i.status !== 'todo'));
    if (list.length) next.push(h('div', { class: 'pn-day' }, h('h3', {}, plDayName(day)), h('div', { class: 'pn-rows' }, list.map((i) => plRow(i, day, true)))));
  }
  el.append(h('div', { class: 'pn-date' }, new Date().toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long' })),
    h('div', { class: 'pn-today' }, main, h('section', { class: 'pn-sec pn-next' }, h('h2', {}, 'Next 7 days'),
      next.length ? next : h('p', { class: 'pn-none' }, 'Nothing yet.'))));
}

/// The properties of an item, to look at only. `max`: tags shown at most.
function plChips(i, max = Infinity) {
  const project = plProjectOf(i), more = i.tags.slice(max);
  return [plPriority(i.priority), project ? plProject(project.name) : null, ...i.tags.slice(0, max).map(plTag),
    more.length ? h('span', { class: 'pn-dim', title: more.join(', ') }, '+' + more.length) : null, ...plMarks(i)];
}

/// When an item is on, listed under `day` (or under no day).
function plRowWhen(i, day) {
  if (!i.when) return '';
  if (!day) return plWhen(i.when);
  if (i.kind === 'task') return timeOf(i.when);
  const last = dayOf(i.end || i.when);
  if (last === dayOf(i.when) || last === day) return plHours(i, day);
  return `${day === dayOf(i.when) && timeOf(i.when) ? timeOf(i.when) + ' ' : ''}until ${plDayName(last)}`;
}

/// One line of a list. `brief`: only its name, priority and time.
function plRow(i, day, brief = false) {
  const task = i.kind === 'task', when = plRowWhen(i, day);
  const chips = (brief ? [plPriority(i.priority)] : [task && i.status === 'doing' ? plStatus('doing') : null, ...plChips(i, 3)]).filter(Boolean);
  return h('div', { class: 'pn-row' + (task && i.status === 'done' ? ' done' : '') + (PL.open === i.id ? ' on' : '') },
    task ? plCheck(i) : h('span', { class: 'pn-ev', html: ICON.calendar, title: 'Event' }),
    h('button', { class: 'pn-open', 'data-key': `o${i.id}.${day || ''}`, onclick: () => plOpen(i.id, i.when && dayOf(i.when)) },
      h('span', { class: 'pn-title' }, i.title),
      chips.length || when ? h('span', { class: 'pn-side' }, chips, when ? plWhenEl(i, when) : null) : null));
}
