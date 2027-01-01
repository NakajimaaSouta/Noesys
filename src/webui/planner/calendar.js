// Calendar: a month with the tasks on the day they are due, and the events. A click on
// a day adds a task there; what is dragged to another day moves.

/// Lines in a week before the rest goes behind "+3 more".
const PL_LANES = 5;

/// The first day of the week where the user lives: 0 is Sunday.
const plWeekStart = (() => {
  try {
    const l = new Intl.Locale(navigator.language);
    return (l.getWeekInfo ? l.getWeekInfo() : l.weekInfo).firstDay % 7;
  } catch { return 1; }
})();

/// The weeks that `month` ("2026-12") takes up, each as its seven days.
function plWeeks(month) {
  const first = month + '-01', weeks = [];
  let day = plAfter(first, -((plDate(first).getDay() - plWeekStart + 7) % 7));
  do {
    weeks.push(Array.from({ length: 7 }, (_, n) => plAfter(day, n)));
    day = plAfter(day, 7);
  } while (day.slice(0, 7) === month);
  return weeks;
}

/// The month `n` months after `month`.
const plMonthAfter = (month, n) => { const d = plDate(month + '-01'); d.setMonth(d.getMonth() + n); return plDay(d).slice(0, 7); };

/// Where the items of a week go: { i, from, to (columns), lane }. What takes several days
/// comes first, so that it stays in one line; then whole days, then by time.
function plLanes(items, days) {
  const all = items.filter((i) => dayOf(i.when) <= days[6] && plLastDay(i) >= days[0]).map((i) => ({
    i, from: Math.max(0, days.indexOf(dayOf(i.when))), to: plLastDay(i) > days[6] ? 6 : days.indexOf(plLastDay(i)) }));
  const long = (x) => (dayOf(x.i.when) < plLastDay(x.i) ? 0 : 1);
  all.sort((a, b) => long(a) - long(b) || a.from - b.from || (long(a) ? timeOf(a.i.when).localeCompare(timeOf(b.i.when)) : b.to - a.to)
    || (a.i.kind === 'event' ? 0 : 1) - (b.i.kind === 'event' ? 0 : 1) || PL_RANK[a.i.priority] - PL_RANK[b.i.priority] || a.i.created - b.i.created);
  const lanes = []; // what is in each so far
  for (const x of all) {
    x.lane = lanes.findIndex((l) => l.every((y) => y.to < x.from || y.from > x.to));
    if (x.lane < 0) x.lane = lanes.push([]) - 1;
    lanes[x.lane].push(x);
  }
  return all;
}

function drawCalendar(el) {
  const today = plToday();
  PL.month ||= today.slice(0, 7);
  const month = PL.month;
  const go = (m) => { PL.month = m; PL.day = null; drawPlanner(); };
  const weeks = plWeeks(month), items = plMatching(plExpand(PL.items, weeks[0][0], weeks.at(-1)[6])).filter((i) => i.when);
  // Tab reaches one day; the arrow keys go on from there.
  const tabbed = PL.day && PL.day.startsWith(month) ? PL.day : today.startsWith(month) ? today : month + '-01';
  el.append(h('div', { class: 'pn-calhead' },
    h('h2', { 'aria-live': 'polite' }, plDate(month + '-01').toLocaleDateString(undefined, { month: 'long', year: 'numeric' })), h('span', { class: 'spacer' }),
    h('button', { type: 'button', class: 'pill-btn', 'data-key': 'now', onclick: () => go(today.slice(0, 7)) }, 'Today'),
    h('button', { type: 'button', class: 'icon-btn sm', 'data-key': 'prev', html: ICON.left, title: 'Previous month', 'aria-label': 'Previous month', onclick: () => go(plMonthAfter(month, -1)) }),
    h('button', { type: 'button', class: 'icon-btn sm', 'data-key': 'next', html: ICON.chev, title: 'Next month', 'aria-label': 'Next month', onclick: () => go(plMonthAfter(month, 1)) })),
  h('div', { class: 'pn-cal' },
    h('div', { class: 'pn-wdays', 'aria-hidden': 'true' }, weeks[0].map((d) => h('span', {}, plDate(d).toLocaleDateString(undefined, { weekday: 'short' })))),
    weeks.map((days) => plWeek(days, plLanes(items, days), { today, month, tabbed }))));
}

