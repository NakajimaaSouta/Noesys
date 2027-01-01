// The planner's data in the page: the one place that loads, saves, filters and sorts.
// Every view (today.js, table.js, board.js, calendar.js, project.js, detail.js) only shows what is kept here.
// The planner's files are loaded before app.js, whose helpers (h, api, popup, …) they
// use once a page is shown.

const PL_FILTER = { status: [], priority: [], project: [], tags: [], due: '', from: '', to: '' };
const PL = {
  tab: 'today', // 'today' | 'list' | 'board' | 'calendar' | 'trash', or 'project' on a project's page
  items: null, // null until loaded
  trash: [],
  tags: [], // every tag: { name, color }
  colors: [], // what a tag can be
  error: '',
  query: '',
  filter: { ...PL_FILTER }, // List, Board and Calendar share these and the search
  sort: null, // { key, down }; null = by date, then the important ones
  showDone: false,
  project: '', // whose page it is, with the tab 'project'
  allRows: false, // that page shows all its tasks
  max: 0, // rows of the table shown at most, see PL_ROWS
  cards: {}, // the same for each column of the board, see PL_CARDS
  month: '', // of the calendar: "2026-12"; '' until it is shown
  day: null, // the day of it that the keyboard is on
  open: null, // the id of what the panel shows, 'new' for PL.draft
  at: '', // the day of a repeating event that was clicked
  draft: null, // something new that isn't added yet
  back: '', // the data-key of what the keyboard returns to when a new one is closed
  rename: null, // the id of the task whose name is edited in the table
  notesOpen: false, // the description is being edited
  typed: {}, // text that isn't saved yet, by the data-key of its field
  adding: '', // typed into the quick-add box
  body: null, // the part of the page below the tools
  filters: null, // the row of filters
};
const PL_TABS = [['today', 'Today'], ['list', 'List'], ['board', 'Board'], ['calendar', 'Calendar']];
const PL_STATUS = [['todo', 'To do'], ['doing', 'Doing'], ['done', 'Done']];
const PL_PRIORITY = [['none', 'No priority'], ['low', 'Low'], ['medium', 'Medium'], ['high', 'High']];
const PL_RANK = { high: 0, medium: 1, low: 2, none: 3 };
const PL_DUE = [['overdue', 'Overdue'], ['today', 'Today'], ['week', 'Next 7 days'], ['none', 'No date']];
const PL_SORTS = [['title', 'Name'], ['status', 'Status'], ['priority', 'Priority'], ['when', 'Due'], ['start', 'Start'], ['project', 'Project'], ['tags', 'Tags'], ['created', 'Created'], ['updated', 'Edited']];
const PL_ROWS = 200;

// ---- dates: "2026-12-25" or "2026-12-25T15:00", local, as the server keeps them

const plPad = (n) => String(n).padStart(2, '0');
const plDay = (d) => `${d.getFullYear()}-${plPad(d.getMonth() + 1)}-${plPad(d.getDate())}`;
const plToday = () => plDay(new Date());
const plNow = () => { const d = new Date(); return `${plDay(d)}T${plPad(d.getHours())}:${plPad(d.getMinutes())}`; };
const plDate = (day) => { const [y, m, d] = day.split('-').map(Number); return new Date(y, m - 1, d); };
/// The day `n` days after `day`.
const plAfter = (day, n) => { const d = plDate(day); d.setDate(d.getDate() + n); return plDay(d); };
const dayOf = (when) => when.slice(0, 10);
const timeOf = (when) => (when || '').slice(11);

function plDayName(day) {
  const today = plToday();
  const near = { [plAfter(today, -1)]: 'Yesterday', [today]: 'Today', [plAfter(today, 1)]: 'Tomorrow' }[day];
  if (near) return near;
  const year = day.slice(0, 4) === today.slice(0, 4) ? {} : { year: 'numeric' };
  return plDate(day).toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short', ...year });
}

const plWhen = (when) => plDayName(dayOf(when)) + (timeOf(when) ? ' ' + timeOf(when) : '');

