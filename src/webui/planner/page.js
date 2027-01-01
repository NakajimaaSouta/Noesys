// The planner page (#/planner): its tabs, search and filters, and the trash.

async function showPlanner(tab) {
  S.nav++;
  stopStream();
  const other = S.view !== 'planner' || PL.tab !== tab;
  if (PL.tab === 'project') plLeave();
  S.view = 'planner';
  S.project = null;
  if (PL.tab !== tab) [PL.max, PL.cards] = [PL_ROWS, {}];
  PL.tab = tab;
  PL.rename = null;
  setPageMode();
  if (S.draft.project) resetDraft();
  renderHeader();
  renderSidebar();
  renderThread();
  if (other) $('#messages').scrollTop = 0;
  await loadPlanner();
}

/// Today with one item open: what a click on a reminder shows.
async function showPlannerItem(id) {
  history.replaceState(null, '', '#/planner'); // the same reminder can be clicked again
  await showPlanner('today');
  if (S.view !== 'planner') return;
  if (plFind(id)) plOpen(id);
  else toast('It is no longer in the schedule.', true);
}

function plannerPage() {
  const trash = PL.tab === 'trash', filters = ['list', 'board', 'calendar'].includes(PL.tab);
  const tabs = h('div', { class: 'pn-tabs', role: 'tablist', 'aria-label': 'Schedule view' }, PL_TABS.map(([k, label]) =>
    h('button', { role: 'tab', class: PL.tab === k ? 'on' : '', 'aria-selected': String(PL.tab === k),
      onclick: () => { location.hash = k === 'today' ? '#/planner' : '#/planner/' + k; } }, label)));
  const page = h('div', { class: 'page planner' },
    h('div', { class: 'page-head' }, h('h1', {}, trash ? 'Schedule trash' : 'Schedule'),
      trash ? null : h('button', { class: 'btn primary', 'data-key': 'new', onclick: () => plNew() }, h('span', { html: ICON.plus }), 'New')),
    h('div', { class: 'page-tools' }, trash ? null : tabs, h('span', { class: 'spacer' }), filters ? plSearch() : null,
      h('button', { class: 'pill-btn', onclick: () => { location.hash = trash ? '#/planner' : '#/planner/trash'; } }, trash ? 'Back to schedule' : 'Trash')));
  PL.filters = filters ? h('div', { class: 'pn-filters', role: 'group', 'aria-label': 'Filters' }) : null;
  if (filters) page.append(PL.filters);
  if (PL.tab === 'today' || PL.tab === 'list') page.append(plQuickAdd()); // the others add where a click is
  PL.body = h('div', { class: 'pn-body' });
  page.append(PL.body);
  drawPlanner();
  return page;
}

function plSearch() {
  const q = h('input', { type: 'search', placeholder: PL.tab === 'calendar' ? 'Search…' : 'Search tasks…', value: PL.query, 'aria-label': 'Search tasks' });
  q.oninput = () => { PL.query = q.value.trim(); PL.max = PL_ROWS; drawPlanner(); };
  return h('label', { class: 'page-search', html: ICON.search }, q);
}

/// A field that adds something: Enter sends its text and empties it. What is typed
/// stays while the page is redrawn, and comes back when sending fails.
function plAddField(tag, key, send, attrs) {
  const el = h(tag, { 'data-key': key, ...attrs });
  el.value = PL.typed[key] || '';
  el.oninput = () => { PL.typed[key] = el.value; };
  el.submit2 = async () => {
    const text = el.value.trim();
    if (!text) return;
    el.value = '';
    delete PL.typed[key];
    if (await send(text) || PL.typed[key]) return;
    PL.typed[key] = text;
    if (el.isConnected) el.value = text; else drawPlanner();
  };
  el.onkeydown = (e) => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); el.submit2(); } };
  return el;
}

/// Add a task, and say so when it doesn't show.
async function plAddTask(title, v) {
  const item = await plSend('', { method: 'POST', body: { title, ...v } });
  if (item && PL.filters && plFiltered() && !plTasks().some((i) => i.id === item.id)) toast('Added. The search or the filters hide it.');
  return item;
}