function plWeek(days, placed, { today, month, tabbed }) {
  const lanes = Math.max(0, ...placed.map((x) => x.lane + 1));
  const shown = lanes > PL_LANES ? PL_LANES - 1 : lanes;
  const draft = PL.open === 'new' && PL.draft && PL.draft.when ? dayOf(PL.draft.when) : '';
  const cells = days.map((day, c) => {
    const n = placed.filter((x) => x.from <= c && x.to >= c).length;
    const b = h('button', { type: 'button', class: 'pn-cell' + (day.startsWith(month) ? '' : ' out') + (day === today ? ' today' : '') + (day === draft ? ' on' : ''), style: `grid-column:${c + 1}`,
      'data-key': 'd.' + day, 'data-day': day, tabindex: day === tabbed ? '0' : '-1', 'aria-current': day === today ? 'date' : null,
      'aria-label': `${plDate(day).toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long' })}, ${n ? plural(n, 'item') : 'nothing planned'}. Add a task`,
      // Where the names don't fit, a day with something on it shows its list first.
      onclick: (e) => (n && PL.open !== 'new' && plSmall() ? plDayList(e.currentTarget, day, placed.filter((x) => x.from <= c && x.to >= c).map((x) => x.i)) : plNewOn(day)), onkeydown: (e) => plCellKey(e, day) },
    h('span', { class: 'pn-num' }, String(Number(day.slice(8)))));
    return b;
  });
  const more = shown < lanes ? days.map((day, c) => {
    const here = placed.filter((x) => x.from <= c && x.to >= c), hidden = here.filter((x) => x.lane >= shown).length;
    return hidden ? h('button', { type: 'button', class: 'pn-calmore', style: `grid-column:${c + 1};grid-row:${shown + 2}`, 'data-key': 'dm.' + day,
      'aria-label': `${hidden} more on ${plDayName(day)}`, onclick: (e) => plDayList(e.currentTarget, day, here.map((x) => x.i)) }, `+${hidden}`, h('span', {}, ' more')) : null;
  }) : [];
  const week = h('div', { class: 'pn-week', style: `--lanes:${Math.max(3, Math.min(lanes, PL_LANES))}` }, cells, placed.filter((x) => x.lane < shown).map((x) => plBar(x, days)), more);

  // Dragging. The bars lie over the days, so the day is worked out from the place.
  const dayAt = (e) => {
    const r = week.getBoundingClientRect();
    const c = Math.min(6, Math.max(0, Math.floor((e.clientX - r.left) / r.width * 7)));
    return days[getComputedStyle(week).direction === 'rtl' ? 6 - c : c];
  };
  const mark = (day) => cells.forEach((c) => c.classList.toggle('over', c.dataset.day === day));
  const ours = (e) => [...e.dataTransfer.types].includes('application/x-noesys-item');
  week.addEventListener('dragstart', (e) => {
    const bar = e.target.closest('.pn-bar2');
    if (!bar) return;
    e.dataTransfer.setData('application/x-noesys-item', JSON.stringify({ id: bar.dataset.id, day: dayAt(e) }));
    e.dataTransfer.effectAllowed = 'move';
    bar.classList.add('drag');
  });
  week.addEventListener('dragend', (e) => e.target.classList.remove('drag'));
  week.addEventListener('dragover', (e) => { if (ours(e)) { e.preventDefault(); e.dataTransfer.dropEffect = 'move'; mark(dayAt(e)); } });
  week.addEventListener('dragleave', (e) => { if (!week.contains(e.relatedTarget)) mark(null); });
  week.addEventListener('drop', (e) => {
    if (!ours(e)) return;
    e.preventDefault();
    mark(null);
    const { id, day } = JSON.parse(e.dataTransfer.getData('application/x-noesys-item')), i = plFind(id);
    // As many days as it was dragged, also when an event was taken at its middle.
    const days = Math.round((plDate(dayAt(e)) - plDate(day)) / 864e5);
    if (i && days) plSet(i, { when: plAfter(dayOf(i.when), days) + i.when.slice(10) });
  });
  return week;
}