/// The hours of an event on `day`.
function plHours(i, day) {
  const end = i.end || i.when;
  if (!timeOf(i.when)) return 'All day';
  if (dayOf(i.when) === dayOf(end)) return timeOf(i.when) + (i.end && i.end !== i.when ? '–' + timeOf(end) : '');
  if (day === dayOf(i.when)) return 'from ' + timeOf(i.when);
  return day === dayOf(end) ? 'until ' + timeOf(end) : 'All day';
}

/// The last day an item is on. What ends at midnight doesn't reach into the next day.
function plLastDay(i) {
  const [first, last] = [dayOf(i.when), dayOf(i.end || i.when)];
  return last > first && timeOf(i.end) === '00:00' ? plAfter(last, -1) : last;
}

// ---- repeating, by the same rules as src/planner/repeat.rs

const PL_REPEAT = [['none', 'Does not repeat'], ['daily', 'Every day'], ['weekdays', 'Monday to Friday'], ['weekly', 'Every week'], ['biweekly', 'Every 2 weeks'], ['monthly', 'Every month'], ['yearly', 'Every year']];
const plDaysApart = (a, b) => Math.round((plDate(b) - plDate(a)) / 864e5);

/// Day `n` of what repeats, counted from `first`. The 31st of a month without one is its last day.
function plNth(repeat, first, n) {
  const step = { daily: 1, weekly: 7, biweekly: 14 }[repeat];
  if (step) return plAfter(first, step * n);
  const d = plDate(first);
  if (repeat === 'weekdays') {
    const monday = (d.getDay() + 6) % 7, at = monday + n;
    return plAfter(first, Math.floor(at / 5) * 7 + at % 5 - monday);
  }
  const month = d.getMonth() + n * (repeat === 'yearly' ? 12 : 1);
  return plDay(new Date(d.getFullYear(), month, Math.min(d.getDate(), new Date(d.getFullYear(), month + 1, 0).getDate())));
}

/// A repeating event as it is on each of its days that touch `from` to `to`.
function plOccurrences(i, from, to, max = Infinity) {
  const first = dayOf(i.when), long = i.end ? plDaysApart(first, dayOf(i.end)) : 0, out = [];
  const apart = Math.max(0, plDaysApart(first, from) - long);
  // At or a little before the first one that is looked for.
  let n = Math.floor({ daily: apart, weekdays: Math.floor(apart / 7) * 5, weekly: apart / 7, biweekly: apart / 14, monthly: apart / 31, yearly: apart / 366 }[i.repeat]);
  for (let day; out.length < max && (day = plNth(i.repeat, first, n)) <= to && !(i.until && day > i.until); n++) {
    if (plAfter(day, long) < from || (i.skip || []).includes(day)) continue;
    const when = day + i.when.slice(10);
    out.push({ ...i, when, end: i.end ? plMoved(i.when, when, i.end) : null });
  }
  return out;
}

const plRepeats = (i) => i.kind === 'event' && !!i.repeat && !!i.when;
/// The items, with each repeating event as what it is from `from` to `to`.
const plExpand = (items, from, to) => items.flatMap((i) => (plRepeats(i) ? plOccurrences(i, from, to) : [i]));

const plOverdue = (i) => i.kind === 'task' && i.status !== 'done' && !!i.when && (timeOf(i.when) ? i.when < plNow() : i.when < plToday());
const plOnDay = (i, day) => !!i.when && (i.kind === 'task' ? dayOf(i.when) === day : dayOf(i.when) <= day && plLastDay(i) >= day);
/// Dates, none last. (localeCompare would put any sign before the digits.)
const plByDate = (x, y) => (x === y ? 0 : !x ? 1 : !y ? -1 : x < y ? -1 : 1);
/// By date, those without one last; then the important ones.
const plOrder = (a, b) => plByDate(a.when, b.when) || PL_RANK[a.priority] - PL_RANK[b.priority] || a.created - b.created;

// ---- loading and changing

/// The planner is on screen: its own page, or the card on a project's page.
const plHere = () => S.view === 'planner' || S.view === 'project';

/// One request after the other: an old answer must not replace a newer one.
let plQueue = Promise.resolve();
const plTurn = (f) => (plQueue = plQueue.then(f, f));

