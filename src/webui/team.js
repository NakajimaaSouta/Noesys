// Agents in the side panel: who answers the chat, who does pieces of the work and with
// which models, and who goes on when a model has nothing left to give (see src/team.rs).
// Loaded before app.js, whose helpers it uses once a page is shown. Each chat view has its own.

const AGENT_ACCESS = [
  ['read', 'Read files and look things up'],
  ['run', 'Read, and run commands'],
  ['all', 'Everything, also change files'],
];
const REST_WHY = { limit: 'is at its limit', credit: 'is out of credit', key: 'refused the key', down: 'does not answer' };

const agentsKey = (c) => `${c.model}|${c.agent || ''}`;

/// "is out of credit, next try in 9 min", or nothing when the model can be asked.
function modelNote(m) {
  if (m.unusable) return "can't be used: " + m.unusable;
  if (!m.rest || m.rest.until <= Date.now()) return '';
  const s = Math.max(1, Math.round((m.rest.until - Date.now()) / 1000));
  return `${REST_WHY[m.rest.why]}, next try in ${s < 100 ? s + ' s' : s < 5400 ? Math.round(s / 60) + ' min' : Math.round(s / 3600) + ' h'}`;
}

/// The agents of one chat view (chat.js), with the functions of it that they need.
function AgentsPart(S, $, { current, setField, renderPanel, modelPicker, panelOpen }) {
  let agentsTimer, agentsReq = 0, agentsAsked = null;

  /// Ask how the agents and their models are doing. `force`: also for a closed panel.
  async function loadAgents(force = false) {
    clearTimeout(agentsTimer);
    if (!force && !panelOpen()) return;
    const c = current(), req = ++agentsReq;
    agentsAsked = agentsKey(c);
    let v;
    try { v = await api('/api/agents?' + new URLSearchParams({ model: c.model || '', agent: c.agent || '' })); } catch { agentsAsked = null; return; }
    if (req !== agentsReq) return;
    S.agents = { ...v, key: agentsKey(c) };
    // When a rest is over, another model is next.
    const ends = [...v.agents.flatMap((a) => a.line), ...v.chat.line].flatMap((m) => (m.rest ? [m.rest.until] : []));
    if (ends.length) agentsTimer = setTimeout(loadAgents, Math.min(Math.max(Math.min(...ends) - Date.now() + 500, 1000), 60000));
    renderPanel();
  }

  /// Something happened in the running reply that the panel shows.
  function agentNews(ev) {
    if (ev.name === 'Agent') renderPanel();
    if (ev.name !== 'Agent' && !['notice', 'error', 'done'].includes(ev.type)) return;
    clearTimeout(agentsTimer);
    agentsTimer = setTimeout(loadAgents, 250);
  }

  /// The agent that has a piece of the work right now.
  function workingAgent() {
    const parts = S.busy && S.streamItem ? S.streamItem.parts : [];
    const p = parts.findLast((x) => x.type === 'tool' && x.name === 'Agent' && x.result == null);
    return p ? str((p.input || {}).agent) || 'helper' : null;
  }

  /// The dot, a few words and the whole story of an agent.
  function agentState(a, working) {
    const story = a.line.map((m, i) => `${i + 1}. ${m.model} ${modelNote(m) || (m.model === a.now ? '(now)' : '')}`.trim());
    const title = `${a.description}\n\n${story.join('\n')}`;
    if (!a.enabled) return ['', 'off', a.description];
    if (working === a.name) return ['connecting', 'working…', title];
    if (!a.now) return ['error', 'no model left', title];
    if (!a.called && current().agent !== a.name) return ['', 'not for ' + current().agent, `${title}\n\nIt may do more than ${current().agent}, which answers this chat.`];
    return [a.now === a.line[0].model ? 'ready' : 'wait', shortModel(a.now), title];
  }

  async function saveAgent(name, body) {
    try { await api('/api/agents/' + name, { method: 'PUT', body }); } catch (e) { toast(e.message, true); return false; }
    if (S.busy) toast('Counts from your next message on');
    await loadAgents(true);
    return true;
  }

  async function wakeModel(model) {
    try { await api('/api/agents-wake', { method: 'POST', body: { model } }); } catch (e) { toast(e.message, true); return false; }
    loadAgents(true);
    return true;
  }

  /// `folded` and `row` are how renderPanel makes its parts.
  function agentsPart(folded, row) {
    const c = current(), v = S.agents;
    if ((!v || v.key !== agentsKey(c)) && agentsAsked !== agentsKey(c)) loadAgents();
    if (!v) return null;
    const working = workingAgent();
    const chosen = v.agents.find((a) => a.name === c.agent && a.enabled);
    const first = v.chat.line[0], away = first && v.key === agentsKey(c) ? modelNote(first) : '';
    if (away) S.panelParts.agents ??= true; // the user should see that
    return folded('agents', 'Agents', working ? `${working} is working` : `${v.agents.filter((a) => a.enabled).length} on`,
      row('role', 'user', 'Answers this chat', { right: `${chosen ? chosen.name : 'Main model'} ▾`, title: 'Choose who answers: the main model, or one of the agents', run: (e) => agentMenu(e.currentTarget) }),
      away ? h('div', { class: 'pl-note' }, `${shortModel(first.model)} ${away}. `, v.chat.now ? `${shortModel(v.chat.now)} goes on. ` : v.backups.length ? 'No backup is left. ' : 'Nobody can go on: add a backup model. ',
        first.rest ? h('button', { type: 'button', class: 'link-btn', 'data-k': 'wake', onclick: () => wakeModel(first.model) }, 'Try again now') : null) : null,
      ...v.agents.map((a) => {
        const [dot, words, title] = agentState(a, working);
        return h('div', { class: 'pl-conn' },
          h('button', { type: 'button', class: 'pl-agent', 'data-k': 'agent:' + a.name, title: title + '\n\nClick to choose its models', onclick: () => editAgent(a) },
            h('span', { class: 'mcp-status ' + dot }, h('i')), h('span', { class: 'pl-t' }, a.name, h('span', { class: 'pl-sub' }, ' · ' + words))),
          Object.assign(toggle(a.enabled, (on) => saveAgent(a.name, { enabled: on })), { ariaLabel: a.name }));
      }),
      row('backups', 'swap', 'Backup models', { right: v.backups.length ? plural(v.backups.length, 'model') : 'Add', title: "They go on with the chat when its model is at its limit or out of credit", run: editBackups }),
      h('button', { type: 'button', class: 'btn pl-btn', 'data-k': 'new-agent', onclick: () => editAgent(null) }, 'New agent'));
  }

  /// The chip under the message box, while an agent answers instead of the main model.
  function renderRole() {
    const name = current().agent;
    $('#role-btn').hidden = !name;
    $('#role-label').textContent = name || '';
  }

  async function agentMenu(anchor) {
    if (!S.agents || S.agents.key !== agentsKey(current())) await loadAgents(true);
    if (!S.agents) return;
    const c = current();
    menu(anchor.isConnected ? anchor : $('#panel').querySelector('[data-k="role"]') || $('#role-btn'), [
      { heading: 'Who answers this chat?' },
      { label: 'Main model', sub: `${c.model === 'climb' ? 'Climb' : c.model}: does any work, and hands pieces of it to the agents`, checked: !c.agent, run: () => setField('agent', '') },
      ...S.agents.agents.map((a) => ({
        label: a.name, checked: c.agent === a.name, sub: `${a.enabled ? '' : 'Off. '}${a.description}`,
        run: async () => { if (a.enabled || (await saveAgent(a.name, { enabled: true }))) setField('agent', a.name); },
      })),
    ], { cls: 'perm-menu role-menu' });
  }

  /// Models in line, the first choice on top; `known` is what the server says about them.
  function modelLine(models, known, none) {
    const el = h('div', {}), list = [...models];
    const draw = () => el.replaceChildren(
      h('div', { class: 'model-list' }, list.length ? list.map((m, i) => {
        const k = known.find((x) => x.model === m) || {}, note = modelNote(k);
        return h('div', { class: 'model-row climb-row' },
          h('span', { class: 'cl-n' }, String(i + 1)),
          h('div', { class: 'grow' }, h('div', { class: 'mid', title: m }, m), note ? h('div', { class: 'st-help', title: k.rest && k.rest.said }, note + ' ',
            k.rest ? h('button', { type: 'button', class: 'link-btn', onclick: async () => { if (await wakeModel(m)) { k.rest = null; draw(); } } }, 'Try again now') : null) : null),
          h('button', { class: 'icon-btn sm', type: 'button', title: 'Move up', disabled: i === 0, html: ICON.up, onclick: () => { list.splice(i - 1, 0, ...list.splice(i, 1)); draw(); } }),
          h('button', { class: 'icon-btn sm', type: 'button', title: 'Remove', html: ICON.x, onclick: () => { list.splice(i, 1); draw(); } }));
      }) : h('div', { class: 'st-help' }, none)),
      h('button', { class: 'btn pl-btn', type: 'button', onclick: (e) => modelPicker(e.currentTarget, (id) => { if (!list.includes(id)) list.push(id); draw(); }) }, 'Add a model'));
    draw();
    return { el, list };
  }

  /// Change an agent, or make a new one.
  function editAgent(a) {
    const v = S.agents, field = (label, el, help) => h('div', { class: 'field' }, h('label', {}, label), el, help ? h('div', { class: 'help' }, help) : null);
    const name = h('input', { placeholder: 'e.g. tester', spellcheck: 'false', autocomplete: 'off', maxlength: '30', 'aria-label': 'Name' });
    const about = h('input', { value: a ? a.description : '', placeholder: 'e.g. Writes tests and fixes those that fail', maxlength: '300', 'aria-label': 'What it is for' });
    const models = modelLine(a ? a.models : [], a ? a.line : [], `None of its own, so it uses the Task Model (${v.fast_model}).`);
    let tools = a ? a.tools : 'read';
    const how = h('textarea', { class: 'st-textarea', rows: '6', 'aria-label': 'Instructions', placeholder: 'How it is to work, and what to report' }, a ? a.instructions : '');
    const later = a ? a.line.slice(a.models.length || 1).map((m) => m.model) : [];
    const save = async () => {
      const id = a ? a.name : name.value.trim().toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^[^a-z]+|-+$/g, '');
      if (!a && v.agents.some((x) => x.name === id)) { toast(`There is already an agent called ${id}`, true); return; }
      if (!id) { toast('Give the agent a name', true); name.focus(); return; }
      const now = { description: about.value.trim(), instructions: how.value.trim(), tools, models: models.list };
      // Only what was changed, so that the rest of a built-in agent gets better with updates.
      const was = (k) => (typeof a[k] === 'string' ? a[k].trim() : a[k]);
      const body = Object.fromEntries(Object.entries(now).filter(([k, x]) => !a || JSON.stringify(x) !== JSON.stringify(was(k))));
      if (!Object.keys(body).length || (await saveAgent(id, body))) m.close();
    };
    const undo = async () => {
      const ok = a.builtin ? await confirm2(`Reset ${a.name}?`, 'Its models, instructions and everything else go back to how they came with Noesys.', 'Reset') : await confirm2(`Delete ${a.name}?`, 'Chats that it answers go on with their main model.');
      if (!ok) return;
      try { await api('/api/agents/' + a.name, { method: 'DELETE' }); } catch (e) { toast(e.message, true); return; }
      m.close();
      loadAgents(true);
    };
    const m = modal(a ? a.name : 'New agent', h('div', {},
      a ? null : field('Name', name),
      field('What it is for', about, 'The main model chooses an agent by this.'),
      field('Models', models.el, `The first one does the work. When it is at its limit or out of credit, the next one goes on.${later.length ? ' After these: ' + later.join(', ') + '.' : ''}`),
      field('What it may do', selectEl(tools, AGENT_ACCESS, (x) => { tools = x; })),
      field('Instructions', how),
      h('div', { class: 'modal-actions' },
        a && a.edited_in_ui ? h('button', { class: 'btn danger', style: 'margin-right:auto', onclick: undo }, a.builtin ? 'Reset' : 'Delete') : null,
        h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'),
        h('button', { class: 'btn primary', onclick: save }, 'Save'))));
    setTimeout(() => { if (!a) name.focus(); }, 30);
  }

  /// The models that go on with any chat.
  function editBackups() {
    const known = S.agents.backups;
    const models = modelLine(known.map((x) => x.model), known, 'None yet: a reply ends when its model has nothing left.');
    const m = modal('Backup models', h('div', {},
      h('p', { class: 'small muted', style: 'margin:0 0 10px' }, "When a chat's model is at its limit, out of credit or doesn't answer, the first of these goes on where it stopped, then the next. Agents fall back on them too, after their own models. The chat's own model is used again as soon as it can be."),
      models.el,
      h('div', { class: 'modal-actions' },
        h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'),
        h('button', { class: 'btn primary', onclick: async () => {
          try { await api('/api/settings', { method: 'PUT', body: { backup_models: models.list } }); } catch (e) { toast(e.message, true); return; }
          m.close();
          if (S.busy) toast('Counts from your next message on');
          loadAgents(true);
        } }, 'Save'))));
  }

  return { agentNews, agentsPart, renderRole, agentMenu, loadAgents, disposeAgents: () => { agentsReq++; clearTimeout(agentsTimer); } };
}