/// One item in a week. An event that began earlier or goes on later has an open end there.
function plBar({ i, from, to, lane }, days) {
  const task = i.kind === 'task', time = timeOf(i.when), before = dayOf(i.when) < days[0], after = plLastDay(i) > days[6];
  const what = task ? `Task${i.status === 'done' ? ', done' : plOverdue(i) ? ', overdue' : ''}` : 'Event';
  const when = plWhen(i.when) + (i.end && i.end !== i.when ? '–' + (dayOf(i.end) === dayOf(i.when) ? timeOf(i.end) : plWhen(i.end)) : '');
  return h('button', { type: 'button', draggable: String(!plRepeats(i)), style: `grid-column:${from + 1}/${to + 2};grid-row:${lane + 2}`, 'data-id': i.id, 'data-key': `o${i.id}.${days[0]}` + (plRepeats(i) ? dayOf(i.when) : ''),
    class: `pn-bar2 k-${i.kind}` + (i.status === 'done' ? ' done' : '') + (plOverdue(i) ? ' late' : '') + (before ? ' before' : '') + (after ? ' after' : '') + (PL.open === i.id ? ' on' : ''),
    title: `${i.title}\n${when}${i.repeat ? '\n' + plRepeatText(i) : ''}`, 'aria-label': `${what}: ${i.title}, ${when}${i.repeat ? ', ' + plRepeatText(i) : ''}`, onclick: () => plOpen(i.id, dayOf(i.when)) },
  task ? h('span', { class: 'pn-dot p-' + i.priority }) : null, time && !before ? h('span', { class: 'pn-bartime' }, time) : null, h('span', { class: 'pn-title pn-cut' }, i.title));
}

/// Add a task on `day`. When a new one is open already, it goes to that day instead:
/// what was typed stays.
function plNewOn(day) {
  PL.day = day;
  PL.back = 'd.' + day;
  const d = PL.open === 'new' && PL.draft;
  if (!d) { plNew({ when: day }); return; }
  const when = day + (d.when ? d.when.slice(10) : '');
  plSet(d, { when, end: plMoved(d.when, when, d.end) });
  plPanel().querySelector('.pn-dtitle').focus();
}

function plCellKey(e, day) {
  const by = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[e.key];
  if (!by || e.ctrlKey || e.altKey || e.metaKey) return;
  e.preventDefault();
  PL.day = plAfter(day, by);
  PL.month = PL.day.slice(0, 7);
  drawPlanner();
  PL.body.querySelector(`[data-key="d.${PL.day}"]`).focus();
}

/// Too narrow to read or hit the bars. (The same width as in planner.css.)
const plSmall = () => PL.body.clientWidth <= 620;

/// Everything of a day that has more than there is room for.
function plDayList(anchor, day, items) {
  const box = h('div', { class: 'menu pn-pop', role: 'menu', 'aria-label': plDayName(day) }, h('div', { class: 'menu-label' }, plDayName(day)),
    h('div', { class: 'pn-list' }, items.map((i) => h('button', { type: 'button', class: 'mi' + (i.status === 'done' ? ' done' : ''), role: 'menuitem', onclick: () => { closeMenu(); plOpen(i.id, dayOf(i.when)); } },
      h('span', { class: i.kind === 'task' ? 'pn-dot p-' + i.priority : 'pn-dot event' }), h('span', { class: 'pn-title pn-cut' }, i.title),
      h('span', { class: 'pn-dim' }, i.kind === 'event' ? plHours(i, day) : timeOf(i.when))))),
    h('div', { class: 'sep' }), h('button', { type: 'button', class: 'mi', role: 'menuitem', onclick: () => { closeMenu(); plNewOn(day); } }, h('span', { class: 'pn-plus', html: ICON.plus }), h('span', { class: 'pn-title' }, 'Add a task')));
  plPopup(anchor, box);
  box.querySelector('button').focus();
}
