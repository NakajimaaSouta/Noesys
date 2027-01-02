// One chat on the screen: its messages, its message box, what the side panel says about it, and
// the reply that runs in it. The page has one for the main chat (app.js), and the workspace one
// for each of its windows (workspace/windows.js). What they share is in app.js: dialogs, menus, the
// sidebar, settings, and the helpers that turn data into elements.
//
// ChatView(S, $, host)
//   S     the state of this chat. The main chat works on the page's own `S`, a window on one
//         that looks there for what is the same everywhere: models, settings, the key.
//   $     finds the view's elements by the ids of index.html, which a window has as classes.
//   host  the place the view is in:
//     wire         { send(id, body), follow(id, from, signal) }: how replies come in. Both give
//                  { read(onEvent, signal), leave() }; read ends when the reply is over.
//     shown()      whether anybody can see the view. While not, it goes on but draws nothing.
//     pace()       at least so many ms between two drawings of a running reply
//     page(thread) draws something else in place of a chat; true when it did
//     header(c)    what else shows which chat this is
//     panelOpen()  whether the side panel shows this chat, and panel(shown) gets it ready
//     address()    the chat that the address names, if any: another one may still be loading
//     show(meta), made(meta), opened(), lost(error), answered(item)
//                  open another chat; a new chat was made from the draft; a chat was loaded;
//                  it can't be loaded; the reply to a message is complete

/// Every chat view there is, for what concerns all of them.
const views = new Set();

/// What each view has for itself. Everything else it finds in the page's `S`.
const viewState = () => Object.assign(Object.create(S), {
  view: 'chat', project: null, chat: null, draft: { model: '', mode: 'agent', cwd: '', permission_mode: 'ask' },
  items: [], usage: null, tps: null, todos: [], context: null, queue: [], attachments: [],
  busy: false, canQueue: false, imageMode: false, nav: 0, stream: null, streamItem: null, climbItem: null,
  workspace: null, workspaceReq: 0, diff: null, diffReq: 0, commands: null, commandsReq: 0, commandShown: null,
  agents: null, mcp: null,
});

/// The elements of a chat, for a window: those of the main chat before anything was drawn in
/// them, with classes (v-input) in place of the ids. `$` finds them wherever they are put.
const chatMarkup = document.querySelector('#main').cloneNode(true);
function viewElements() {
  const root = chatMarkup.cloneNode(true), byId = new Map();
  for (const el of [root, ...root.querySelectorAll('[id]')]) {
    byId.set(el.id, el);
    el.classList.add('v-' + el.id);
    el.removeAttribute('id');
    el.removeAttribute('aria-controls');
  }
  return { root, $: (sel, el = root) => (sel[0] === '#' ? byId.get(sel.slice(1)) || null : el.querySelector(sel)) };
}

/// Put `kids` into `box` in this order. Those that are in place are not touched: an element
/// that is taken out and put back loses its scroll position and the focus.
function setKids(box, kids) {
  const keep = new Set(kids);
  for (const el of [...box.children]) if (!keep.has(el)) el.remove();
  kids.forEach((el, i) => { if (box.children[i] !== el) box.insertBefore(el, box.children[i] || null); });
}

/// Show a text that got longer. Its blocks that are as before stay, with what is selected in
/// them and how far a code block is scrolled.
function growText(el, text) {
  const next = document.createElement('template');
  next.innerHTML = md(text);
  const look = (n) => n.outerHTML ?? n.data;
  const now = [...next.content.childNodes], looks = now.map(look);
  const was = el.looks || [...el.childNodes].map(look);
  let same = 0;
  while (same < was.length && was[same] === looks[same]) same++;
  while (el.childNodes.length > same) el.lastChild.remove();
  el.append(...now.slice(same));
  el.looks = looks;
  return el;
}

/// A host that shows nothing and wants to know nothing.
const NO_HOST = { shown: () => false, panelOpen: () => false, address() {}, page() {}, header() {}, panel() {}, show() {}, made() {}, opened() {}, lost() {}, answered() {} };