/// Type a title, press Enter. On the Today page the task is due today; elsewhere it
/// gets what the filters ask for.
function plQuickAdd() {
  const today = PL.tab === 'today';
  const input = plAddField('input', 'quick', (title) => plAddTask(title, today ? { when: plToday() } : plPreset()), { maxlength: '300', 'aria-label': 'Add a task', placeholder: today ? 'Add a task for today…' : 'Add a task…' });
  return h('form', { class: 'pn-add', onsubmit: (e) => { e.preventDefault(); input.submit2(); } }, h('span', { html: ICON.plus }), input);
}

// ---- filters

function drawFilters() {
  const f = plActive();
  const set = (v) => { Object.assign(PL.filter, v); PL.max = PL_ROWS; plKeepView(); drawPlanner(); };
  const flip = (k, v) => set({ [k]: plActive()[k].includes(v) ? plActive()[k].filter((x) => x !== v) : [...plActive()[k], v] });
  const pill = (key, label, value, open) => {
    const b = h('button', { type: 'button', class: 'pn-filter' + (value ? ' on' : ''), 'data-key': 'f.' + key, 'aria-haspopup': 'true', onclick: (e) => open(e.currentTarget) },
      h('span', { class: 'pn-cut' }, value ? `${label}: ${value}` : label), h('span', { class: 'pn-chev', html: ICON.chev }));
    return b;
  };
  const many = (key, label, options, names) => pill(key, label, f[key].map((v) => names.find((o) => o[0] === v)[1]).join(', '),
    (a) => plChoose(a, label, options, (v) => plActive()[key].includes(v), (v) => flip(key, v), { multi: true }));
  const range = () => {
    const input = (key, label) => h('input', { type: 'date', value: PL.filter[key], max: '9999-12-31', 'aria-label': label,
      onchange: (e) => { if (!e.target.validity.badInput && (!e.target.value || e.target.value >= '1000')) set({ [key]: e.target.value, due: 'range' }); } });
    return h('div', { class: 'pn-range' }, h('label', {}, 'From', input('from', 'Due from')), h('label', {}, 'To', input('to', 'Due until')));
  };
  const due = f.due === 'range' ? [f.from && 'from ' + plDayName(f.from), f.to && 'until ' + plDayName(f.to)].filter(Boolean).join(' ') : (PL_DUE.find((d) => d[0] === f.due) || [])[1];
  const sort = PL.sort && PL_SORTS.find((s) => s[0] === PL.sort.key)[1] + (PL.sort.down ? ' ↓' : ' ↑');
  const projects = [['', 'No project'], ...S.projects.map((p) => [p.id, p.name])];
  PL.filters.replaceChildren(...[
    many('status', 'Status', PL_STATUS.map(([k]) => [k, plStatus(k)]), PL_STATUS),
    many('priority', 'Priority', [...PL_PRIORITY].reverse().map(([k, name]) => [k, plPriority(k) || name]), PL_PRIORITY),
    pill('due', 'Due', due, (a) => plChoose(a, 'Due', PL_DUE, (v) => v === plActive().due, (v) => set({ due: plActive().due === v ? '' : v }), { foot: range() })),
    S.projects.length || f.project.length ? many('project', 'Project', plProjects(), projects) : null,
    pill('tags', 'Tags', f.tags.join(', '), (a) => plChooseTags(a, (t) => plActive().tags.includes(t), (t) => flip('tags', t), false)),
    PL.tab === 'calendar' ? null : h('span', { class: 'pn-bar' }),
    PL.tab === 'calendar' ? null : pill('sort', 'Sort', sort, (a) => plChoose(a, 'Sort by', [['', 'Date, then priority'], ...PL_SORTS.map(([k, name]) => [k, PL.sort && PL.sort.key === k ? `${name} ${PL.sort.down ? '↓' : '↑'}` : name])],
      (k) => k === (PL.sort ? PL.sort.key : ''), (k) => {
        // The same once more turns it around.
        PL.sort = k ? { key: k, down: !!PL.sort && PL.sort.key === k && !PL.sort.down } : null;
        plKeepView();
        drawPlanner();
      })),
    plFiltered() ? h('button', { type: 'button', class: 'pill-btn', onclick: () => {
      PL.query = '';
      $('.page-search input').value = '';
      set({ ...PL_FILTER });
    } }, 'Clear') : null,
  ].filter(Boolean));
}

