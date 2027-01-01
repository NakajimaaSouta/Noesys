// The tasks and coming events of a project, as a card on the project's page.

/// Rows shown before "Show all".
const PL_PROJECT_ROWS = 8;

/// The card for the page of project `p`. It fills itself, see drawProject.
function plProjectCard(p) {
  if (PL.tab !== 'project' || PL.project !== p.id) { plLeave(); PL.allRows = false; }
  [PL.tab, PL.project, PL.filters] = ['project', p.id, null];
  PL.body = h('div', { class: 'pn-pbody' });
  drawPlanner();
  loadPlanner();
  return h('section', { class: 'pp-card pn-pcard' },
    h('div', { class: 'pp-head' }, h('h3', {}, 'Tasks'),
      h('button', { class: 'icon-btn sm', html: ICON.plus, title: 'New task', 'aria-label': 'New task in this project', 'data-key': 'new', onclick: () => plNew() })),
    PL.body);
}

function drawProject(el) {
  const today = plToday();
  // Of what repeats, the next one.
  const all = PL.items.filter((i) => i.project === PL.project).flatMap((i) => (plRepeats(i) ? plOccurrences(i, today, '9999-12-31', 1) : [i]));
  const done = all.filter((i) => i.kind === 'task' && i.status === 'done').length;
  const open = all.filter((i) => (i.kind === 'task' ? i.status !== 'done' : plLastDay(i) >= today)).sort(plOrder);
  const shown = PL.allRows ? open : open.slice(0, PL_PROJECT_ROWS);
  const planner = () => {
    PL.query = '';
    PL.filter = { ...PL_FILTER, project: [PL.project] };
    plKeepView();
    location.hash = '#/planner/list';
  };
  const known = S.projects.some((p) => p.id === PL.project); // an archived one can't be filtered by
  el.append(h('div', { class: 'pn-coladd' }, h('span', { html: ICON.plus }),
    plAddField('input', 'project.' + PL.project, (title) => plAddTask(title, { project: PL.project }), { maxlength: '300', 'aria-label': 'Add a task to this project', placeholder: 'Add a task' })),
  h('div', { class: 'pn-rows' }, shown.map((i) => plRow(i, undefined, true))),
  h('div', { class: 'pn-pfoot' },
    open.length > shown.length ? h('button', { type: 'button', class: 'pill-btn', 'data-key': 'all', onclick: () => { PL.allRows = true; drawPlanner(); } }, `Show all ${open.length}`) : null,
    h('span', { class: 'pn-dim' }, done ? `${done} done` : open.length ? '' : 'No tasks yet'), h('span', { class: 'spacer' }),
    known && all.length ? h('button', { type: 'button', class: 'pill-btn', 'data-key': 'planner', onclick: planner }, 'Open in Schedule') : null));
}