function plTake(v) {
  [PL.items, PL.trash, PL.tags, PL.colors, PL.error] = [v.items, v.trash, v.tags, v.colors, ''];
  drawPlanner();
}

const loadPlanner = () => plTurn(async () => {
  try { plTake(await api('/api/planner')); } catch (e) { PL.error = e.message; drawPlanner(); }
});

const plFind = (id) => (id === 'new' ? PL.draft : (PL.items || []).find((i) => i.id === id));

/// Do one change; the server answers with the item as it is now. A `body` that is a
/// function is asked when its turn comes, so it knows what the changes before it did.
/// Nothing here changes before the server agreed: null, and a message, when it didn't.
const plSend = (path, { body, ...opts }) => plTurn(async () => {
  let item;
  try { item = await api('/api/planner/items' + path, { ...opts, body: typeof body === 'function' ? body() : body }); } catch (e) {
    toast(e.message, true);
    loadPlanner(); // it may have been changed in a chat
    return null;
  }
  if (item) {
    const without = (list) => (list || []).filter((i) => i.id !== item.id);
    [PL.items, PL.trash] = [without(PL.items), without(PL.trash)];
    (item.deleted ? PL.trash : PL.items).push(item);
    if (item.tags.some((t) => !plTagOf(t))) loadPlanner(); // for the colour of a new one
  }
  drawPlanner();
  return item || true;
});

/// Change an item, or the draft of a new one.
function plSet(i, body) {
  if (i.id !== 'new') return plSend('/' + i.id, { method: 'PATCH', body });
  const v = typeof body === 'function' ? body() : body;
  for (const k of ['when', 'start', 'end', 'until']) if (v[k] === '') v[k] = null;
  if (v.repeat === 'none' || v.when === null) Object.assign(v, { repeat: null, until: null });
  Object.assign(PL.draft, v);
  drawPlanner();
  return Promise.resolve(true);
}

async function plDelete(i) {
  const done = await plSend('/' + i.id, { method: 'DELETE' });
  if (done) toast('Moved to the trash');
  return done;
}

async function plForget(list) {
  const what = list.length === 1 ? `"${list[0].title}"` : plural(list.length, 'item');
  if (!(await confirm2('Delete for good?', `${what} will be deleted. This cannot be undone.`))) return;
  for (const i of list) {
    try { await api(`/api/planner/items/${i.id}?forever=true`, { method: 'DELETE' }); } catch (e) { toast(e.message, true); break; }
  }
  loadPlanner();
}

/// Rename, recolour or delete a tag everywhere.
const plTagSend = (name, method, body) => plTurn(async () => {
  let v;
  try { v = await api('/api/planner/tags/' + encodeURIComponent(name), { method, body }); } catch (e) { toast(e.message, true); return false; }
  if (body && body.name) {
    const now = v.tags.find((t) => plSame(t.name, body.name));
    PL.filter.tags = [...new Set(PL.filter.tags.map((t) => (t === name && now ? now.name : t)))];
    plKeepView();
  }
  plTake(v);
  return true;
});

const plSame = (a, b) => a.toLowerCase() === b.toLowerCase();
const plTagOf = (name) => PL.tags.find((t) => plSame(t.name, name));
const plProjectOf = (i) => S.projects.find((p) => p.id === i.project);

// ---- filters and sorting

/// The filters as they count: a project or tag that is gone no longer hides anything.
function plActive() {
  const f = PL.filter;
  return { ...f, project: f.project.filter((id) => !id || S.projects.some((p) => p.id === id)), tags: f.tags.filter(plTagOf),
    due: f.due === 'range' && !f.from && !f.to ? '' : f.due };
}

const plFiltered = () => { const f = plActive(); return !!(PL.query || f.due || ['status', 'priority', 'project', 'tags'].some((k) => f[k].length)); };

function plDueIn(i, f) {
  const today = plToday(), day = i.when && dayOf(i.when);
  switch (f.due) {
    case 'overdue': return plOverdue(i);
    case 'today': return day === today;
    case 'week': return !!day && day >= today && day <= plAfter(today, 7);
    case 'none': return !day;
    case 'range': return !!day && (!f.from || day >= f.from) && (!f.to || day <= f.to);
    default: return true;
  }
}