function ChatView(S, $, host) {
  host = { ...NO_HOST, ...host };

  // --- sidebar

  /// `isLast`: false while a later change to the same chat is still to be sent.
  async function patchChat(id, body, isLast = () => true) {
    try {
      const meta = await api('/api/chats/' + id, { method: 'PATCH', body });
      if (S.chat && S.chat.id === id && isLast()) { S.chat = meta; renderHeader(); }
      await loadChats();
      return meta;
    } catch (e) {
      toast(e.message, true);
      if (e.status === 404) loadChats(); // deleted in another tab: don't keep listing it
      return null;
    }
  }

  /// Copy a chat into a new one and open that: up to and including the message at
  /// `index`, or all of it.
  let branching = false;
  async function branchChat(c, index = null) {
    if (branching) return; // a double click makes one copy
    branching = true;
    const nav = S.nav;
    try {
      await saving; // the chat's last settings count for the copy
      const meta = await api(`/api/chats/${c.id}/branch`, { method: 'POST', body: { index } });
      if (nav === S.nav) host.show(meta); // else the user went on to another view
      const now = PERM_MODES.find(([mode]) => mode === meta.permission_mode);
      toast((index == null ? 'Chat duplicated' : 'Branched into a new chat')
        + (c.permission_mode === 'bypass' && meta.permission_mode !== 'bypass' && now ? `. It starts with "${now[1]}"` : ''));
      await loadChats();
    } catch (e) { toast(e.message, true); }
    branching = false;
  }

  /// The button under a message that is saved and not being answered.
  const branchButton = (item) => (item.index != null && !S.busy && S.chat
    ? h('button', { title: 'Branch from here', 'aria-label': 'Branch from here', html: ICON.branch, onclick: () => branchChat(S.chat, item.index) }) : null);

  // --- header

  function current() {
    return S.chat || S.draft;
  }

  // --- active workspace card

  function workspaceCwd() {
    return current().cwd || (S.info && S.info.cwd) || '';
  }

  async function refreshWorkspace(path) {
    const key = path || '';
    if (!key) { S.workspace = null; renderWorkspace(); return; }
    const known = S.workspace && S.workspace.key === key;
    // Asked again now and then: the agent may have switched the git branch.
    if (known && (S.workspace.pending || Date.now() - S.workspace.at < 5000)) { renderWorkspace(); return; }
    S.workspace = known ? { ...S.workspace, pending: true }
      : { key, path: key, name: baseName(key) || key, display: localDisplay(key), git_branch: null, exists: true, pending: true };
    renderWorkspace();
    S.workspaceReq = (S.workspaceReq || 0) + 1;
    const req = S.workspaceReq;
    try {
      const info = await api('/api/workspace?path=' + encodeURIComponent(key));
      if (req !== S.workspaceReq) return;
      S.workspace = { ...info, key, pending: false, at: Date.now() };
    } catch {
      if (req !== S.workspaceReq) return;
      S.workspace = { ...(S.workspace || { key }), pending: false, at: Date.now() };
    }
    renderWorkspace();
  }

  function renderWorkspace() {
    renderPanel();
    const el = $('#ws-card');
    if (!el) return;
    const cwd = workspaceCwd();
    const w = S.workspace && S.workspace.key === cwd ? S.workspace : null;
    const name = (w && w.name) || baseName(cwd) || 'Working folder';
    const path = (w && w.path) || cwd;
    const sub = w && w.git_branch
      ? h('span', { class: 'ws-branch', title: 'Git branch: ' + w.git_branch },
          h('span', { class: 'ws-branch-ic', html: ICON.branch }),
          h('span', { class: 'ws-branch-t' }, w.git_branch))
      : h('span', { class: 'ws-path', title: path }, (w && w.display) || localDisplay(path) || 'No folder selected');
    el.innerHTML = '';
    el.classList.toggle('ws-missing', !!(w && w.exists === false));
    el.title = path ? 'Project folder: ' + path : 'Project folder';
    el.append(
      h('button', { type: 'button', class: 'ws-main', title: 'Switch to another project', onclick: (e) => folderMenu(e.currentTarget) },
        h('span', { class: 'ws-ic', html: ICON.folder }),
        h('span', { class: 'ws-info' },
          h('span', { class: 'ws-cap' }, 'Project'),
          h('span', { class: 'ws-name' }, name),
          h('span', { class: 'ws-sub' }, sub))),
      h('button', { type: 'button', class: 'ws-switch', title: 'Switch to another project', 'aria-label': 'Switch to another project', html: ICON.swap,
        onclick: (e) => { e.stopPropagation(); folderMenu(e.currentTarget); } }));
  }

  async function chooseWorkspace() {
    const id = S.chat && S.chat.id, nav = S.nav;
    // From another computer the picker would open on the wrong screen: type the path.
    const v = S.info && S.info.folder_picker ? await pickFolder(workspaceCwd())
      : await prompt2('Working folder', 'Folder path', workspaceCwd(), 'The agent reads, edits and runs commands in this folder.');
    if (!v || !v.trim() || id !== (S.chat && S.chat.id) || nav !== S.nav) return; // meant for the chat it was opened from
    const next = v.trim();
    if (S.chat) await setField('cwd', next);
    else { S.draft.cwd = next; rememberFolder(next); renderHeader(); renderSidebar(); renderThread(); }
  }

  // --- side panel

  /// What the chat's replies changed on disk, all together.
  async function loadDiff() {
    const id = S.chat && S.chat.id;
    if (!id || !host.panelOpen()) return;
    const req = S.diffReq = (S.diffReq || 0) + 1;
    try {
      const { files } = await api(`/api/chats/${id}/diff`);
      if (req === S.diffReq) S.diff = { id, files };
    } catch { return; } // what is shown stays
    renderPanel();
  }

  /// The commands that the agent started and left running: servers, watchers, long builds.
  /// Looked at again and again while one runs and the panel is open.
  let commandsTimer;
  async function loadCommands() {
    clearTimeout(commandsTimer);
    const id = S.chat && S.chat.id;
    if (!id || !host.panelOpen()) return;
    const req = S.commandsReq = (S.commandsReq || 0) + 1;
    let list;
    try { list = (await api(`/api/chats/${id}/background`)).commands; } catch { return; } // what is shown stays
    if (req === S.commandsReq) showCommands(id, list);
  }

  function showCommands(id, list) {
    const shown = (v) => JSON.stringify(v && [v.id, v.list.map((c) => [c.id, commandState(c)])]);
    const was = shown(S.commands);
    S.commands = { id, list };
    if (shown(S.commands) !== was) renderPanel();
    if (S.commandShown) S.commandShown();
    clearTimeout(commandsTimer);
    if (list.some((c) => c.running)) commandsTimer = setTimeout(loadCommands, 3000);
  }

  const commandList = () => (S.commands && S.chat && S.commands.id === S.chat.id ? S.commands.list : []);

  async function stopCommand(n) {
    const id = S.chat && S.chat.id;
    if (!id) return; // its dialog was still open
    try {
      const { commands } = await api(`/api/chats/${id}/background/${n}/stop`, { method: 'POST' });
      if (S.chat && S.chat.id === id) showCommands(id, commands);
    } catch (e) { toast(e.message, true); loadCommands(); }
  }

  /// What a background command printed. Follows it as long as the dialog is open.
  function commandDialog(n) {
    const state = h('p', { class: 'small muted', style: 'margin:0 0 10px' }), out = h('pre', { class: 'cmd-out' });
    const stop = h('button', { type: 'button', class: 'btn danger', onclick: async () => { stop.disabled = true; await stopCommand(n); } }, 'Stop');
    const show = () => {
      const c = commandList().find((x) => x.id === n);
      if (!c) return;
      const end = out.scrollHeight - out.scrollTop - out.clientHeight < 40;
      state.textContent = commandState(c)[1];
      stop.hidden = !c.running;
      if (out.textContent !== c.output) out.textContent = c.output || '';
      if (end) out.scrollTop = out.scrollHeight;
    };
    const m = modal('Background command', h('div', {}, h('pre', { class: 'cmd-line' }, commandList().find((c) => c.id === n).command), state, out,
      h('div', { style: 'display:flex;justify-content:flex-end;margin-top:12px' }, stop)), { onclose: () => { S.commandShown = null; } });
    m.el.classList.add('cmd-modal');
    S.commandShown = show;
    show();
  }

  let connectorTimer;
  async function loadConnectors() {
    clearTimeout(connectorTimer);
    if (!host.panelOpen()) return;
    try { S.mcp = (await api('/api/mcp')).servers; } catch { return; }
    renderPanel();
    if (S.mcp.some((s) => s.status === 'connecting')) connectorTimer = setTimeout(loadConnectors, 1500);
  }

  /// Load what the side panel shows of this chat, when it was opened.
  function fillPanel() {
    renderPanel();
    if (!host.panelOpen()) return;
    loadConnectors();
    loadDiff();
    loadCommands();
  }

  function renderPanel() {
    const panel = $('#panel'), shown = S.view === 'chat' && host.panelOpen();
    host.panel(shown);
    panel.hidden = !shown;
    if (!shown) { panel.innerHTML = ''; return; }

    const focused = panel.contains(document.activeElement) ? document.activeElement.dataset.k : null;
    const c = current(), agent = c.mode !== 'chat';
    const open = S.panelParts;
    const row = (k, icon, label, { sub, right, title, run } = {}) =>
      h(run ? 'button' : 'div', { class: 'pl-row', 'data-k': k, title: title || null, onclick: run || null, ...(run ? { type: 'button' } : {}) },
        h('span', { class: 'pl-ic', html: ICON[icon] }), h('span', { class: 'pl-t' }, label, sub ? h('span', { class: 'pl-sub' }, ' · ' + sub) : null),
        right ? h('span', { class: 'pl-r' }, right) : null);
    const part = (title, ...kids) => h('section', { class: 'pl-part' }, h('h3', {}, title), ...kids);
    // A part that opens: its heading shows the short version.
    const folded = (k, title, right, ...kids) => h('section', { class: 'pl-part' },
      h('button', { type: 'button', class: 'pl-head' + (open[k] ? ' open' : ''), 'data-k': k, 'aria-expanded': String(!!open[k]), onclick: () => { open[k] = !open[k]; renderPanel(); } },
        h('h3', {}, title), h('span', { class: 'pl-chev', html: ICON.chev }), h('span', { class: 'pl-r' }, right)),
      open[k] ? h('div', { class: 'pl-body' }, ...kids) : null);

    // Environment
    const cwd = workspaceCwd(), w = S.workspace && S.workspace.key === cwd ? S.workspace : {};
    const path = w.path || cwd, name = w.name || baseName(cwd);
    const parent = path.replace(/[\\/]+$/, '').slice(0, -name.length).replace(/(.)[\\/]$/, '$1');
    const project = S.chat ? S.chat.project : S.draft.project;
    const own = w.instructions || [];
    const env = part('Environment',
      row('local', 'laptop', 'Local', { title: 'Noesys works on this computer' }),
      project && !isFolderChat(c) ? row('project', 'book', projectName(project), { title: 'Open the project', run: () => { location.hash = '#/p/' + project; } }) : null,
      agent ? row('folder', 'folder', name || 'Working folder', { sub: parent, title: `${path}\nClick to change the working folder`, run: chooseWorkspace }) : null,
      agent && w.git_branch ? row('branch', 'branch', w.git_branch, { title: 'Git branch' }) : null,
      agent ? row('instructions', 'note', 'Instructions', { right: own.length ? (own.length === 1 ? baseName(own[0]) : plural(own.length, 'file')) : 'Add',
        title: own.length ? 'The agent follows:\n' + own.join('\n') : 'Tell the agent what to know and follow in this folder', run: editFolderInstructions }) : null,
      row('memory', 'brain', 'Memory', { title: 'What Noesys remembers about you', run: () => openSettings('personalization') }));

    // Context
    const ctx = S.context;
    const pct = ctx && ctx.window ? Math.min(100, Math.round((ctx.used / ctx.window) * 100)) : 0;
    const known = !!ctx || !S.chat;
    const u = S.usage || {};
    const context = folded('context', 'Context',
      [known ? pct + '%' : '–', h('span', { class: 'pl-bar' + (pct > 85 ? ' hi' : '') }, h('i', { style: `width:${pct}%` }))],
      h('div', { class: 'pl-kv' },
        h('span', {}, 'In use'), h('b', {}, ctx ? `${fmtN(ctx.used)} of ${fmtN(ctx.window)} tokens` : S.chat ? 'Known after the reply' : 'Nothing yet'),
        h('span', {}, 'Sent in total'), h('b', {}, `${fmtN(u.input_tokens)} tokens`),
        h('span', {}, 'Received'), h('b', {}, `${fmtN(u.output_tokens)} tokens`)),
      S.chat && S.items.length > 2 ? h('button', { type: 'button', class: 'btn pl-btn', 'data-k': 'compact', disabled: S.busy, title: 'Summarise the chat to free up context', onclick: () => compactChat(S.chat) }, 'Compact') : null);

    // Connectors
    const servers = S.mcp || [];
    const ready = servers.filter((s) => s.status === 'ready').length, broken = servers.filter((s) => s.status === 'error').length;
    const manage = () => openSettings('mcp');
    const connectors = !agent ? null : folded('connectors', 'Connectors', servers.length ? `${ready} connected${broken ? ` · ${broken} failed` : ''}` : 'None',
      ...servers.map((s) => h('div', { class: 'pl-conn', title: s.error || (s.status === 'ready' ? plural(s.tools.filter((t) => t.enabled).length, 'tool') : '') },
        h('span', { class: 'mcp-status ' + s.status }, h('i')), h('span', { class: 'pl-t' }, s.name),
        Object.assign(toggle(!s.config.disabled, async (on) => {
          try { S.mcp = (await api('/api/mcp/servers/' + encodeURIComponent(s.name), { method: 'PUT', body: { config: { ...s.config, disabled: !on } } })).servers; } catch (e) { toast(e.message, true); return false; }
          renderPanel();
          loadConnectors();
          return true;
        }), { ariaLabel: s.name }))),
      h('button', { type: 'button', class: 'btn pl-btn', 'data-k': 'manage', onclick: manage }, servers.length ? 'Manage' : 'Add a connector'));

    // Background commands
    const commands = commandList();
    const background = !commands.length ? null : part('Background commands', ...commands.map((c) => h('div', { class: 'pl-conn pl-cmd' },
      h('button', { type: 'button', class: 'pl-agent', 'data-k': 'cmd:' + c.id, title: `${c.command}\n\n${commandState(c)[1]}\nClick to see what it printed`, onclick: () => commandDialog(c.id) },
        h('span', { class: 'mcp-status ' + commandState(c)[0] }, h('i')), h('span', { class: 'pl-t' }, c.command.trim().split('\n')[0])),
      c.running ? h('button', { type: 'button', class: 'link-btn', 'data-k': 'stop:' + c.id, onclick: (e) => { e.currentTarget.disabled = true; stopCommand(c.id); } }, 'Stop')
        : h('span', { class: 'pl-r' }, c.code == null ? 'stopped' : c.code === 0 ? 'finished' : 'failed'))));

    // Outputs and changes
    const files = S.diff && S.chat && S.diff.id === S.chat.id ? S.diff.files : [];
    const made = files.filter((f) => f.kind === 'created' && f.exists);
    const sum = files.reduce((a, f) => ({ added: a.added + f.added, removed: a.removed + f.removed }), { added: 0, removed: 0 });
    panel.replaceChildren(...[env, agent ? agentsPart(folded, row) : null, context, connectors, background,
      made.length ? part('Outputs', ...made.map((f) => row('out:' + f.path, 'code', baseName(f.path), { title: f.path, run: () => viewOutput(f) }))) : null,
      files.length ? part('Changes', row('changes', 'diff', plusMinus(sum), { right: plural(files.length, 'file'), title: 'Look through the changes, keep or undo each part, and commit', run: () => review() })) : null].filter(Boolean));
    if (focused) panel.querySelector(`[data-k="${CSS.escape(focused)}"]`)?.focus();
  }

  /// Edit the instruction file of the working folder.
  async function editFolderInstructions() {
    const cwd = workspaceCwd();
    let v;
    try { v = await api('/api/instructions?path=' + encodeURIComponent(cwd)); } catch (e) { toast(e.message, true); return; }
    const ta = h('textarea', { class: 'st-textarea', rows: '14', spellcheck: 'false', 'aria-label': 'Instructions', placeholder: 'e.g. "Run npm test after every change. Use TypeScript. Never edit the files in dist."' }, v.text || '');
    const m = modal('Instructions for this folder', h('div', {},
      h('p', { class: 'small muted', style: 'margin:0 0 10px' }, 'The agent reads them with every message. ' + (v.text == null ? 'They will be saved in a new file: ' : 'They are in ') + v.path),
      ta,
      v.others.length ? h('p', { class: 'small muted' }, 'These also apply: ' + v.others.join(', ')) : null,
      h('div', { class: 'modal-actions' },
        h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'),
        h('button', { class: 'btn primary', onclick: async () => {
          try { await api('/api/instructions', { method: 'PUT', body: { path: cwd, text: ta.value, was: v.text } }); } catch (e) { toast(e.message, true); return; }
          m.close();
          toast('Instructions saved');
          if (S.workspace) S.workspace.at = 0;
          refreshWorkspace(workspaceCwd());
        } }, 'Save'))));
    setTimeout(() => ta.focus(), 30);
  }

  // --- beside the user's name: whose model answers

  function activeProvider() {
    const id = current().model || '';
    if (!id) return 'No model';
    const m = S.models.find((x) => x.id === id);
    if (m && m.provider) return m.provider;
    const slash = id.indexOf('/');
    return slash > 0 ? id.slice(0, slash) : 'Noesys';
  }

  function renderStatus() {
    const el = $('#sb-status');
    if (!el) return;
    const provider = activeProvider();
    el.textContent = '· ' + provider;
    el.title = S.busy ? `Generating a reply with ${provider}` : `Ready · ${provider}`;
  }

  function renderHeader() {
    const c = current();
    $('#model-label').textContent = c.model === 'climb' ? 'Climb' : c.model || 'Select a model';
    $('#set-default').hidden = !c.model || !S.info || c.model === S.info.default_model;
    const cwd = c.cwd || (S.info && S.info.cwd) || '';
    $('#cwd-label').textContent = baseName(cwd);
    $('#cwd-btn').title = 'Working folder: ' + cwd + ' (click to change)';
    refreshWorkspace(cwd);
    renderStatus();
    const pm = PERM_MODES.find((p) => p[0] === c.permission_mode) || PERM_MODES.find((p) => p[0] === 'ask');
    $('#perm-label').textContent = pm[1];
    $('#perm-btn').title = pm[2] + ' (click to change)';
    $('#perm-btn').classList.toggle('warn', pm[0] === 'bypass');
    const u = S.usage;
    $('#usage').textContent = u && (u.input_tokens || u.output_tokens) ? `${fmtN(u.input_tokens)} in · ${fmtN(u.output_tokens)} out` : '';
    $('#usage').title = [contextText(), u && u.cache_read_tokens ? `${fmtN(u.cache_read_tokens)} of the input read from the provider's cache` : ''].filter(Boolean).join('\n');
    $('#chat-menu').hidden = !S.chat;
    renderRole();
    $('#input').placeholder = S.imageMode ? 'Describe the image to generate…'
      : c.mode === 'chat' ? 'How can I help you today?' : 'Ask Noesys to read, change or run code…';
    host.header(c);
    renderPanel();
  }

  /// Searchable model list, like Open WebUI's selector. Typing a spec that isn't
  /// listed (provider/model) offers to use it as is. `pick` takes the model instead of
  /// the chat.
  function modelPicker(anchor, pick = null) {
    const cur = pick ? null : current().model;
    const hidden = new Set(S.ui.hidden_models || []);
    const q = h('input', { placeholder: 'Search a model', 'aria-label': 'Search models', spellcheck: 'false', autocomplete: 'off' });
    const list = h('div', { class: 'mm-list', role: 'listbox' });
    let rows = [], hl = 0;
    const choose = (id) => { closeMenu(); if (pick) pick(id); else if (id && id !== current().model) setField('model', id); };
    const draw = () => {
      const needle = q.value.trim().toLowerCase();
      const shown = S.models.filter((m) => !hidden.has(m.id) || m.id === cur).filter((m) => !pick || m.kind !== 'climb')
        .filter((m) => !needle || m.id.toLowerCase().includes(needle) || (m.label || '').toLowerCase().includes(needle) || (m.provider || '').toLowerCase().includes(needle));
      list.innerHTML = '';
      rows = shown.map((m) => {
        const b = h('button', { type: 'button', class: 'mi', role: 'option', 'aria-selected': String(m.id === cur), onclick: () => choose(m.id) },
          avatarEl(m.provider || m.id, 'sm'),
          h('span', { class: 'txt' }, h('span', { class: 'id' }, m.kind === 'climb' ? 'Climb' : m.id), h('span', { class: 'sub' }, m.kind === 'climb' ? m.label : m.kind === 'alias' ? `alias for ${String(m.label || '').split('→').pop().trim()}` : m.provider)),
          m.id === cur ? h('span', { class: 'tick', html: ICON.check }) : null);
        b.dataset.id = m.id;
        return b;
      });
      const typed = q.value.trim();
      if (typed && !shown.some((m) => m.id === typed)) {
        const b = h('button', { type: 'button', class: 'mi', onclick: () => choose(typed) },
          h('span', { html: ICON.plus }), h('span', { class: 'txt' }, h('span', { class: 'id' }, `Use “${typed}”`), h('span', { class: 'sub' }, 'Any provider/model or alias from your config')));
        b.dataset.id = typed;
        rows.push(b);
      }
      if (!pick && !needle && S.models.length > 1 && !S.models.some((m) => m.kind === 'climb')) {
        const b = h('button', { type: 'button', class: 'mi', onclick: () => { closeMenu(); openSettings('models'); } },
          h('span', { html: ICON.climb }), h('span', { class: 'txt' }, h('span', { class: 'id' }, 'Set up Climb…'), h('span', { class: 'sub' }, 'Start cheap, move up only when the tests fail')));
        rows.push(b);
      }
      if (!rows.length) list.append(h('div', { class: 'empty' }, 'No models. Add a connection in Settings → Connections.'));
      list.append(...rows);
      hl = Math.max(0, rows.findIndex((r) => r.dataset.id === cur));
      if (needle) hl = 0;
      mark();
    };
    const mark = () => rows.forEach((r, i) => { r.classList.toggle('hl', i === hl); if (i === hl) r.scrollIntoView({ block: 'nearest' }); });
    q.oninput = draw;
    q.onkeydown = (e) => {
      if (e.key === 'ArrowDown') { e.preventDefault(); hl = Math.min(rows.length - 1, hl + 1); mark(); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); hl = Math.max(0, hl - 1); mark(); }
      else if (e.key === 'Enter') { e.preventDefault(); if (rows[hl]) rows[hl].click(); }
    };
    const el = h('div', { class: 'menu model-menu' }, h('div', { class: 'mm-search', html: ICON.search }, q), list);
    draw(); // its height decides where there is room for it
    popup(anchor, el);
    mark();
    q.focus();
  }

  function permMenu(anchor) {
    const cur = current().permission_mode || 'ask';
    menu(anchor, [{ heading: 'When should the agent ask?' }, ...PERM_MODES.map(([v, label, sub]) =>
      ({ label, sub, checked: v === cur, run: () => setField('permission_mode', v) }))], { cls: 'perm-menu', above: true });
  }

  function plusMenu(anchor) {
    const entries = [{ label: 'Upload files', sub: 'Images, text, PDF or Word · or drop them', icon: ICON.clip, run: () => $('#file').click() }];
    if (imagesReady()) entries.push({ label: 'Generate an image', sub: 'Your next message becomes the prompt', icon: ICON.image, checked: !!S.imageMode, run: () => setImageMode(!S.imageMode) });
    else entries.push({ label: 'Set up image generation…', icon: ICON.image, run: () => openSettings('images') });
    entries.push({ label: 'Use a skill', sub: 'Or type / in the message box', icon: ICON.bolt, run: () => {
      const i = $('#input');
      // What was typed already becomes the skill's input.
      if (!i.value.startsWith('/')) i.value = '/' + (i.value.trim() ? ' ' + i.value.trimStart() : '');
      i.focus();
      i.setSelectionRange(1, 1);
      autoGrow();
      updateSlash();
    } });
    if (current().mode === 'agent') entries.push({ label: 'Name a file or folder', sub: 'Or type @ in the message box', icon: ICON.file, run: () => {
      const i = $('#input'), before = i.value.slice(0, i.selectionStart), rest = i.value.slice(i.selectionEnd);
      const start = before + (/(^|\s)$/.test(before) ? '@' : ' @');
      i.value = start + rest;
      i.focus();
      i.setSelectionRange(start.length, start.length);
      autoGrow();
      updateMenu();
    } }, { sep: true }, { label: 'Change working folder…', icon: ICON.folder, run: () => $('#cwd-btn').click() });
    menu(anchor, entries, { above: true });
  }

  /// "Context: 12k of 180k tokens", or '' when it isn't known.
  const contextText = () => (S.context && S.context.used ? `Context: ${fmtN(S.context.used)} of ${fmtN(S.context.window)} tokens` : '');

  /// Settings of the open chat are sent one at a time, in the order they were
  /// made, and show at once so that the next click starts from them.
  let saving = Promise.resolve();

  async function setField(field, value) {
    if (S.chat) {
      if (S.busy) { toast('Wait for the current reply to finish', true); renderHeader(); return; }
      const id = S.chat.id, before = S.chat[field];
      S.chat = { ...S.chat, [field]: value };
      renderHeader();
      const mine = saving.then(() => patchChat(id, { [field]: value }, () => saving === mine));
      saving = mine;
      if (!(await mine) && S.chat && S.chat.id === id && saving === mine) { S.chat = { ...S.chat, [field]: before }; renderHeader(); }
    } else {
      S.draft[field] = value;
      // Project pages fill the draft from the project; keep those out of the saved defaults.
      if (field === 'model' && !S.draft.project) rememberModel(S.draft.mode, value);
      renderHeader();
    }
    if (!S.items.length && (field === 'mode' || field === 'model' || field === 'cwd')) renderThread();
    else if (field === 'permission_mode' || field === 'mode') scheduleRender(true); // the button below a plan
  }

  // --- thread

  function renderTodos() {
    const box = $('#todos');
    const todos = S.todos || [];
    const show = S.chat && S.chat.mode === 'agent' && todos.length && todos.some((t) => t.status !== 'completed');
    box.hidden = !show;
    if (!show) return;
    const done = todos.filter((t) => t.status === 'completed').length;
    box.innerHTML = '';
    box.append(h('div', { class: 'todo-head' }, h('span', {}, 'Tasks'), h('span', {}, `${done}/${todos.length}`)),
      ...todos.map((t) => h('div', { class: 'todo ' + t.status }, h('span', {}, t.status === 'completed' ? '✓' : t.status === 'in_progress' ? '▸' : '○'), h('span', {}, t.content))));
  }

  /// The messages waiting for the running reply, above the message box.
  function renderQueue() {
    const box = $('#queue');
    const items = S.view === 'chat' && S.chat ? S.queue : [];
    box.hidden = !items.length;
    box.innerHTML = '';
    if (!items.length) return;
    const held = items.every((m) => m.held);
    box.append(h('div', { class: 'todo-head' }, h('span', {}, held ? 'Not sent: the reply was stopped or failed' : 'Waiting: goes to the model at its next step')),
      ...items.map((m) => h('div', { class: 'queued' },
        h('span', { class: 'queued-t', title: clip(m.text, 1000) }, clip(m.text, 300) || 'Image',
          m.images ? h('span', { class: 'muted' }, ` · ${plural(m.images, 'image')}`) : null),
        m.held && !S.busy ? h('button', { type: 'button', class: 'link-btn', onclick: () => sendQueued(m) }, 'Send now') : null,
        h('button', { type: 'button', class: 'icon-btn sm', html: ICON.edit, title: 'Edit', 'aria-label': 'Edit the waiting message', onclick: async () => { const q = await takeQueued(m); if (q) toComposer(q); } }),
        h('button', { type: 'button', class: 'icon-btn sm', html: ICON.x, title: 'Remove', 'aria-label': 'Remove the waiting message', onclick: () => takeQueued(m) }))));
  }

  /// New-chat screen: a greeting above the centred composer.
  function emptyState() {
    const c = current();
    const where = c.cwd || (S.info && S.info.cwd) || '';
    const place = baseName(where), chat = c.mode === 'chat';
    const title = chat ? greeting() : place ? `What are we building in ${place}?` : 'What are we building?';
    return h('div', { class: 'hero' },
      h('h1', { class: 'hero-title' }, h('img', { src: '/assets/icon.png', alt: '' }), h('span', {}, title)),
      h('p', { title: chat ? null : where }, chat ? 'What\'s on your mind?' : 'Describe a change, a bug or a question.'));
  }

  function renderSuggestions() {
    const box = $('#below');
    box.innerHTML = '';
    if (S.items.length || S.ui.suggestions === false) return;
    const sugg = current().mode === 'chat'
      ? [['Explain a concept', 'How do Rust lifetimes work, with an example?'], ['Draft something', 'Write a concise project README outline'],
         ['Compare options', 'SQLite vs Postgres for a small web app?'], ['Brainstorm', 'Ideas for a weekend side project']]
      : [['Get oriented', 'Give me an overview of this project: what it does and how it is organised.'], ['Find a bug', 'Run the tests and fix any failures.'],
         ['Make a change', 'Add input validation to the main entry point and test it.'], ['Review recent work', 'Review the most recently changed files for bugs.']];
    box.append(h('div', { class: 'suggestions' },
      h('div', { class: 'sugg-grid' }, sugg.map(([t, p]) => h('button', {
        type: 'button', class: 'suggestion', title: p,
        onclick: () => { $('#input').value = p; autoGrow(); $('#input').focus(); },
      }, h('span', { class: 'sg-ic', html: ICON[SUGGESTION_ICONS[t]] || ICON.bolt }), t)))));
  }

  function renderUser(item, idx) {
    const wrap = h('div', { class: 'msg user' });
    const actions = h('div', { class: 'actions' },
      item.text ? h('button', { title: 'Copy', html: ICON.copy, onclick: (e) => copyText(item.text, e.currentTarget) }) : null,
      item.index != null && !S.busy ? h('button', { title: 'Edit', html: ICON.edit, onclick: () => editUser(wrap, item) }) : null,
      branchButton(item),
      item.told ? h('button', { title: 'What this session was told about the others', html: ICON.eye, onclick: () => modal('Told with this message', h('pre', { class: 'told' }, item.told)) }) : null);
    if (S.ui.chat_bubble === false) {
      // Open WebUI's non-bubble layout: avatar, name, then the text.
      wrap.className = 'msg flat';
      wrap.append(userAvatar('avatar'), h('div', { class: 'body' },
        h('div', { class: 'who' }, S.ui.show_name ? S.ui.name : 'You'), msgImages(item.images),
        item.text ? h('div', { class: 'flat-text' }, ...userText(item)) : null, actions));
      return wrap;
    }
    wrap.append(...[msgImages(item.images), item.text ? h('div', { class: 'bubble' }, ...userText(item)) : null, actions].filter(Boolean));
    return wrap;
  }

  function editUser(wrap, item) {
    const ta = h('textarea', {}, item.text);
    const box = h('div', { class: 'edit-box' }, msgImages(item.images), ta, h('div', { class: 'row' },
      h('button', { class: 'btn', onclick: () => renderThread() }, 'Cancel'),
      h('button', { class: 'btn primary', onclick: () => {
        const t = ta.value.trim();
        if (t || (item.images && item.images.length)) send(t, item.index, item.images, t);
      } }, 'Save & send')));
    wrap.replaceWith(h('div', { class: 'msg user' }, box));
    ta.focus();
    ta.setSelectionRange(ta.value.length, ta.value.length);
  }

  function renderTool(p) {
    if (p.name === 'Memory') return renderMemoryTool(p);
    if (p.name === 'AskUser' && !p.is_error) return renderAsked(p);
    if (p.name === 'Planner' && ['add', 'update', 'delete', 'restore'].includes((p.input || {}).action)) return renderPlannerTool(p);
    const running = p.result == null && S.busy;
    const size = editSize(p);
    // A quiet line of text, as in Claude; only what still runs or went wrong stands out.
    const det = h('details', { class: 'tool' },
      h('summary', {}, running ? h('span', { class: 'run', html: ICON.spin }) : null, p.name.startsWith('mcp__') ? h('span', { class: 'mcp-ic', html: ICON.plug, title: 'MCP tool' }) : null, h('span', { class: 'name' }, toolLabel(p.name)), h('span', { class: 'arg', title: toolArg(p) }, shortPath(toolArg(p), current().cwd)), size ? h('span', { class: 'size' }, size) : null, p.is_error ? h('span', { class: 'failed' }, 'failed') : null, h('span', { class: 'chev', html: ICON.chev })));
    if (p.open ?? S.ui.expand_details) det.open = true;
    det.addEventListener('toggle', () => {
      p.open = det.open;
      if (det.open && !det.querySelector('.tool-body')) det.append(h('div', { class: 'tool-body' }, toolDetails(p)));
    });
    if (det.open) det.append(h('div', { class: 'tool-body' }, toolDetails(p)));
    return det;
  }

  /// Steps that follow each other are one line, which opens to show each of them.
  /// `busy`: the reply goes on; `live`: these are its last steps, so nothing asks the user.
  function renderSteps(steps, was, live, busy) {
    const tools = steps.map((s) => s.part).filter((p) => p.type === 'tool'), first = tools[0] || steps[0].part; // thoughts in a row are one
    let det = was;
    if (!det) {
      det = h('details', { class: 'steps' }, h('summary'), h('div', { class: 'steps-body' }));
      // What was open already stays in view.
      det.open = first.stepsOpen ?? (!!S.ui.expand_details || steps.some((s) => s.part.open));
      det.addEventListener('toggle', () => (first.stepsOpen = det.open));
    }
    const now = live && tools.find((p) => p.result == null), failed = tools.filter((p) => p.is_error).length;
    // Only what really ran: a command may still wait for the user's answer.
    const ran = busy ? tools.filter((p) => p.result != null) : tools;
    const text = now ? stepNow(now) : tools.length && !ran.length ? 'Waiting for your answer' : stepsText(ran), look = [live, text, failed].join('|');
    if (det.look !== look) {
      det.look = look;
      det.firstChild.replaceChildren(...[live ? h('span', { class: 'run', html: ICON.spin }) : null, h('span', { class: 'arg', title: text }, text),
        failed && !now ? h('span', { class: 'size' }, `· ${failed} failed`) : null, h('span', { class: 'chev', html: ICON.chev })].filter(Boolean));
    }
    setKids(det.lastChild, steps.map((s) => s.el));
    return det;
  }

  function renderPermission(p) {
    if (p.state !== 'pending') return h('div', { class: 'perm done' }, `✗ Denied: ${p.summary}`);
    const fb = h('input', {
      placeholder: 'Or tell Noesys what to do instead…',
      value: p.feedback || '',
      'data-perm': p.id,
      oninput: (e) => { p.feedback = e.target.value; },
      onkeydown: (e) => { if (e.key === 'Enter' && !e.isComposing && fb.value.trim()) { e.preventDefault(); answer('n', 'denied'); } },
    });
    // The card changes only once the server took the answer; until then the tool is still waiting.
    const answer = async (a, state) => {
      if (p.sending) return;
      p.sending = true;
      scheduleRender(true);
      try {
        await api('/api/approvals/' + p.id, { method: 'POST', body: { answer: a, feedback: (a === 'n' && fb.value.trim()) || null } });
        p.state = state;
      } catch (e) { toast(e.message, true); }
      p.sending = false;
      scheduleRender(true);
    };
    const button = (cls, label, a, state, title) => h('button', { class: cls, disabled: !!p.sending, title, onclick: () => answer(a, state) }, label);
    return h('div', { class: 'perm' },
      h('div', { class: 'q', html: ICON.shield + `<span>Allow <b>${esc(toolLabel(p.tool))}</b>?</span>` }),
      p.note ? h('div', { class: 'perm-note' }, p.note) : null,
      h('code', {}, p.detail || p.summary),
      h('div', { class: 'row' },
        button('btn primary', 'Allow', 'y', 'allowed'),
        p.scope ? button('btn', `Always allow ${toolLabel(p.scope)}`, 'a', 'allowed', 'Don\'t ask for this again in this chat, until Noesys restarts') : null,
        button('btn', 'Deny', 'n', 'denied'),
        fb));
  }

  /// A question of the model that waits for an answer.
  function renderQuestion(p) {
    const own = h('input', {
      placeholder: p.options.length ? 'Or write your own answer…' : 'Your answer…',
      value: p.feedback || '',
      'aria-label': 'Your own answer',
      'data-perm': p.id,
      oninput: (e) => { p.feedback = e.target.value; },
      onkeydown: (e) => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); said(); } },
    });
    const answer = async (text) => {
      if (p.sending) return;
      p.sending = true;
      scheduleRender(true);
      try {
        await api('/api/approvals/' + p.id, { method: 'POST', body: text ? { answer: 'said', feedback: text } : { answer: 'n' } });
        p.state = 'allowed';
      } catch (e) { toast(e.message, true); }
      p.sending = false;
      scheduleRender(true);
    };
    const said = () => { const all = [...p.picked, own.value.trim()].filter(Boolean); if (all.length) answer(all.join(', ')); };
    const pick = (label) => {
      if (!p.multiple) { answer(label); return; }
      p.picked = p.picked.includes(label) ? p.picked.filter((x) => x !== label) : [...p.picked, label];
      scheduleRender(true);
    };
    return h('div', { class: 'perm ask', role: 'group', 'aria-label': p.question },
      h('div', { class: 'q' }, p.question),
      h('div', { class: 'ask-list' }, p.options.map((o) => {
        const on = p.picked.includes(o.label);
        return h('button', { type: 'button', class: 'ask-opt' + (on ? ' on' : ''), disabled: !!p.sending, 'aria-pressed': p.multiple ? String(on) : null, onclick: () => pick(o.label) },
          h('b', {}, o.label), o.description ? h('span', {}, o.description) : null);
      })),
      h('div', { class: 'row' }, own,
        h('button', { class: 'btn primary', disabled: !!p.sending, onclick: said }, 'Answer'),
        h('button', { class: 'btn', disabled: !!p.sending, title: 'Let Noesys decide', onclick: () => answer('') }, 'Skip')));
  }

  /// What was asked, and what the user said.
  function renderAsked(p) {
    if (p.result == null) return h('div', { class: 'asked', hidden: true }); // the card above shows it
    const said = /^The user answered: ([\s\S]*)/.exec(str(p.result));
    return h('div', { class: 'asked' }, h('span', {}, str((p.input || {}).question)), h('b', {}, said ? said[1] : 'Skipped'));
  }

  /// The files a reply changed, with Revert and Undo.
  function renderChanges(c, item) {
    const back = c.files.filter((f) => f.reverted).length;
    const all = c.files.length;
    const label = !back ? `Changed ${files(all)}` : back === all ? `Reverted ${files(all)}` : `Reverted ${back} of ${files(all)}`;
    const names = c.files.map((f) => f.path), proof = quietProof(c), shared = c.files.filter((f) => f.shared);
    const button = (text, title, undo) => h('button', { class: 'link-btn', title, disabled: S.busy, onclick: () => revertDialog(c, item, undo) }, text);
    return h('div', { class: 'changes' },
      h('span', { class: 'ch-ic', html: back === all ? ICON.undo : ICON.file }),
      h('span', { class: 'ch-label' }, label),
      h('span', { class: 'ch-names', title: names.join('\n') }, names.join(', ')),
      proof ? h('span', { class: 'ch-proof', title: proofHeadline(c.proof)[1] }, 'not tested') : null,
      shared.length ? h('span', { class: 'ch-shared', title: ['Another chat may have changed this too, so Revert leaves it alone:', ...shared.map((f) => f.path)].join('\n') }, h('span', { html: ICON.warn }), shared.length + ' shared') : null,
      h('span', { class: 'ch-act' },
        back < all ? h('button', { class: 'link-btn', title: 'Look through all changes of this chat, keep or undo each part, and commit', onclick: review }, 'Review') : null,
        back < all ? button('Revert', 'Put these files back to how they were before this reply', false) : null,
        back ? button('Undo revert', 'Bring the reverted changes back', true) : null,
        proof && !back ? proveButton(c) : null));
  }

  /// Nothing was run and nothing wrong was said: two words beside the changed files are enough.
  const quietProof = (c) => !!c.proof && !c.proving && !c.proof.comparison && proofHeadline(c.proof)[0] === 'none' && !(c.proof.runs.length + c.proof.warnings.length + c.proof.claims.length);

  const proveButton = (c) => h('button', { class: 'link-btn', disabled: S.busy, title: 'Run the tests with and without this change, in a copy of the folder', onclick: () => proveDialog(c) }, c.proof.comparison ? 'Prove again' : 'Prove it');

  /// What shows that a reply's changes work, from what really ran.
  function renderProof(c) {
    const p = c.proof;
    let [tone, headline] = proofHeadline(p);
    // Once the tests passed in the comparison, the words are no longer unsupported.
    const claims = p.comparison && p.comparison.with === 'passed' ? [] : p.claims;
    if (tone === 'ok' && p.warnings.length + claims.length) tone = 'warn';
    const line = (kind, icon, ...text) => h('div', { class: 'pf-line ' + kind }, h('span', { class: 'pf-ic', html: ICON[icon] }), h('span', {}, ...text));
    const code = (t) => h('code', {}, t);
    const lines = p.runs.map((r) => {
      const good = r.result === 'passed' && !r.stale;
      return line(good ? 'ok' : r.result === 'failed' && !r.stale ? 'bad' : 'warn', r.result === 'passed' ? 'check' : r.result === 'failed' ? 'x' : 'info', code(r.command), ' ',
        r.count ? `${plural(r.count, 'test')} passed` : RUN_TEXT[r.result], r.stale ? ', before the last change' : '', r.changed_files ? ' (it changed files itself)' : '');
    });
    lines.push(...p.warnings.map((w) => line('warn', 'info', w)));
    lines.push(...claims.map((x) => line('warn', 'info', `The reply says “${x.said}”, but ${x.why}`)));
    if (p.comparison) {
      const { command, verdict, output } = p.comparison;
      const [kind, icon, text] = {
        proven: ['ok', 'check', 'fails without this change and passes with it'],
        same: ['warn', 'info', 'also passes without this change, so it doesn\'t show that the change works'],
        mixed: ['warn', 'info', 'can\'t tell: new tests are in the same file as the code, so they were taken out with it'],
        tests: ['ok', 'check', 'passes. This reply only changed tests, so there is nothing to compare'],
        broken: ['warn', 'info', 'fails in a copy of the folder, even with this change. The copy may lack something the tests need, such as .git'],
        unclear: ['warn', 'info', 'gave no clear result in a copy of the folder'],
      }[verdict];
      lines.push(line(kind, icon, code(command), ' ' + text));
      const d = h('details', { class: 'pf-out' }, h('summary', {}, verdict === 'proven' ? 'Output without the change' : 'Output'), h('pre', { class: 'box' }, output || '(no output)'));
      d.open = !!c.proofOpen;
      d.addEventListener('toggle', () => (c.proofOpen = d.open));
      lines.push(d);
    }
    const reverted = c.files.some((f) => f.reverted);
    return h('div', { class: 'proof ' + tone },
      h('div', { class: 'pf-head' },
        h('span', { class: 'pf-ic', html: c.proving ? ICON.spin : ICON.shield }),
        h('span', { class: 'pf-title' }, c.proving ? 'Running the tests with and without this change…' : headline),
        reverted || c.proving ? null : proveButton(c)),
      ...lines);
  }

  /// Ask for the test command, then compare.
  async function proveDialog(c) {
    const url = `/api/chats/${S.chat.id}/proof/${c.id}`;
    let command;
    try { command = (await api(url)).command; } catch (e) { toast(e.message, true); return; }
    const input = h('input', { class: 'st-input', value: command, placeholder: 'npm test', spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Test command' });
    const go = h('button', { class: 'btn primary', type: 'submit' }, 'Run');
    const m = modal('Prove this change', h('form', { onsubmit: (e) => {
      e.preventDefault();
      if (!input.value.trim()) { input.focus(); return; }
      m.close();
      prove(c, url, input.value.trim());
    } },
      h('p', {}, 'Noesys copies the folder and runs this command there. Then it takes this reply\'s code changes out of the copy, keeps its tests, and runs it again. Tests that fail only without the change prove that it works.'),
      h('div', { class: 'field' }, h('label', {}, 'Test command'), input),
      h('p', { class: 'muted' }, 'Your files are not changed. The command itself runs for real: tests that use a database or the network reach the same ones as always.'),
      h('div', { class: 'modal-actions' }, h('button', { class: 'btn', type: 'button', onclick: () => m.close() }, 'Cancel'), go)), { small: true });
    input.focus();
    input.select();
  }

  async function prove(c, url, command) {
    if (!S.chat) return; // its dialog was still open
    if (S.busy) { toast('Wait for the current reply to finish', true); return; }
    const stream = { id: S.chat.id, ctl: new AbortController() }; // leaving the chat doesn't stop it
    S.stream = stream;
    c.proving = true;
    setBusy(true);
    scheduleRender(true);
    try {
      const r = await api(url, { method: 'POST', body: { command } });
      if (r.changes) c.proof = r.changes.proof;
    } catch (e) { toast(e.message, true); }
    c.proving = false;
    if (S.stream !== stream) return; // the user is looking at something else
    S.stream = null;
    setBusy(false);
    scheduleRender(true);
  }

  /// Climb starts (or starts over, with the next model). Returns the reply to fill.
  function beginClimb(item, ev) {
    if (ev.attempts.length && S.climbItem && S.items.includes(S.climbItem)) {
      // The failed attempt is gone, and so are the messages that joined it: they come again.
      item = S.climbItem;
      S.items.splice(S.items.indexOf(item) + 1);
      item.parts = [];
    }
    S.climbItem = item;
    S.streamItem = item;
    item.climb = { attempts: ev.attempts, model: ev.model };
    scheduleRender(true);
    return item;
  }

  /// Look through all changes of the chat.
  function review() {
    reviewDialog(S.chat.id, { busy: () => S.busy, changed: loadDiff, all: (S.diff && S.diff.id === S.chat.id && S.diff.files) || [] });
  }

  /// Show what happens to each file, then do it.
  async function revertDialog(c, item, undo) {
    const url = `/api/chats/${S.chat.id}/changes/${c.id}`;
    let steps;
    try { steps = (await api(url + '?undo=' + undo)).steps; } catch (e) { toast(e.message, true); return; }
    const todo = steps.filter((s) => !s.skipped).length;
    const viaCommands = item.parts.some((p) => p.type === 'tool' && (p.name === 'Bash' || p.name === 'Agent' || p.name.startsWith('mcp__')));
    const run = async () => {
      go.disabled = true;
      try {
        const r = await api(url, { method: 'POST', body: { undo } });
        if (r.changes) c.files = r.changes.files;
        const failed = r.steps.filter((s) => s.skipped).length;
        toast(`${undo ? 'Brought back' : 'Reverted'} ${files(r.steps.length - failed)}${failed ? `, left ${failed} as ${failed === 1 ? 'it is' : 'they are'}` : ''}`, r.steps.length === failed);
      } catch (e) { toast(e.message, true); }
      m.close();
      scheduleRender(true);
      loadDiff();
    };
    const go = h('button', { class: 'btn primary', disabled: !todo, onclick: run }, undo ? 'Bring back' : 'Revert');
    const m = modal(undo ? 'Undo the revert?' : 'Revert this reply\'s changes?', h('div', {},
      h('div', { class: 'rv-list' }, steps.map((s) => h('div', { class: 'rv-file' + (s.skipped ? ' skipped' : '') },
        h('span', { class: 'rv-path', title: s.path }, s.path),
        h('span', { class: 'rv-what' }, s.skipped || STEP_TEXT[undo ? 'undo' : 'revert'][s.action])))),
      !undo && viaCommands ? h('p', {}, 'What commands or other tools changed outside the chat\'s folder, in Git itself or in files that Git ignores is not reverted.') : null,
      h('div', { class: 'modal-actions' }, h('button', { class: 'btn', onclick: () => m.close() }, todo ? 'Cancel' : 'Close'), go)), { small: true });
  }

  /// What a reply shows, from top to bottom. `made` has what was drawn of its parts before:
  /// a part that didn't change since is used again as it stands on the screen, with what the
  /// user opened, selected or typed in it.
  function replyParts(item, isLast, made = new Map()) {
    const out = [];
    const add = (part, look, make, update = make) => {
      const was = made.get(part);
      const el = !was ? make() : was.look === look ? was.el : update(was.el);
      made.set(part, { look, el });
      const step = part.type === 'thinking' || part.type === 'tool' && !['Agent', 'Memory', 'Planner', 'AskUser'].includes(part.name);
      if (step) { steps.push({ part, el }); return; }
      fold();
      out.push(el);
    };
    // Steps in a row, until something else comes. One alone stays as it is.
    let steps = [];
    const streaming = S.busy && item === S.streamItem;
    const fold = (live = false) => {
      if (steps.length > 1) {
        const key = (steps[0].part.stepsKey ||= {}), el = renderSteps(steps, made.get(key)?.el, live, streaming);
        made.set(key, { el });
        out.push(el);
      } else out.push(...steps.map((s) => s.el));
      steps = [];
    };
    const climb = () => add('climb', JSON.stringify(item.climb), () => renderClimb(item.climb));
    const climbing = !!(item.climb && item.climb.model && S.busy);
    if (climbing && !item.climb.checking) climb();
    for (const p of item.parts) {
      // Some models write empty lines between steps, and Claude can think without a word.
      if ((p.type === 'text' || p.type === 'thinking') && !p.text.trim()) continue;
      if (p.type === 'text') add(p, p.text.length, () => h('div', { class: 'md', html: md(p.text) }), (el) => growText(el, p.text));
      else if (p.type === 'thinking') {
        add(p, p.text.length, () => {
          const d = h('details', { class: 'thinking' }, h('summary', { html: ICON.brain + '<span>Thinking</span>' }), h('div', { class: 'th-body' }, p.text));
          if (p.open ?? S.ui.expand_details) d.open = true;
          d.addEventListener('toggle', () => (p.open = d.open));
          return d;
        }, (d) => { d.lastChild.textContent = p.text; return d; });
      } else if (p.type === 'tool') add(p, [S.busy, p.result == null, p.is_error, (p.sub || []).length].join(), () => renderTool(p));
      else if (p.type === 'question') { if (p.state === 'pending') add(p, p.picked.join() + !!p.sending, () => renderQuestion(p)); } // then the step shows it
      else if (p.type === 'permission' && p.state === 'allowed') continue; // the step itself shows it
      else if (p.type === 'permission') add(p, p.state + !!p.sending, () => renderPermission(p));
      else if (p.type === 'notice') add(p, '', () => h('div', { class: 'notice', style: 'text-align:left;margin:6px 0' }, p.text));
      else if (p.type === 'error') add(p, '', () => h('div', { class: 'error-box' }, p.text));
      else if (p.type === 'image_pending') add(p, '', () => h('div', { class: 'img-pending' }, h('span', { html: ICON.spin }), 'Generating image…'));
    }
    const folded = streaming && steps.length > 1;
    fold(streaming);
    if (climbing && item.climb.checking) climb();
    const lastPart = item.parts[item.parts.length - 1];
    const waits = item.parts.some((p) => p.type === 'question' && p.state === 'pending');
    if (streaming && !folded && !waits && (!lastPart || (lastPart.type !== 'text' && lastPart.type !== 'image_pending'))) add('typing', '', () => h('div', { class: 'typing' }, h('i'), h('i'), h('i')));
    if (!streaming) {
      if (item.climb && !item.climb.model) climb();
      for (const c of item.changes || []) out.push(...[renderChanges(c, item), c.proof && !quietProof(c) && renderProof(c)].filter(Boolean));
      const text = item.parts.filter((p) => p.type === 'text').map((p) => p.text).join('\n\n');
      // After "Stopped." or an error there is no plan.
      if (isLast && !S.busy && planning() && lastPart && lastPart.type === 'text') out.push(planButtons());
      out.push(h('div', { class: 'actions' },
        text ? h('button', { title: 'Copy', html: ICON.copy, onclick: (e) => copyText(text, e.currentTarget) }) : null,
        isLast && !S.busy && canRegenerate() ? h('button', { title: 'Regenerate', html: ICON.redo, onclick: regenerate }) : null,
        branchButton(item),
        item.tps > 0 && S.ui.show_usage !== false ? h('span', { class: 'msg-speed', title: 'Tokens per second' }, `${item.tps.toFixed(1)} tok/s`) : null));
    }
    return out;
  }

  const renderAssistant = (item, isLast, made) =>
    h('div', { class: 'msg assistant', role: 'group', 'aria-label': 'Reply' }, h('div', { class: 'body' }, replyParts(item, isLast, made)));

  const planning = () => current().permission_mode === 'plan' && current().mode === 'agent';

  /// Below a plan: start the work, with the approvals that the user chooses for it.
  function planButtons() {
    const start = async (mode) => {
      const id = S.chat && S.chat.id;
      await setField('permission_mode', mode);
      // It wasn't saved, or another chat was opened meanwhile.
      if (S.chat && S.chat.id === id && S.chat.permission_mode === mode) send('Carry out the plan.');
    };
    return h('div', { class: 'plan-go' },
      h('button', { type: 'button', class: 'btn primary', title: 'The agent asks before it edits files or runs commands', onclick: () => start('ask') }, 'Carry out the plan'),
      h('button', { type: 'button', class: 'btn', title: 'The agent asks only before it runs commands', onclick: () => start('accept-edits') }, 'Carry it out, auto-accept edits'));
  }

  /// The running reply as the thread shows it: { item, el, made }, see replyParts.
  let drawn = null;
  let stale = false; // something changed while nobody could see the view

  function renderThread() {
    if (!host.shown()) { stale = true; return; }
    stale = false;
    drawn = null;
    const thread = $('#thread');
    thread.innerHTML = '';
    if (host.page(thread)) { renderTodos(); return; }
    const empty = !S.items.length;
    $('#main').classList.toggle('is-empty', empty);
    if (empty) {
      thread.append(emptyState());
      renderSuggestions();
      renderTodos();
      return;
    }
    if ($('#below').firstChild) $('#below').innerHTML = '';
    const lastAssistant = [...S.items].reverse().find((x) => x.role === 'assistant');
    S.items.forEach((item, idx) => {
      if (item.role === 'user') thread.append(renderUser(item, idx));
      else if (item.role === 'assistant') {
        const made = new Map(), el = renderAssistant(item, item === lastAssistant && idx === S.items.length - 1, made);
        if (item === S.streamItem) drawn = { item, el, made };
        thread.append(el);
      } else thread.append(h('div', { class: 'notice' }, item.text));
    });
    renderTodos();
    hydrateImages(thread);
  }

  /// Draw only the reply that is being written. The messages above it stay as they are on the
  /// screen, and so do its own parts that didn't change: nothing slips away from under the
  /// mouse, and six replies at a time stay cheap.
  function renderReply() {
    const item = S.streamItem;
    if (!drawn || drawn.item !== item || !drawn.el.isConnected || item !== S.items[S.items.length - 1]) { renderThread(); return; }
    setKids(drawn.el.firstChild, replyParts(item, true, drawn.made));
    renderTodos();
    hydrateImages(drawn.el);
  }

  let queued = null; // what the next frame draws: 'reply' or 'all'
  let drawTimer, drawnAt = 0, drawCost = 0;

  /// Draw the running reply with the next frame, or with `all` the whole thread. A reply that
  /// takes long to draw is drawn less often: the page has other things to do as well.
  function scheduleRender(all = false) {
    if (!host.shown()) { stale = true; return; }
    const waiting = queued;
    queued = all || waiting === 'all' ? 'all' : 'reply';
    if (waiting && !all) return;
    const wait = all ? 0 : Math.max(host.pace(), drawCost > 8 ? 4 * drawCost : 0) - (performance.now() - drawnAt);
    clearTimeout(drawTimer);
    if (wait > 8) drawTimer = setTimeout(() => requestAnimationFrame(draw), wait);
    else requestAnimationFrame(draw);
  }

  function draw() {
    const all = queued === 'all';
    if (!queued) return; // an earlier frame did it
    queued = null;
    const t0 = performance.now(), sc = $('#messages');
    const atBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120;
    if (all) renderAll(); else renderReply();
    if (atBottom && S.ui.autoscroll !== false) sc.scrollTop = sc.scrollHeight;
    drawnAt = performance.now();
    drawCost = drawnAt - t0;
  }

  /// The whole thread is built anew, so put the caret back in a permission feedback box
  /// that was being typed into.
  function renderAll() {
    const active = document.activeElement;
    const perm = active && active.dataset ? active.dataset.perm : null;
    const caret = perm ? [active.selectionStart, active.selectionEnd] : null;
    renderThread();
    const back = perm && $(`[data-perm="${perm}"]`);
    if (!back) return;
    back.focus();
    if (caret && back.setSelectionRange) back.setSelectionRange(caret[0], caret[1]);
  }

  function scrollBottom() {
    const sc = $('#messages');
    sc.scrollTop = sc.scrollHeight;
  }

  // --- chats

  /// The reply stream this page is reading (its own send, or one it follows).
  /// Leaving the chat closes it; the server keeps the turn running.
  function stopStream() {
    if (S.stream) S.stream.ctl.abort();
    S.stream = null;
    S.streamItem = null;
    setBusy(false);
  }

  /// Until a message that is on its way has reached the server.
  async function arrived() {
    try { await S.stream?.sent; } catch { /* send() shows it */ }
  }

  /// Stop the reply. The message goes first if it is still on its way: the server starts with it
  /// and would forget a Stop from before.
  async function stop() {
    if (!S.chat) return;
    const { id } = S.chat;
    await arrived();
    await api(`/api/chats/${id}/stop`, { method: 'POST' });
  }

  /// `after`: the reply this page just showed, when the chat is loaded again to
  /// get its saved state.
  async function openChat(id, { follow = true, after = null } = {}) {
    const nav = ++S.nav;
    const left = () => nav !== S.nav || (host.address() || id) !== id; // another view was opened meanwhile
    if (S.stream && S.stream.id !== id) stopStream();
    let v;
    try {
      v = await api('/api/chats/' + id);
    } catch (e) {
      if (left()) return;
      toast(e.message, true);
      if (after) renderThread(); // keep what is on the screen
      else host.lost(e);
      return;
    }
    if (left()) return;
    if (S.stream) {
      if (S.stream.id === id) return; // the next message is on its way: its end loads the chat again
      stopStream(); // begun meanwhile in the chat before this one
    }
    const before = after ? S.items : [];
    S.chat = v.meta;
    S.items = v.items;
    S.usage = v.usage;
    S.tps = v.tps ?? null;
    // The saved speed belongs to the last reply.
    const lastReply = [...S.items].reverse().find((x) => x.role === 'assistant');
    if (lastReply && v.tps > 0) lastReply.tps = v.tps;
    // A reply that still runs is replayed, with its errors.
    const saved = (lastReply ? lastReply.parts : []).filter((p) => p.type === 'notice').map((p) => p.text);
    const extra = after && !(v.busy && v.live) ? unsavedParts(after).filter((p) => !saved.includes(p.text)) : [];
    S.items.forEach((item, i) => { // cards that were opened stay open
      const old = (item === lastReply ? after : before[i]) || {};
      for (const p of item.parts || []) {
        const was = p.type === 'tool' && (old.parts || []).find((q) => q.type === 'tool' && q.id === p.id);
        if (was) Object.assign(p, { open: was.open, stepsOpen: was.stepsOpen });
      }
    });
    if (extra.length) {
      const last = S.items[S.items.length - 1];
      if (last && last.role === 'assistant') last.parts.push(...extra);
      else S.items.push({ role: 'assistant', parts: extra });
    }
    S.todos = v.todos || [];
    S.queue = v.queue || [];
    if (v.context || !after) S.context = v.context; // not known while a reply runs
    S.view = 'chat';
    S.project = null;
    // Work left behind in another chat must not keep this chat's composer locked.
    const running = v.busy && !S.stream;
    if (!S.stream) { S.streamItem = null; setBusy(running); }
    // At the end of a reply, someone who scrolled up to read stays there.
    const sc = $('#messages'), top = sc.scrollTop;
    const stay = after && (S.ui.autoscroll === false || sc.scrollHeight - top - sc.clientHeight >= 120);
    renderHeader();
    host.opened();
    renderThread();
    if (stay) sc.scrollTop = top; else scrollBottom();
    loadDiff();
    reviewNews(S.chat.id);
    loadCommands();
    if (!running) return;
    // A reply still running (page reloaded, or opened in another tab): follow it here.
    if (follow && v.live) followChat(id, v.follow);
    else waitUntilIdle(id, nav); // nothing to read, e.g. an image is being made
  }

  async function waitUntilIdle(id, nav) {
    let busy = true;
    while (busy) {
      await new Promise((r) => setTimeout(r, 1500));
      if (nav !== S.nav) return;
      try { busy = (await api('/api/chats/' + id)).busy; } catch { /* try again */ }
    }
    if (nav === S.nav) openChat(id);
  }

  /// Show a message and the reply that begins under it. Returns the reply.
  function addTurn(ev) {
    const item = { role: 'assistant', parts: [] };
    S.items.push({ role: 'user', text: ev.text, images: ev.images || [], skill: ev.skill || undefined }, item);
    S.streamItem = item;
    scheduleRender(true);
    scrollBottom();
    return item;
  }

  /// Follow the chat's running reply to the end, so its text, tool calls and approval
  /// requests show as if this page had sent it. `from` says where to begin: what is saved
  /// of the reply is in the chat already.
  async function followChat(id, from) {
    if (S.stream) return;
    const ctl = new AbortController();
    S.stream = { id, ctl };
    let item = null;
    let idle = false, reached = false;
    setBusy(true);
    S.tps = null;
    try {
      const reply = await host.wire.follow(id, from, ctl.signal);
      reached = true;
      if (S.stream && S.stream.ctl === ctl) openQueue();
      await reply.read((ev) => {
        if (ctl.signal.aborted) return;
        if (ev.type === 'idle') { idle = true; return; }
        if (ev.type === 'user') {
          if (ev.rewind_to != null) {
            const pos = S.items.findIndex((x) => x.role === 'user' && x.index === ev.rewind_to);
            if (pos >= 0) S.items = S.items.slice(0, pos);
          }
          item = addTurn(ev);
          return;
        }
        if (item && ev.type === 'climb') { item = beginClimb(item, ev); return; }
        if (item) { applyEvent(item, ev); scheduleRender(); }
      }, ctl.signal);
    } catch (e) {
      // When the connection broke, follow again after a moment: the reply may wait for an approval.
      if (reached && !ctl.signal.aborted) await new Promise((r) => setTimeout(r, 1000));
      else idle = true;
      if (!reached && e.name !== 'AbortError') toast('Lost the running reply: ' + e.message, true);
    }
    if (!S.stream || S.stream.ctl !== ctl) return; // left the chat: stopStream() cleaned up
    S.stream = null;
    S.streamItem = null;
    setBusy(false);
    // Show the saved transcript; after idle don't follow again (avoids a loop if the turn is just starting).
    await openChat(id, { follow: !idle, after: item });
  }

  /// The open chat, or a new one made from the draft. When the user opens another
  /// view while it is being made, that view stays.
  async function ensureChat() {
    await saving; // the chat's last settings count for this message
    if (S.chat) return S.chat;
    const d = S.draft, nav = S.nav;
    const meta = await api('/api/chats', { method: 'POST', body: { model: d.model, agent: d.agent || null, mode: d.mode, cwd: d.cwd, permission_mode: d.permission_mode, project: d.project || null } });
    if (nav !== S.nav) return meta;
    S.nav++;
    S.chat = meta;
    S.view = 'chat';
    S.project = null;
    host.made(meta);
    return meta;
  }

  const lastUserItem = () => [...S.items].reverse().find((x) => x.role === 'user');

  /// Only a saved message can be answered again. Falling back to an earlier one
  /// would drop everything said since.
  const canRegenerate = () => { const u = lastUserItem(); return !!u && u.index != null; };

  async function regenerate() {
    if (!canRegenerate()) return;
    const lastUser = lastUserItem();
    const m = /^Generate an image: ([\s\S]+)$/.exec(lastUser.text);
    if (m && !(lastUser.images || []).length && imagesReady()) generateImage(m[1], lastUser.index);
    else send(lastUser.text, lastUser.index, lastUser.images);
  }

  function applyEvent(item, ev) {
    const parts = item.parts;
    const last = parts[parts.length - 1];
    switch (ev.type) {
      case 'text':
        if (last && last.type === 'text') last.text += ev.text; else parts.push({ type: 'text', text: ev.text });
        break;
      case 'thinking':
        if (last && last.type === 'thinking') last.text += ev.text; else parts.push({ type: 'thinking', text: ev.text });
        break;
      case 'tool_call':
        parts.push({ type: 'tool', id: ev.id, name: ev.name, summary: ev.summary, input: ev.input, result: null, is_error: false });
        if (ev.name === 'TodoWrite' && ev.input && Array.isArray(ev.input.todos)) S.todos = ev.input.todos.filter((t) => t && typeof t === 'object');
        break;
      case 'restart': {
        // The model starts this step over: drop what it had written of it.
        let k = parts.length;
        while (k && !['tool', 'permission', 'question'].includes(parts[k - 1].type)) k--;
        parts.splice(k, parts.length, ...parts.slice(k).filter((p) => p.type !== 'text' && p.type !== 'thinking'));
        break;
      }
      case 'tool_result': {
        // Some servers use the same id again ("call_0"): the one still open is meant.
        const t = parts.find((p) => p.type === 'tool' && p.id === ev.id && p.result == null);
        if (t) { t.result = ev.content; t.is_error = ev.is_error; }
        if (t && (t.name === 'BashOutput' || (t.input || {}).background)) {
          clearTimeout(commandsTimer); // many come at once when a reply is replayed
          commandsTimer = setTimeout(loadCommands, 100);
        }
        break;
      }
      case 'sub_tool': {
        const t = [...parts].reverse().find((p) => p.type === 'tool' && p.name === 'Agent' && p.result == null);
        if (t) (t.sub = t.sub || []).push(ev.summary);
        break;
      }
      case 'permission':
        parts.push({ type: 'permission', id: ev.id, tool: ev.tool, summary: ev.summary, detail: ev.detail, note: ev.note, scope: ev.scope, state: 'pending' });
        break;
      case 'question':
        parts.push({ type: 'question', id: ev.id, question: ev.question, options: ev.options, multiple: ev.multiple, picked: [], state: 'pending' });
        break;
      case 'permission_resolved': {
        // Answered here, in another tab, or it timed out / the turn was stopped.
        const pm = parts.find((x) => ['permission', 'question'].includes(x.type) && x.id === ev.id);
        if (pm) pm.state = ev.allowed ? 'allowed' : 'denied';
        break;
      }
      case 'notice':
        parts.push({ type: 'notice', text: ev.text });
        break;
      case 'error':
        parts.push({ type: 'error', text: ev.message });
        break;
      case 'climb_check':
        if (S.climbItem && S.climbItem.climb) S.climbItem.climb.checking = ev.command;
        break;
      case 'queue':
        S.queue = ev.items;
        renderQueue();
        break;
      case 'done':
        if (ev.usage) S.usage = ev.usage;
        if (ev.context) S.context = ev.context;
        item.tps = ev.tps;
        if (ev.todos) S.todos = ev.todos;
        if (ev.title && S.chat) S.chat.title = ev.title;
        renderHeader();
        break;
    }
    agentNews(ev);
  }

  /// Put text back in the composer when a send never got through, so a chat that
  /// is busy in another tab (409) or a failed request doesn't swallow it. It goes
  /// before what the user typed since.
  function restoreComposer(text) {
    if (text == null) return;
    const input = $('#input');
    input.value = [text, input.value].filter((t) => t.trim()).join('\n\n');
    autoGrow();
    updateSend();
  }

  /// Nothing was sent: give the message back.
  function giveBack(typed, attachments) {
    restoreComposer(typed);
    if (attachments.length) { S.attachments = [...attachments, ...S.attachments]; renderAttachments(); updateSend(); }
  }

  /// The running reply takes messages from now on.
  function openQueue() {
    S.canQueue = true;
    updateSend();
  }

  /// One at a time, so that messages keep their order.
  let queueing = Promise.resolve();

  /// Add a message to the running reply: the model sees it at its next step, or
  /// answers it next when the reply ends first.
  function queueMessage(text, typed) {
    const id = S.chat.id, attachments = S.attachments;
    const { full, imageUrls } = withAttachments(text, attachments);
    S.attachments = [];
    renderAttachments();
    updateSend();
    queueing = queueing.then(async () => {
      try {
        await api(`/api/chats/${id}/queue`, { method: 'POST', body: { text: full, images: imageUrls.map(dataUrlParts) } });
      } catch (e) {
        toast('Message not sent: ' + e.message, true);
        giveBack(typed, attachments);
      }
    });
    return queueing;
  }

  /// Take a waiting message back from the server. Null when it was sent already.
  async function takeQueued(m) {
    const id = S.chat.id;
    try {
      const q = await api(`/api/chats/${id}/queue/${m.id}`, { method: 'DELETE' });
      if (S.chat && S.chat.id === id) { S.queue = S.queue.filter((x) => x.id !== m.id); renderQueue(); }
      return q;
    } catch (e) { toast(e.message, true); return null; }
  }

  /// Put a message in front of what is in the message box.
  function toComposer(q) {
    const input = $('#input');
    input.value = [q.text, input.value].filter((t) => t.trim()).join('\n\n');
    S.attachments.push(...imageAttachments(q.images));
    renderAttachments();
    autoGrow();
    input.focus();
  }

  async function sendQueued(m) {
    const id = S.chat.id;
    const q = await takeQueued(m);
    if (!q) return;
    if (S.busy || !S.chat || S.chat.id !== id) toComposer(q); // something else began meanwhile
    else await send(q.text, undefined, q.images, q.text);
  }

  /// `rewindTo`: the message this one replaces. `keepImages`: send these images
  /// and leave the attachments in the message box alone.
  async function send(text, rewindTo, keepImages, typed) {
    if (S.busy) return;
    const attachments = keepImages ? imageAttachments(keepImages) : rewindTo == null ? S.attachments : [];
    const { full, imageUrls } = withAttachments(text, attachments);
    const body = { text: full, rewind_to: rewindTo ?? null, images: imageUrls.map(dataUrlParts) };
    if (attachments === S.attachments && attachments.length) { S.attachments = []; renderAttachments(); }
    const restore = () => giveBack(typed, rewindTo == null ? attachments : []);
    const chat = await startTurn(restore);
    if (!chat) return;
    if (!S.chat || S.chat.id !== chat.id) {
      // Another chat was opened meanwhile: this one answers in the background.
      try { await (await host.wire.send(chat.id, body)).leave(); } catch (e) { toast('Message not sent: ' + e.message, true); restore(); }
      loadChats();
      return;
    }
    if (rewindTo != null) {
      const pos = S.items.findIndex((x) => x.role === 'user' && x.index === rewindTo);
      if (pos >= 0) S.items = S.items.slice(0, pos);
    }
    let item = { role: 'assistant', parts: [] };
    const ran = /^\/([\w.\-]+)/.exec(full);
    const skill = ran && skillCache.list.some((s) => s.name === ran[1] && s.enabled) ? ran[1] : undefined;
    S.items.push({ role: 'user', text: full, images: imageUrls, skill }, item);
    S.streamItem = item;
    S.tps = null;
    const ctl = new AbortController();
    S.stream = { id: chat.id, ctl };
    setBusy(true);
    renderHeader();
    renderThread();
    scrollBottom();
    loadChats();
    let reached = false;
    try {
      const reply = await (S.stream.sent = host.wire.send(chat.id, body)); // also when the user leaves the chat meanwhile: the message must arrive
      reached = true;
      if (S.stream && S.stream.ctl === ctl) openQueue();
      await reply.read((ev) => {
        if (ctl.signal.aborted) return;
        if (ev.type === 'user') { // the first one is this message, shown already
          if (ev.queued) item = addTurn(ev);
          return;
        }
        if (ev.type === 'climb') { item = beginClimb(item, ev); return; }
        applyEvent(item, ev);
        scheduleRender();
      }, ctl.signal);
    } catch (e) {
      if (e.name !== 'AbortError') {
        item.parts.push({ type: 'error', text: e.message });
        if (!reached) { toast('Message not sent: ' + e.message, true); restore(); }
      }
    }
    if (!S.stream || S.stream.ctl !== ctl) { loadChats(); return; } // left the chat; it keeps running on the server
    S.stream = null;
    setBusy(false);
    S.streamItem = null;
    host.answered(item);
    if (S.chat && S.chat.id === chat.id) {
      await openChat(chat.id, { after: item }); // authoritative transcript (with edit indices)
    }
    loadChats();
  }

  /// The chat for a new message. The composer is locked from here on, so a second
  /// Enter can't start another chat while the first is being made. Null when it failed.
  async function startTurn(restore) {
    const nav = S.nav;
    if (host.address() && host.address() !== (S.chat && S.chat.id)) { // it would go to the chat before it
      toast('The chat is still opening. Send it again in a moment.', true);
      restore();
      return null;
    }
    setBusy(true, true);
    try { return await ensureChat(); } catch (e) {
      toast(e.message, true);
      if (nav === S.nav) setBusy(false);
      restore();
      return null;
    }
  }

  /// Replace the conversation with a summary to free up context.
  async function compactChat(c) {
    if (S.busy) { toast('Wait for the current reply to finish', true); return; }
    if (!(await confirm2('Compact this chat?', 'A summary takes the place of all messages so far, for you and for the model. '
      + 'This can\'t be undone, and file changes made in this chat can no longer be reverted here. Export the chat first if you want to keep it.', 'Compact'))) return;
    if (S.busy || !S.chat || S.chat.id !== c.id) return;
    const stream = { id: c.id, ctl: new AbortController() }; // leaving the chat doesn't stop it
    S.stream = stream;
    S.items.push({ role: 'notice', text: 'Summarising the conversation…' });
    setBusy(true);
    renderThread();
    scrollBottom();
    try {
      await api(`/api/chats/${c.id}/compact`, { method: 'POST' });
    } catch (e) { toast(e.message, true); }
    if (S.stream !== stream) return; // the user is looking at something else
    S.stream = null;
    setBusy(false);
    await openChat(c.id);
  }

  // --- image generation

  function setImageMode(on) {
    S.imageMode = on && imagesReady();
    $('#image-mode').hidden = !S.imageMode;
    updateSend();
    renderHeader();
    if (S.imageMode) $('#input').focus();
  }

  async function generateImage(prompt, rewindTo, typed) {
    if (S.busy) return;
    const chat = await startTurn(() => restoreComposer(typed));
    if (!chat) return;
    const item = { role: 'assistant', parts: [{ type: 'image_pending' }] };
    const stream = { id: chat.id, ctl: new AbortController() }; // leaving the chat doesn't stop the image
    if (S.chat && S.chat.id === chat.id) {
      if (rewindTo != null) {
        const pos = S.items.findIndex((x) => x.role === 'user' && x.index === rewindTo);
        if (pos >= 0) S.items = S.items.slice(0, pos);
      }
      S.items.push({ role: 'user', text: 'Generate an image: ' + prompt }, item);
      S.streamItem = item;
      S.stream = stream;
      setBusy(true);
      renderHeader();
      renderThread();
      scrollBottom();
    }
    loadChats();
    try {
      await api(`/api/chats/${chat.id}/image`, { method: 'POST', body: { prompt, rewind_to: rewindTo ?? null } });
      item.parts = [];
    } catch (e) {
      item.parts = [{ type: 'error', text: e.message }];
      if (S.stream === stream) restoreComposer(typed); else toast('Image generation failed: ' + e.message, true);
    }
    if (S.stream === stream) { // else the user is looking at something else
      S.stream = null;
      S.streamItem = null;
      setBusy(false);
      // A failed request isn't saved: keep it and its error on the screen. One that
      // was to replace a picture left that picture alone: show it again.
      if (item.parts.length && rewindTo == null) renderThread();
      else await openChat(chat.id, { after: item });
    }
    loadChats();
  }

  /// `noStop`: nothing is on its way yet that could be stopped.
  function setBusy(b, noStop) {
    S.busy = b;
    S.canQueue = false; // see openQueue
    $('#stop').hidden = !b || !!noStop;
    renderStatus();
    renderQueue();
    updateSend();
    if (!b) refreshBudget();
  }

  /// While a reply runs, Send appears next to Stop once there is something to add.
  function updateSend() {
    const btn = $('#send');
    const some = !!$('#input').value.trim() || S.attachments.length > 0;
    const queue = S.busy && S.canQueue && !S.imageMode;
    btn.hidden = S.busy && !(queue && some);
    const reading = !S.imageMode && S.attachments.some((a) => a.reading);
    btn.disabled = !some || reading || (S.busy && !queue);
    btn.title = reading ? 'Reading the attached files…' : queue ? 'Add to the running reply' : 'Send';
    btn.setAttribute('aria-label', btn.title);
  }

  // --- composer

  function autoGrow() {
    const ta = $('#input');
    if (!ta.offsetParent) { ta.style.height = ''; updateSend(); return; } // hidden (projects page): measure later
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 280) + 'px';
    ta.style.overflowY = ta.scrollHeight > 280 ? 'auto' : 'hidden';
    updateSend();
  }

  function renderAttachments() {
    const box = $('#attachments');
    box.innerHTML = '';
    S.attachments.forEach((a, i) => {
      const remove = h('button', { type: 'button', html: ICON.x, 'aria-label': 'Remove ' + a.name, onclick: () => { a.reading?.abort(); S.attachments.splice(i, 1); renderAttachments(); updateSend(); } });
      if (a.image && !a.reading) {
        box.append(h('span', { class: 'att att-img', title: a.name }, h('img', { src: a.url, alt: a.name, onclick: () => lightbox(a.url, a.name) }), remove));
      } else {
        box.append(h('span', { class: 'att' + (a.reading ? ' reading' : ''), title: a.reading ? 'Reading the file…' : `${a.text.length} characters` }, h('span', { html: a.reading ? ICON.spin : ICON.file }), a.name, remove));
      }
    });
  }

  /// It shows up at once and can be removed while it is read; Send waits for it.
  /// `read` returns what the attachment `a` holds.
  async function attach(a, read) {
    a.reading = new AbortController();
    const { signal } = a.reading;
    const show = () => { renderAttachments(); updateSend(); };
    S.attachments.push(a);
    show();
    try {
      Object.assign(a, await read(signal));
    } catch (e) {
      if (!signal.aborted) toast(`${a.name}: ${e.message}`, true);
      S.attachments = S.attachments.filter((x) => x !== a);
    }
    a.reading = null;
    show();
  }

  const attachDocument = (f) => attach({ name: f.name, text: '' }, async (signal) => {
    const doc = await documentText(f, signal);
    if (doc.note && !signal.aborted) toast(`${f.name}: ${doc.note}`);
    return { text: doc.text };
  });

  async function addFiles(files) {
    const reading = [];
    let image = Promise.resolve(); // one after the other: scaling a photo takes much memory
    for (const f of files) {
      if (isDocument(f)) { reading.push(attachDocument(f)); continue; }
      if (f.type.startsWith('image/') && f.type !== 'image/svg+xml') {
        if (S.attachments.filter((a) => a.image).length >= 10) { toast('Attach at most 10 images per message', true); break; }
        const before = image;
        image = attach({ name: f.name || 'pasted image', image: true, url: '' }, async (signal) => { await before; return signal.aborted ? {} : imageAttachment(f); });
        reading.push(image);
        continue;
      }
      if (f.size > 2_000_000) { toast(`${f.name} is too large (2 MB max)`, true); continue; }
      let text;
      try { text = await fileText(f); } catch { toast(`${f.name} can't be read (folders can't be attached)`, true); continue; }
      if (text.includes('\u0000')) { toast(`${f.name} looks like a binary file`, true); continue; }
      S.attachments.push({ name: f.name, text });
    }
    renderAttachments();
    updateSend();
    await Promise.all(reading);
  }

  // --- the menu above the message box: skills with /, files with @

  /// `asked` counts the questions, so that an old answer doesn't open the menu again.
  const slash = { el: null, rows: [], hl: 0, asked: 0 };

  function openSlash(title, hint) {
    if (!slash.el) {
      slash.el = h('div', { class: 'slash-menu', role: 'listbox' });
      slash.el.onmousedown = (e) => e.preventDefault(); // keep focus in the message box
      $('#composer').append(slash.el);
    }
    slash.el.setAttribute('aria-label', title);
    slash.el.innerHTML = '';
    slash.el.append(h('div', { class: 'slash-head' }, h('span', {}, title), h('span', { class: 'kbd-hint' }, `↑↓ to choose · Enter to ${hint} · Esc to close`)));
  }

  function closeSlash() {
    slash.asked++;
    if (slash.el) slash.el.remove();
    slash.el = null;
    slash.rows = [];
  }

  function updateMenu() {
    const word = fileWord();
    if (word) updateFiles(word); else updateSlash();
  }

  /// The word with an @ that the caret is at the end of: where it starts, and what follows the @.
  /// A path with spaces is in quotes.
  function fileWord() {
    const input = $('#input'), before = input.value.slice(0, input.selectionStart);
    const m = /(?:^|[\s(])(@(?:"([^"\n]*)|([^\s@"]*)))$/.exec(before);
    return m && current().mode === 'agent' && !S.imageMode ? { at: before.length - m[1].length, q: m[2] ?? m[3] } : null;
  }

  async function updateFiles(word) {
    const asked = ++slash.asked;
    let files = [];
    try { ({ files } = await api(`/api/files?path=${encodeURIComponent(workspaceCwd())}&q=${encodeURIComponent(word.q)}`)); } catch { /* then there is nothing to choose */ }
    if (asked !== slash.asked) return; // typed on meanwhile
    if (!files.length) { closeSlash(); return; }
    openSlash('Files', 'insert');
    slash.rows = files.map((file) => {
      const folder = file.endsWith('/');
      return h('button', { type: 'button', class: 'slash-row', role: 'option', onclick: () => chooseFile(file) },
        h('span', { class: 'slash-icon', html: folder ? ICON.folder : ICON.file }),
        h('span', { class: 'slash-txt' }, h('span', { class: 'slash-name' }, baseName(file) + (folder ? '/' : '')), h('span', { class: 'slash-desc' }, file)));
    });
    slash.el.append(...slash.rows);
    slash.hl = 0;
    markSlash();
  }

  function chooseFile(file) {
    const input = $('#input'), word = fileWord();
    if (!word) { closeSlash(); return; }
    const folder = file.endsWith('/'), rest = input.value.slice(input.selectionStart);
    const quote = /\s/.test(file) ? '"' : '';
    const before = input.value.slice(0, word.at) + '@' + quote + file + (folder ? '' : quote + ' ');
    input.value = before + (folder ? rest : rest.replace(/^ /, ''));
    autoGrow();
    input.focus();
    input.setSelectionRange(before.length, before.length);
    if (folder) updateMenu(); else closeSlash(); // a folder: go on with what is in it
  }

  async function updateSlash() {
    const asked = ++slash.asked;
    const v = $('#input').value;
    // The menu is for the first word, while the caret is in it.
    const m = /^\/([\w.\-]*)(?=\s|$)/.exec(v);
    if (!m || S.imageMode || $('#input').selectionStart > m[0].length) { closeSlash(); return; }
    const list = await loadSkills(false, current().cwd);
    if (asked !== slash.asked || $('#input').value !== v) return; // typed on meanwhile
    const needle = m[1].toLowerCase();
    const shown = list.filter((s) => s.enabled && (!needle || s.name.toLowerCase().includes(needle) || s.description.toLowerCase().includes(needle)))
      .sort((a, b) => (b.name.toLowerCase().startsWith(needle) - a.name.toLowerCase().startsWith(needle)) || a.name.localeCompare(b.name));
    openSlash('Skills', 'use');
    slash.rows = shown.map((s) => h('button', { type: 'button', class: 'slash-row', role: 'option', onclick: () => chooseSlash(s.name) },
      h('span', { class: 'slash-icon', html: ICON.bolt }),
      h('span', { class: 'slash-txt' }, h('span', { class: 'slash-name' }, '/' + s.name), h('span', { class: 'slash-desc' }, s.description || 'No description')),
      h('span', { class: 'slash-src' }, SKILL_SOURCE[s.source] || s.source)));
    if (slash.rows.length) slash.el.append(...slash.rows);
    else if (!list.length && skillCache.error) slash.el.append(h('div', { class: 'slash-empty' }, 'Could not load skills: ' + skillCache.error + ' ',
      h('button', { type: 'button', class: 'link-btn', onclick: () => { skillCache.at = 0; updateSlash(); } }, 'Retry')));
    else slash.el.append(h('div', { class: 'slash-empty' }, list.length ? 'No skill matches.' : 'No skills yet. ',
      h('button', { type: 'button', class: 'link-btn', onclick: () => { closeSlash(); openSettings('skills'); } }, list.length ? 'Manage skills' : 'Create one')));
    slash.hl = 0;
    markSlash();
  }

  function markSlash() {
    slash.rows.forEach((r, i) => { r.classList.toggle('hl', i === slash.hl); if (i === slash.hl) r.scrollIntoView({ block: 'nearest' }); });
  }

  function chooseSlash(name) {
    const input = $('#input');
    input.value = '/' + name + ' ' + input.value.replace(/^\/[\w.\-]*\s*/, '');
    closeSlash();
    autoGrow();
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
  }

  /// Keys for the menu; true when the key was used.
  function slashKey(e) {
    if (!slash.el) return false;
    if (e.key === 'Escape') { closeSlash(); return true; }
    if (!slash.rows.length) return false;
    if (e.key === 'ArrowDown') { slash.hl = (slash.hl + 1) % slash.rows.length; markSlash(); return true; }
    if (e.key === 'ArrowUp') { slash.hl = (slash.hl - 1 + slash.rows.length) % slash.rows.length; markSlash(); return true; }
    if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') { slash.rows[slash.hl].click(); return true; }
    return false;
  }

  // --- events and settings

  function bind() {
    $('#model-btn').onclick = (e) => (menuOpen() ? closeMenu() : modelPicker(e.currentTarget));
    $('#role-btn').onclick = (e) => (menuOpen() ? closeMenu() : agentMenu(e.currentTarget));
    $('#perm-btn').onclick = (e) => permMenu(e.currentTarget);
    $('#plus').onclick = (e) => plusMenu(e.currentTarget);
    $('#cwd-btn').onclick = chooseWorkspace;

    const input = $('#input');
    input.oninput = () => { autoGrow(); updateMenu(); };
    input.addEventListener('blur', () => setTimeout(() => { if (document.activeElement !== input) closeSlash(); }, 150));
    input.onkeydown = (e) => {
      if (!e.isComposing && slashKey(e)) { e.preventDefault(); e.stopPropagation(); return; }
      if (e.key !== 'Enter' || e.isComposing) return;
      const go = S.ui.ctrl_enter ? (e.ctrlKey || e.metaKey) : !e.shiftKey && !e.ctrlKey;
      if (go) { e.preventDefault(); $('#composer').requestSubmit(); }
    };
    $('#composer').onsubmit = (e) => {
      e.preventDefault();
      const text = input.value.trim();
      if ((!text && !S.attachments.length) || (S.busy && (!S.canQueue || S.imageMode))) return;
      const typed = input.value;
      if (S.imageMode) {
        if (!text) { toast('Describe the image to generate', true); return; }
        input.value = '';
        autoGrow();
        generateImage(text, undefined, typed);
        return;
      }
      if (S.attachments.some((a) => a.reading)) { toast('Wait until the attached files are read, or remove them'); return; }
      input.value = '';
      autoGrow();
      closeSlash();
      const onlyImages = S.attachments.length && S.attachments.every((a) => a.image);
      const message = text || (onlyImages ? '' : 'Please look at the attached file(s).');
      if (S.busy) queueMessage(message, typed);
      else send(message, undefined, undefined, typed);
    };
    $('#stop').onclick = () => stop().catch((e) => toast(e.message, true));
    $('#image-mode').onclick = () => setImageMode(false);
    input.addEventListener('paste', (e) => {
      const files = [...(e.clipboardData ? e.clipboardData.files : [])].filter((f) => f.type.startsWith('image/'));
      if (files.length) { e.preventDefault(); addFiles(files); }
    });
    $('#file').onchange = (e) => { addFiles([...e.target.files]); e.target.value = ''; };
    // Drop files anywhere on the chat area; the composer shows a dashed outline meanwhile.
    const root = $('#main');
    root.addEventListener('dragover', (e) => { if (hasFiles(e)) { e.preventDefault(); $('#composer').classList.add('drag'); } });
    root.addEventListener('dragleave', (e) => { if (!root.contains(e.relatedTarget)) $('#composer').classList.remove('drag'); });
    root.addEventListener('drop', (e) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      $('#composer').classList.remove('drag');
      if (!isPage(S.view)) addFiles([...e.dataTransfer.files]); // no composer there
    });
  }

  /// The settings that change how a chat looks.
  function applyLook() {
    const dir = S.ui.direction === 'rtl' ? 'rtl' : 'ltr';
    $('#thread').dir = dir;
    $('#input').dir = dir;
    if (S.imageMode && !imagesReady()) setImageMode(false);
  }

  /// The view can be seen again: draw what happened meanwhile.
  function wake() {
    if (stale) renderThread();
    autoGrow();
  }

  /// The view is gone for good. Nothing of it goes on, except that a message on its way still
  /// arrives: its reply runs on the server.
  function dispose() {
    views.delete(view);
    host = { ...host, ...NO_HOST };
    S.nav++;
    if (S.stream) S.stream.ctl.abort();
    S.stream = S.streamItem = S.chat = null;
    for (const a of S.attachments) if (a.reading) a.reading.abort();
    for (const t of [commandsTimer, connectorTimer, drawTimer]) clearTimeout(t);
    disposeAgents();
    closeSlash();
  }

  const { agentNews, agentsPart, renderRole, agentMenu, loadAgents, disposeAgents } =
    AgentsPart(S, $, { current, setField, renderPanel, modelPicker, panelOpen: () => host.panelOpen() });

  bind();
  const view = {
    current, patchChat, branchChat, setField, saved: () => saving,
    openChat, stopStream, arrived, stop, send, compactChat, generateImage, applyEvent,
    renderThread, scrollBottom, renderHeader, renderStatus, renderTodos, renderAttachments,
    renderPanel, fillPanel, loadAgents,
    workspaceCwd, modelPicker, plusMenu, contextText,
    autoGrow, addFiles, applyLook, wake, dispose,
  };
  views.add(view);
  return view;
}