// ---- drawing

/// A click that leaves a field saves it, and the answer redraws the page. That must not
/// replace the button between the mouse going down and up, or the click is lost.
let plPressed = false, plWaiting = false;
document.addEventListener('pointerdown', () => { plPressed = true; }, true);
for (const e of ['pointerup', 'pointercancel', 'dragend', 'drop', 'blur']) window.addEventListener(e, (ev) => {
  // This hears the blur of every field too; only the one of the window ends a press.
  if (!plPressed || (e === 'blur' && ev.target !== window)) return;
  plPressed = false;
  setTimeout(() => { if (plWaiting && !plPressed) drawPlanner(); }, 0); // after the click
}, true);

/// Show what PL holds. The keyboard stays where it is, with its place in the text.
function drawPlanner() {
  if (!plHere() || !PL.body) return;
  plWaiting = plPressed;
  if (plWaiting) return;
  const main = $('#main'), at = document.activeElement;
  const key = main.contains(at) ? at.dataset.key : null;
  const place = key && /^(TEXTAREA|INPUT)$/.test(at.tagName) ? [at.selectionStart, at.selectionEnd] : null;
  const across = PL.body.querySelector('.pn-scroll')?.scrollLeft;
  PL.drawing = true; // a field that goes away now wasn't left by the user
  try {
    if (PL.filters) drawFilters();
    const parts = document.createDocumentFragment();
    drawBody(parts);
    PL.body.replaceChildren(parts);
    drawDetail();
  } finally { PL.drawing = false; }
  if (across) PL.body.querySelector('.pn-scroll')?.scrollTo(across, 0);
  if (!key || document.activeElement === at) return;
  const same = [...main.querySelectorAll('[data-key]')].find((x) => x.dataset.key === key);
  if (!same) return;
  same.focus({ preventScroll: true });
  if (place && place[0] != null) same.setSelectionRange(...place);
}

function drawBody(el) {
  if (PL.error) {
    el.append(h('div', { class: 'proj-empty' }, h('b', {}, 'The schedule can\'t be opened'), h('span', {}, PL.error), h('button', { class: 'btn', onclick: loadPlanner }, 'Try again')));
    return;
  }
  if (!PL.items) { el.append(h('div', { class: 'proj-empty' }, 'Loading…')); return; }
  ({ today: drawToday, list: drawTable, board: drawBoard, calendar: drawCalendar, project: drawProject, trash: drawTrash })[PL.tab](el);
}

const plEmpty = (title, text) => h('div', { class: 'proj-empty' }, h('div', { class: 'proj-empty-icon', html: ICON.calendar }), h('b', {}, title), h('span', {}, text));
const plNoTasks = () => (plFiltered() ? plEmpty('No tasks match', 'Change the search or the filters.') : plEmpty('No tasks yet', 'Add one above, or ask Noesys in any chat: "Add a task to pay the rent by Friday".'));

// ---- the trash

function drawTrash(el) {
  const list = [...PL.trash].sort((a, b) => b.deleted - a.deleted);
  if (!list.length) { el.append(plEmpty('The trash is empty', 'Deleted tasks and events stay here until you delete them for good.')); return; }
  el.append(h('div', { class: 'pn-rows' }, list.map((i) => h('div', { class: 'pn-row' },
    h('span', { class: 'pn-ev', html: i.kind === 'task' ? ICON.check : ICON.calendar }),
    h('span', { class: 'pn-title grow' }, i.title), h('span', { class: 'pn-when' }, 'Deleted ' + relTime(i.deleted)),
    h('button', { class: 'pill-btn', onclick: () => plSend(`/${i.id}/restore`, { method: 'POST' }) }, 'Restore'),
    h('button', { class: 'icon-btn sm', html: ICON.trash, title: 'Delete for good', 'aria-label': 'Delete for good: ' + i.title, onclick: () => plForget([i]) })))),
  h('div', { style: 'margin-top:16px' }, h('button', { class: 'btn danger', onclick: () => plForget(list) }, 'Empty trash')));
}

// What a chat or another window changed shows when the user comes back.
window.addEventListener('focus', () => { if (plHere()) loadPlanner(); });