/// How to compare by one property. Whatever has no value goes last, both ways.
function plSorter({ key, down }) {
  const names = Object.fromEntries(S.projects.map((p) => [p.id, p.name]));
  const value = {
    status: (i) => PL_STATUS.findIndex((s) => s[0] === i.status),
    priority: (i) => (i.priority === 'none' ? null : PL_RANK[i.priority]), // the first click brings the important ones up
    project: (i) => names[i.project],
    tags: (i) => [...i.tags].sort((a, b) => a.localeCompare(b)).join('\n'),
  }[key] || ((i) => i[key]);
  const none = (v) => v == null || v === '';
  return (a, b) => {
    const [x, y] = [value(a), value(b)];
    if (none(x) || none(y)) return none(x) - none(y) || plOrder(a, b);
    const by = typeof x === 'number' ? x - y : x.localeCompare(y, undefined, key === 'title' ? { numeric: true } : {});
    return (down ? -by : by) || plOrder(a, b);
  };
}

/// The tasks and events that the search and the filters leave. Events have no status and
/// no priority: a filter for one leaves none of them.
function plMatching(items = PL.items) {
  const f = plActive();
  const words = PL.query.toLowerCase().split(/\s+/).filter(Boolean).map((w) => w.replace(/^#/, ''));
  const text = (i) => [i.title, i.notes, ...i.tags, ...i.subtasks.map((s) => s.title), ...i.comments.map((c) => c.text)].join('\n').toLowerCase();
  const among = (list, v) => !list.length || list.includes(v);
  const ofTask = (list, i, v) => !list.length || (i.kind === 'task' && list.includes(v));
  return items.filter((i) => ofTask(f.status, i, i.status) && ofTask(f.priority, i, i.priority)
    && among(f.project, plProjectOf(i) ? i.project : '') && (!f.tags.length || i.tags.some((t) => f.tags.includes(t)))
    && plDueIn(i, f) && (!words.length || words.every((w) => text(i).includes(w))));
}

/// The tasks among them, sorted.
const plTasks = () => plMatching().filter((i) => i.kind === 'task').sort(PL.sort ? plSorter(PL.sort) : plOrder);

/// Finished tasks: the newest first, unless they are sorted some other way.
const plDone = (tasks) => { const done = tasks.filter((i) => i.status === 'done'); return PL.sort ? done : done.sort((a, b) => b.updated - a.updated); };

/// What a new task gets so that it shows with these filters.
function plPreset() {
  const f = plActive(), only = (list) => (list.length === 1 ? list[0] : undefined);
  const v = { status: only(f.status), priority: only(f.priority), project: only(f.project), tags: only(f.tags) && [f.tags[0]], when: f.due === 'today' ? plToday() : undefined };
  return Object.fromEntries(Object.entries(v).filter(([, x]) => x !== undefined));
}

/// Filters, sorting and such are kept over a restart, on this computer only.
const plKeepView = () => localStorage.setItem('noesys.planner', JSON.stringify({ filter: PL.filter, sort: PL.sort, showDone: PL.showDone }));
function plLoadView() {
  let v;
  // This runs before app.js carries over what was saved under the app's older name.
  try { v = JSON.parse(localStorage.getItem('noesys.planner') || localStorage.getItem('lumen.planner')) || {}; } catch { return; }
  for (const [k, empty] of Object.entries(PL_FILTER)) {
    const x = (v.filter || {})[k];
    if (Array.isArray(empty) ? Array.isArray(x) : typeof x === 'string') PL.filter[k] = x;
  }
  if (v.sort && PL_SORTS.some(([k]) => k === v.sort.key)) PL.sort = { key: v.sort.key, down: !!v.sort.down };
  PL.showDone = !!v.showDone;
}
plLoadView();

function plSort(key) {
  // Up, then down, then as before.
  PL.sort = !PL.sort || PL.sort.key !== key ? { key, down: false } : PL.sort.down ? null : { key, down: true };
  plKeepView();
  drawPlanner();
}
