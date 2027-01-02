// Noesys web UI: vanilla JS, no build step, no network dependencies.
'use strict';

// The app used to be called relay, orion, then Lumen: carry saved browser settings over once.
for (const oldName of ['lumen', 'orion', 'relay']) {
  for (const k of ['token', 'theme', 'draft', 'panel', 'planner']) {
    const old = localStorage.getItem(oldName + '.' + k);
    if (old != null && localStorage.getItem('noesys.' + k) == null) localStorage.setItem('noesys.' + k, old);
    localStorage.removeItem(oldName + '.' + k);
  }
}

const $ = (sel, el = document) => el.querySelector(sel);
const h = (tag, attrs = {}, ...kids) => {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'html') el.innerHTML = v;
    else if (k === 'class') el.className = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) if (kid != null && kid !== false) el.append(kid.nodeType ? kid : document.createTextNode(kid));
  return el;
};
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

const ICON = {
  plug: '<svg viewBox="0 0 24 24"><path d="M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4"/></svg>',
  copy: '<svg viewBox="0 0 24 24"><rect x="9" y="9" width="12" height="12" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg>',
  check: '<svg viewBox="0 0 24 24"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg>',
  x: '<svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6 6 18"/></svg>',
  edit: '<svg viewBox="0 0 24 24"><path d="M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16z"/></svg>',
  redo: '<svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/></svg>',
  more: '<svg viewBox="0 0 24 24"><circle cx="5" cy="12" r="1.3"/><circle cx="12" cy="12" r="1.3"/><circle cx="19" cy="12" r="1.3"/></svg>',
  spin: '<svg viewBox="0 0 24 24"><path d="M12 3a9 9 0 1 0 9 9"/></svg>',
  left: '<svg viewBox="0 0 24 24"><path d="m15 6-6 6 6 6"/></svg>',
  theme: '<svg viewBox="0 0 24 24"><path d="M20 14.5A8.5 8.5 0 0 1 9.5 4 8.5 8.5 0 1 0 20 14.5z"/></svg>',
  chev: '<svg viewBox="0 0 24 24"><path d="m9 6 6 6-6 6"/></svg>',
  pin: '<svg viewBox="0 0 24 24"><path d="M9 4h6l-1 5 4 4H6l4-4zM12 13v7"/></svg>',
  trash: '<svg viewBox="0 0 24 24"><path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/></svg>',
  down: '<svg viewBox="0 0 24 24"><path d="M12 4v12M6 10l6 6 6-6M5 20h14"/></svg>',
  up: '<svg viewBox="0 0 24 24"><path d="M6 15l6-6 6 6"/></svg>',
  laptop: '<svg viewBox="0 0 24 24"><rect x="5" y="5" width="14" height="10" rx="2"/><path d="M3 19h18"/></svg>',
  note: '<svg viewBox="0 0 24 24"><path d="M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8l-6 6H6a2 2 0 0 1-2-2zM20 14h-4a2 2 0 0 0-2 2v4"/></svg>',
  code: '<svg viewBox="0 0 24 24"><path d="m8 8-4 4 4 4M16 8l4 4-4 4M13.5 5l-3 14"/></svg>',
  diff: '<svg viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" rx="2"/><path d="M12 7v6M9 10h6M9 16h6"/></svg>',
  coins: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M15 9.2C14.5 8 13.4 7.5 12 7.5c-1.7 0-3 .8-3 2.2 0 3 6 1.6 6 4.6 0 1.4-1.3 2.2-3 2.2-1.5 0-2.7-.6-3.2-1.8M12 5.5v13"/></svg>',
  climb: '<svg viewBox="0 0 24 24"><path d="M3 20h5v-5h5v-5h5V5h3"/></svg>',
  shield: '<svg viewBox="0 0 24 24"><path d="M12 3 5 6v6c0 4.5 3 7.7 7 9 4-1.3 7-4.5 7-9V6z"/></svg>',
  calendar: '<svg viewBox="0 0 24 24"><rect x="4" y="5" width="16" height="15" rx="2"/><path d="M4 10h16M8 3v4M16 3v4"/></svg>',
  brain: '<svg viewBox="0 0 24 24"><path d="M9 4a3 3 0 0 0-3 3 3 3 0 0 0-2 5 3 3 0 0 0 2 5 3 3 0 0 0 6 1V5a3 3 0 0 0-3-1zM15 4a3 3 0 0 1 3 3 3 3 0 0 1 2 5 3 3 0 0 1-2 5 3 3 0 0 1-6 1"/></svg>',
  file: '<svg viewBox="0 0 24 24"><path d="M14 3H6v18h12V7zM14 3v4h4"/></svg>',
  gear: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M2 12h3M19 12h3M4.9 19.1 7 17M17 7l2.1-2.1"/></svg>',
  layout: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18M9 9v11"/></svg>',
  expand: '<svg viewBox="0 0 24 24"><rect x="5" y="5" width="14" height="14" rx="2"/></svg>',
  shrink: '<svg viewBox="0 0 24 24"><rect x="4" y="8" width="12" height="12" rx="2"/><path d="M8 8V6a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-2"/></svg>',
  windows: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="10" height="16" rx="2"/><rect x="16" y="4" width="5" height="7" rx="1.5"/><rect x="16" y="14" width="5" height="6" rx="1.5"/></svg>',
  bang: '<svg viewBox="0 0 24 24"><path d="M12 5v8M12 18.5v.1"/></svg>',
  warn: '<svg viewBox="0 0 24 24"><path d="M12 4 2.8 19.5h18.4zM12 10v4.2M12 16.9v.1"/></svg>',
  sound: '<svg viewBox="0 0 24 24"><path d="M4 9.5v5h3.5L12 18.5v-13L7.5 9.5zM15.5 9a4.2 4.2 0 0 1 0 6M18.3 6.5a8 8 0 0 1 0 11"/></svg>',
  mute: '<svg viewBox="0 0 24 24"><path d="M4 9.5v5h3.5L12 18.5v-13L7.5 9.5zM16 9.5l5 5M21 9.5l-5 5"/></svg>',
  cloud: '<svg viewBox="0 0 24 24"><path d="M7 18a4.5 4.5 0 0 1-.6-9 6 6 0 0 1 11.5 1.5A3.8 3.8 0 0 1 17.5 18z"/></svg>',
  cube: '<svg viewBox="0 0 24 24"><path d="m12 3 8 4.5v9L12 21l-8-4.5v-9zM12 12l8-4.5M12 12v9M12 12 4 7.5"/></svg>',
  chat: '<svg viewBox="0 0 24 24"><path d="M4 5h16v11H9l-5 4z"/></svg>',
  user: '<svg viewBox="0 0 24 24"><circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/></svg>',
  info: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5v.5"/></svg>',
  search: '<svg viewBox="0 0 24 24"><circle cx="11" cy="11" r="6"/><path d="m20 20-4.3-4.3"/></svg>',
  archive: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="4" rx="1"/><path d="M5 8v11h14V8M10 12h4"/></svg>',
  unarchive: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="4" rx="1"/><path d="M5 8v11h14V8M12 17v-6M9.5 13.5 12 11l2.5 2.5"/></svg>',
  upload: '<svg viewBox="0 0 24 24"><path d="M12 16V4M6 10l6-6 6 6M5 20h14"/></svg>',
  plus: '<svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>',
  minus: '<svg viewBox="0 0 24 24"><path d="M6 12h12"/></svg>',
  eye: '<svg viewBox="0 0 24 24"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>',
  refresh: '<svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/></svg>',
  logout: '<svg viewBox="0 0 24 24"><path d="M9 4H5v16h4M16 8l4 4-4 4M20 12H9"/></svg>',
  power: '<svg viewBox="0 0 24 24"><path d="M12 3v9M7 6.8a8 8 0 1 0 10 0"/></svg>',
  globe: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c5 5 5 13 0 18M12 3c-5 5-5 13 0 18"/></svg>',
  image: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="9" cy="10" r="2"/><path d="m21 17-5-5-9 8"/></svg>',
  clip: '<svg viewBox="0 0 24 24"><path d="m21 11-8.5 8.5a5 5 0 0 1-7-7L14 4a3.5 3.5 0 0 1 5 5l-8.5 8.5a2 2 0 0 1-3-3L15 7"/></svg>',
  folder: '<svg viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>',
  branch: '<svg viewBox="0 0 24 24"><circle cx="6" cy="5" r="2.2"/><circle cx="6" cy="19" r="2.2"/><circle cx="18" cy="8" r="2.2"/><path d="M6 7.2v9.6M18 10.2c0 4.3-6 3.4-11.2 6.6"/></svg>',
  undo: '<svg viewBox="0 0 24 24"><path d="M9 14 4 9l5-5"/><path d="M4 9h10a6 6 0 0 1 0 12h-3"/></svg>',
  swap: '<svg viewBox="0 0 24 24"><path d="M4 7h13l-3-3M20 17H7l3 3"/></svg>',
  sparkles: '<svg viewBox="0 0 24 24"><path d="M4 5h16v11H9l-5 4z"/><path d="M12 7.2l.9 2.4 2.4.9-2.4.9-.9 2.4-.9-2.4-2.4-.9 2.4-.9z"/></svg>',
  bolt: '<svg viewBox="0 0 24 24"><path d="M13 3 4 14h7l-1 7 9-11h-7z"/></svg>',
  star: '<svg viewBox="0 0 24 24"><path d="m12 4 2.4 5 5.6.6-4.2 3.8 1.2 5.5L12 16l-5 2.9 1.2-5.5L4 9.6 9.6 9z"/></svg>',
  compass: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="m15.5 8.5-2 5-5 2 2-5z"/></svg>',
  bug: '<svg viewBox="0 0 24 24"><rect x="7" y="7" width="10" height="12" rx="5"/><path d="M9 4.5 7.5 3M15 4.5 16.5 3M7 11H4M17 11h3M7 16H4M17 16h3M9 19l-1.5 2M15 19l1.5 2"/></svg>',
  wrench: '<svg viewBox="0 0 24 24"><path d="M14.5 6a4.5 4.5 0 0 0-5.8 5.8L3 17.5V21h3.5l5.7-5.7A4.5 4.5 0 0 0 18 9.5L15 12l-3-3z"/></svg>',
  review: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 12 3 3 7-7"/></svg>',
  book: '<svg viewBox="0 0 24 24"><path d="M4 4h7v16H4zM13 4h7v16h-7z"/><path d="M7 8h1M16 8h1"/></svg>',
  sliders: '<svg viewBox="0 0 24 24"><path d="M4 7h7M17 7h3M4 12h2M12 12h8M4 17h7M17 17h3"/><circle cx="13" cy="7" r="2"/><circle cx="8" cy="12" r="2"/><circle cx="13" cy="17" r="2"/></svg>',
};

// ------------------------------------------------------------------ state

const S = {
  info: null,
  models: [],
  chats: [],
  chat: null, // current ChatMeta
  items: [], // transcript items
  usage: null,
  tps: null,
  todos: [],
  context: null, // how full the model's context is: { used, window } in tokens
  queue: [], // messages waiting for the running reply: { id, text, images: count, held }
  busy: false,
  canQueue: false, // the running reply takes messages
  nav: 0, // counts view changes: an answer that belongs to an earlier view is dropped
  stream: null, // the reply this page is reading: { id: chat id, ctl }
  streamItem: null, // assistant item being streamed
  side: 'agent', // 'chat' | 'agent' (Code): whose chats the sidebar lists and what a new chat is
  last: { chat: null, agent: null }, // the chat that was open on each side, to come back to
  draft: { model: '', mode: 'agent', cwd: '', permission_mode: 'ask' },
  view: 'chat', // 'chat' | 'projects' (list) | 'project' (one project's page) | 'planner' (planner/*.js)
  project: null, // the open project page: {project, chats, knowledge_chars, capacity}
  projects: [], // project list, for names and the move-to-project dialog
  projQuery: '', projSort: 'recent', projArchived: false, projTrash: null,
  attachments: [], // {name, text}, with `reading` while the server reads a document
  token: localStorage.getItem('noesys.token') || '',
  search: '',
  foldersShut: new Set(), foldersFull: new Set(), // Code: folders in the sidebar that are closed, or show all their chats
  panelParts: {}, // which parts of the side panel are unfolded
  workspace: null, // active workspace card: { key, path, name, display, git_branch, exists }
  ui: {}, // Settings dialog preferences; filled from UI_DEFAULTS + /api/ui-settings at boot
};

// ------------------------------------------------------------------ api

async function api(path, opts = {}) {
  const headers = { ...(opts.headers || {}) };
  const token = S.token;
  const isFile = opts.body instanceof Blob; // sent as it is
  if (opts.body !== undefined && !isFile) headers['Content-Type'] = 'application/json';
  if (token) headers.Authorization = 'Bearer ' + token;
  // Past the browser's cache: there, a request waits for those of an earlier, reloaded page.
  const res = await fetch(path, { cache: 'no-store', ...opts, headers, body: opts.body !== undefined && !isFile ? JSON.stringify(opts.body) : opts.body });
  if (res.status === 401) {
    if (token === S.token) await askToken(); // else another request just asked for it
    return api(path, opts);
  }
  if (!res.ok) {
    let msg = res.statusText;
    try { msg = (await res.json()).error.message; } catch { /* not json */ }
    throw Object.assign(new Error(msg), { status: res.status });
  }
  if (res.status === 204) return null;
  const ct = res.headers.get('content-type') || '';
  return ct.includes('json') ? res.json() : res.text();
}

/// Ask for the server's key: one dialog, however many requests need it.
let signIn = null;
function askToken() {
  signIn = signIn || new Promise((resolve) => {
    const input = h('input', { type: 'password', placeholder: 'serve.api_key' });
    const m = modal('Sign in', h('form', { onsubmit: (e) => {
      e.preventDefault();
      S.token = input.value.trim();
      localStorage.setItem('noesys.token', S.token);
      m.close();
      signIn = null;
      resolve();
    } },
      h('div', { class: 'field' }, h('label', {}, 'API key'), input,
        h('div', { class: 'help' }, 'This Noesys server requires the key from serve.api_key in its config.')),
      h('div', { style: 'display:flex;justify-content:flex-end' },
        h('button', { type: 'submit', class: 'btn primary' }, 'Continue'))
    ), { small: true, closable: false });
    setTimeout(() => input.focus(), 30);
  });
  return signIn;
}

// ------------------------------------------------------------------ toast, modal, menu

let toastTimer;
function toast(msg, isErr = false) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = 'show' + (isErr ? ' err' : '');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.className = ''), isErr || msg.length > 60 ? 5000 : 2200); // time to read it
}

function modal(title, body, { small = false, wide = false, closable = true, onclose = null } = {}) {
  const root = $('#modal-root');
  const back = h('div', { class: 'modal-back' });
  const close = () => { back.remove(); if (onclose) onclose(); };
  const box = h('div', { class: 'modal' + (small ? ' small-modal' : '') + (wide ? ' settings-modal' : ''), role: 'dialog', 'aria-modal': 'true' },
    h('div', { class: 'modal-head' }, h('h2', {}, title),
      closable ? h('button', { class: 'icon-btn', html: ICON.x, 'aria-label': 'Close', onclick: close }) : null),
    h('div', { class: 'modal-body' }, body));
  back.append(box);
  if (closable) {
    // A click beside the dialog doesn't throw away a longer text being written in it.
    const edited = () => [...box.querySelectorAll('textarea')].some((t) => t.value !== t.defaultValue);
    back.addEventListener('mousedown', (e) => { if (e.target === back && !edited()) close(); });
    back.closeModal = close; // Esc closes the top-most dialog (see bind)
  }
  root.append(back);
  return { close, el: box };
}

function prompt2(title, label, value, help) {
  return new Promise((resolve) => {
    const input = h('input', { value: value || '' });
    const finish = (v) => { resolve(v); m.close(); };
    const m = modal(title, h('form', { onsubmit: (e) => { e.preventDefault(); finish(input.value); } },
      h('div', { class: 'field' }, h('label', {}, label), input, help ? h('div', { class: 'help' }, help) : null),
      h('div', { style: 'display:flex;justify-content:flex-end;gap:8px' },
        h('button', { type: 'button', class: 'btn', onclick: () => finish(null) }, 'Cancel'),
        h('button', { type: 'submit', class: 'btn primary' }, 'Save'))), { small: true, onclose: () => resolve(null) });
    setTimeout(() => { input.focus(); input.select(); }, 30);
  });
}

function confirm2(title, text, okLabel = 'Delete') {
  return new Promise((resolve) => {
    const m = modal(title, h('div', {}, h('p', { style: 'margin-top:0' }, text),
      h('div', { style: 'display:flex;justify-content:flex-end;gap:8px' },
        h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'),
        h('button', { class: 'btn danger', onclick: () => { resolve(true); m.close(); } }, okLabel))), { small: true, onclose: () => resolve(false) });
  });
}

/// Popup menu. Entries: {label, icon, run, danger, checked, sub} | {sep: true} | {heading: 'text'}.
function menu(anchor, entries, { cls = '', above = false } = {}) {
  const items = entries.map((e) => {
    if (e.sep) return h('div', { class: 'sep' });
    if (e.heading) return h('div', { class: 'menu-label' }, e.heading);
    if (e.el) return e.el;
    return h('button', { class: e.danger ? 'danger' : '', role: 'menuitem',
      html: (e.icon || '') + `<span>${esc(e.label)}${e.sub ? `<span class="sub">${esc(e.sub)}</span>` : ''}</span>` + (e.checked ? `<span class="tick">${ICON.check}</span>` : ''),
      onclick: () => { closeMenu(); e.run(); } });
  });
  const keys = anchor.matches(':focus-visible'); // opened with the keyboard, it takes the keyboard
  const el = popup(anchor, h('div', { class: 'menu ' + cls, role: 'menu', onkeydown: (e) => menuKeys(e, el, anchor) }, items), above);
  if (keys) el.querySelector('button')?.focus();
  return el;
}

/// The arrows go through a menu; Esc and Tab lead back to where it was opened.
function menuKeys(e, el, anchor) {
  const all = [...el.querySelectorAll('button:not(:disabled)')], k = all.indexOf(document.activeElement);
  const to = { ArrowDown: (k + 1) % all.length, ArrowUp: (k - 1 + all.length) % all.length, Home: 0, End: all.length - 1 }[e.key];
  if (e.altKey || e.ctrlKey || e.metaKey || !['BUTTON', 'BODY'].includes(document.activeElement.tagName)) return;
  if (all[to]) { e.preventDefault(); e.stopPropagation(); all[to].focus(); }
  else if (e.key === 'Escape' || e.key === 'Tab') { e.stopPropagation(); closeMenu(); anchor.focus(); }
}

function closeMenu() { $('#menu-root').innerHTML = ''; }

const menuOpen = () => !!$('#menu-root').firstChild;

/// Show `el` next to `anchor` (below it, or above when there is no room or `above`).
function popup(anchor, el, above = false) {
  const root = $('#menu-root');
  root.innerHTML = '';
  root.append(el);
  // With a UI scale, a CSS pixel inside the page is not a pixel of the window.
  el.style.left = '0px';
  const x0 = el.getBoundingClientRect().left;
  el.style.left = '100px';
  const scale = (el.getBoundingClientRect().left - x0) / 100 || 1;
  const r = anchor.getBoundingClientRect();
  const w = el.offsetWidth * scale, ht = el.offsetHeight * scale;
  el.style.left = Math.max(8, Math.min(r.left, innerWidth - w - 8)) / scale + 'px';
  const up = above ? r.top - ht - 6 >= 8 : r.bottom + ht + 8 > innerHeight;
  el.style.top = (up ? Math.max(8, r.top - ht - 6) : r.bottom + 6) / scale + 'px';
  setTimeout(() => document.addEventListener('mousedown', function off(ev) {
    if (!el.contains(ev.target) && !anchor.contains(ev.target)) { if (el.isConnected) closeMenu(); document.removeEventListener('mousedown', off); }
    else if (!el.isConnected) document.removeEventListener('mousedown', off);
  }), 0);
  return el;
}

// ------------------------------------------------------------------ markdown

const KEYWORDS = new Set(('as async await break case catch class const continue def default do elif else enum export extends false fn for from func function ' +
  'go if impl import in interface is let loop match mod mut new nil None null package pub return self Self static struct super switch this throw true True False try type typeof use var void where while with yield $true $false param foreach').split(' '));
const HASH_COMMENT = new Set(['py', 'python', 'sh', 'bash', 'zsh', 'shell', 'toml', 'yaml', 'yml', 'ps1', 'powershell', 'pwsh', 'r', 'rb', 'ruby', 'dockerfile', 'makefile', 'conf', 'ini']);

function highlight(code, lang) {
  lang = (lang || '').toLowerCase();
  if (!lang || lang === 'text' || lang === 'txt' || lang === 'plain') return esc(code);
  const hash = HASH_COMMENT.has(lang);
  const re = hash
    ? /(#.*$)|("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*')|\b(\d+(?:\.\d+)?)\b|(\$?[A-Za-z_][\w]*)/gm
    : /(\/\/.*$|\/\*[\s\S]*?\*\/|<!--[\s\S]*?-->)|("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)|\b(\d+(?:\.\d+)?)\b|([A-Za-z_$][\w$]*)/gm;
  let out = '', last = 0, m;
  while ((m = re.exec(code))) {
    out += esc(code.slice(last, m.index));
    const [tok, com, str, num, word] = m;
    if (com) out += `<span class="hl-c">${esc(com)}</span>`;
    else if (str) out += `<span class="hl-s">${esc(str)}</span>`;
    else if (num) out += `<span class="hl-n">${esc(num)}</span>`;
    else if (word && KEYWORDS.has(word)) out += `<span class="hl-k">${esc(word)}</span>`;
    else if (word && code[m.index + word.length] === '(') out += `<span class="hl-f">${esc(word)}</span>`;
    else out += esc(tok);
    last = m.index + tok.length;
    if (tok.length === 0) re.lastIndex++;
  }
  return out + esc(code.slice(last));
}

function codeBlock(code, lang) {
  return `<div class="code"><div class="code-head"><span>${esc(lang || 'text')}</span><button type="button" data-copy-code>Copy</button></div>` +
    `<pre><code>${highlight(code, lang)}</code></pre></div>`;
}

// A `*` or `_` with a space on its inner side is text: `*.txt and *.md`, `a * b * c`.
const emphasis = (s) => s
  // Bold may hold a lone star or a whole *italic* part.
  .replace(/\*\*(?!\s)((?:[^*\n]|\*(?![\s*])[^*\n]*(?<![\s*])\*(?=\*\*|(?!\*))|\*(?!\*)(?!(?![\s*])[^*\n]*(?<![\s*])\*(?:\*\*|(?!\*))))+?)(?<!\s)\*\*/g, '<strong>$1</strong>').replace(/__([^_\n]+)__/g, '<strong>$1</strong>')
  .replace(/(^|[^\w*])\*(?!\s)([^*\n]+)(?<!\s)\*(?![\w*])/g, '$1<em>$2</em>').replace(/(^|[^\w])_(?!\s)([^_\n]+)(?<!\s)_(?!\w)/g, '$1<em>$2</em>')
  .replace(/~~([^~\n]+)~~/g, '<del>$1</del>');

/// Punctuation after a bare URL belongs to the sentence, and so does a `)` that the URL didn't open.
function trimUrl(u) {
  let extra = u.split(')').length - u.split('(').length, end = u.length;
  for (;;) {
    const c = u[end - 1] || '';
    if (c === ')' && extra > 0) { extra--; end--; }
    else if (c === ';' && u.endsWith('&amp;', end)) end -= 5;
    else if (c && '.,:!?*~;'.includes(c)) end--;
    else return u.slice(0, end);
  }
}

/// Inline markdown to HTML. Code, links and images are taken out as numbered
/// placeholders as soon as they are made, so that no later rule can match inside
/// their attributes (that would break them, or let a message add its own).
function inline(s) {
  const held = [];
  const hold = (html) => `\u0000${held.push(html) - 1}\u0000`;
  const link = (url, html) => hold(`<a href="${url}" target="_blank" rel="noopener noreferrer">${html}</a>`);
  s = s.replace(/\u0000/g, '\uFFFD');
  s = s.replace(/\\([*_~`$<>#]|(?<=\d\\)\.|(?<=^\s*\\)[-+])|(`+)(?!`)(?:([^\n]*?[^`\n])\2(?!`))?/gm, (all, sign, ticks, c, at) => {
    if (sign) {
      // After a backslash it is only a character. In an address it stays there, for the link.
      const before = s.slice(Math.max(0, at - 200), at).split(/\s/).pop(), after = s.slice(at, at + 200).split(/\s/, 1)[0];
      return before.includes('://') ? sign : hold(esc(isPath(before, after) ? all : sign));
    }
    if (c == null) return all;
    if (ticks.length > 1) c = c.replace(/^ (.*\S.*) $/, '$1');
    return hold(`<code>${esc(c)}</code>`);
  });
  s = esc(s); // `text` and `url` below are escaped already
  s = s.replace(/(!?)\[((?:[^[\]]|\[[^[\]]*\])*)\]\(((?:[^\s()]|\([^\s()]*\))+)(?:\s+(?:&quot;[^\n]*?&quot;|&#39;[^\n]*?&#39;))?\s*\)/g, (_, bang, text, url) => {
    // Generated images are served by Noesys; src is filled in by hydrateImages (auth-aware).
    if (bang && /^\/api\/images\/img_[\w-]+\.(png|jpg|gif|webp)$/.test(url)) {
      const alt = text.replace(/\u0000\d+\u0000/g, '');
      return hold(`<img class="gen-img" data-src="${url}" alt="${alt}" title="${alt}">`);
    }
    if (!text) return '';
    if (!/^(https?:\/\/|#|\/)/i.test(url)) return text;
    return link(url, emphasis(text));
  });
  s = s.replace(/(^|[\s(*]|&quot;|&#39;|&lt;)(https?:\/\/(?:(?!&(?:quot|#39|lt|gt);)[^\s\u0000])+)/g, (_, pre, found) => {
    const url = trimUrl(found);
    return pre + link(url, url) + found.slice(url.length);
  });
  const fill = (t) => t.replace(/\u0000(\d+)\u0000/g, (_, i) => fill(held[+i]));
  // The one tag that models write, as a cell of a table has no other way to begin a new line.
  return fill(emphasis(s).replace(/&lt;br\s*\/?&gt;[ \t]*\n?/gi, '<br>'));
}

/// Whether the backslash between these two halves of a word is one of a path or a pattern, as
/// in C:\temp\*.txt, ..\*.js, %TEMP%\_x, src\*.rs or \d+\.\d
const isPath = (before, after) => /^["'(]?([a-z]:|%\w|\$[a-z]|~$|\.[.\\]*$)/i.test(before) || /\\[a-z\d]/i.test(before + after)
  || (/\w$/.test(before) && /^\\\*\.\w/.test(after));

const indentOf = (l) => l.match(/^\s*/)[0].replace(/\t/g, '    ').length;
/// A line without the first `n` columns of its indentation, counted as above.
function outdent(l, n) {
  let i = 0;
  for (; n > 0 && /\s/.test(l[i] || ''); i++) n -= l[i] === '\t' ? 4 : 1;
  return ' '.repeat(Math.max(0, -n)) + l.slice(i);
}
const LIST_RE = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;
const FENCE_RE = /^\s*(?:(`{3,})([^`]*)|(~{3,})(.*))$/;
const isBlockStart = (l) => FENCE_RE.test(l) || /^#{1,6}\s/.test(l) || /^\s*>/.test(l) || LIST_RE.test(l) || /^\s*([-*_])(\s*\1){2,}\s*$/.test(l);

function parseList(lines, i, depth) {
  const base = indentOf(lines[i]);
  const ordered = /^\s*\d/.test(lines[i]);
  const sameKind = (l) => LIST_RE.test(l) && /^\s*\d/.test(l) === ordered; // "- a" and "1. a" are two lists
  const start = ordered ? parseInt(lines[i].trim(), 10) : 1;
  const items = [];
  let cur = null;
  while (i < lines.length) {
    const l = lines[i];
    if (!l.trim()) {
      // The list goes on after them, or it ends here. Code often has two in a row.
      let k = i + 1;
      while (k < lines.length && !lines[k].trim()) k++;
      const next = lines[k];
      if (next !== undefined && cur && (indentOf(next) > base || (sameKind(next) && indentOf(next) === base))) { for (; i < k; i++) cur.lines.push(''); continue; }
      break;
    }
    const m = l.match(LIST_RE);
    const ind = indentOf(l);
    if (m && ind === base && !sameKind(l)) break;
    if (m && ind === base) { cur = { lines: [m[3]], off: base + m[2].length + 1 }; items.push(cur); i++; continue; }
    if (cur && ind > base) { cur.lines.push(outdent(l, cur.off)); i++; continue; }
    if (cur && !isBlockStart(l)) { cur.lines.push(l.trim()); i++; continue; } // lazy continuation
    break;
  }
  const lis = items.map((it) => {
    let first = it.lines[0];
    let box = '';
    const t = first.match(/^\[([ xX])\]\s+(.*)$/);
    if (t) { box = `<span class="task">${t[1] === ' ' ? '☐' : '☑'}</span>`; first = t[2]; }
    const rest = it.lines.slice(1);
    const body = FENCE_RE.test(first) ? md([first, ...rest].join('\n'), depth + 1)
      : rest.some((x) => x.trim()) ? inline(first) + md(rest.join('\n'), depth + 1) : inline(first);
    return `<li>${box}${body}</li>`;
  }).join('');
  return [ordered ? `<ol${start !== 1 ? ` start="${start}"` : ''}>${lis}</ol>` : `<ul>${lis}</ul>`, i];
}

function splitRow(l) {
  const cells = [''];
  // A pipe written \| or inside `code` is text, not the end of a cell.
  for (const part of l.trim().replace(/^\|/, '').match(/\\\||(`+)(?!`)(?:[^\n]*?[^`\n]\1(?!`))?|\||[^\\|`]+|\\/g) || []) {
    if (part === '|') cells.push('');
    else cells[cells.length - 1] += part.replace(/\\\|/g, '|');
  }
  if (cells.length > 1 && !cells[cells.length - 1]) cells.pop(); // the closing pipe
  return cells.map((c) => c.trim());
}

const TABLE_RULE_RE = /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/;
/// A table right under a line of text, with no blank line between.
const startsTable = (l, next = '') => l.includes('|') && next.includes('|') && TABLE_RULE_RE.test(next) && splitRow(l).length === splitRow(next).length;

const MAX_NESTING = 50; // quotes and lists inside each other; deeper ones show as text

function md(src, depth = 0) {
  if (depth > MAX_NESTING) return `<p>${inline(String(src))}</p>`;
  const lines = String(src).replace(/\r\n/g, '\n').split('\n');
  const out = [];
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    let m = l.match(FENCE_RE);
    if (m) {
      const fence = m[1] || m[3], indent = indentOf(l);
      const lang = (m[2] || m[4] || '').trim().match(/^[\w+#.-]*/)[0];
      // It ends at a line with only the same fence, at least as long.
      const ends = (x) => { const t = x.trim(); return t.length >= fence.length && t === fence[0].repeat(t.length); };
      const buf = [];
      i++;
      while (i < lines.length && !ends(lines[i])) buf.push(outdent(lines[i++], indent));
      i++;
      out.push(codeBlock(buf.join('\n'), lang));
      continue;
    }
    if (!l.trim()) { i++; continue; }
    if ((m = l.match(/^(#{1,6})\s+(.*?)(?:\s+#+)?\s*$/))) { out.push(`<h${m[1].length}>${inline(m[2])}</h${m[1].length}>`); i++; continue; }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(l)) { out.push('<hr>'); i++; continue; }
    if (/^\s*>/.test(l)) {
      const buf = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) buf.push(lines[i++].replace(/^\s*>\s?/, ''));
      out.push(`<blockquote>${md(buf.join('\n'), depth + 1)}</blockquote>`);
      continue;
    }
    if (l.includes('|') && i + 1 < lines.length && TABLE_RULE_RE.test(lines[i + 1])) {
      const head = splitRow(l);
      const aligns = splitRow(lines[i + 1]).map((c) => (c.startsWith(':') && c.endsWith(':') ? 'center' : c.endsWith(':') ? 'right' : ''));
      i += 2;
      const rows = [];
      while (i < lines.length && lines[i].includes('|') && lines[i].trim()) rows.push(splitRow(lines[i++]));
      const cell = (tag, c, k) => `<${tag}${aligns[k] ? ` style="text-align:${aligns[k]}"` : ''}>${inline(c)}</${tag}>`;
      out.push(`<table><thead><tr>${head.map((c, k) => cell('th', c, k)).join('')}</tr></thead><tbody>` +
        rows.map((r) => `<tr>${head.map((_, k) => cell('td', r[k] || '', k)).join('')}</tr>`).join('') + '</tbody></table>');
      continue;
    }
    if (LIST_RE.test(l)) { const [html, ni] = parseList(lines, i, depth); out.push(html); i = ni; continue; }
    const buf = [];
    while (i < lines.length && lines[i].trim() && !(buf.length && (isBlockStart(lines[i]) || startsTable(lines[i], lines[i + 1])))) buf.push(lines[i++]);
    out.push(`<p>${inline(buf.join('\n')).replace(/\n/g, '<br>')}</p>`);
  }
  return out.join('');
}

// ------------------------------------------------------------------ sidebar

function groupLabel(ts) {
  const d = new Date(ts), now = new Date();
  const day = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((day(now) - day(d)) / 86400000); // a day the clocks change isn't 24 hours
  if (diff < 1) return 'Today';
  if (diff < 2) return 'Yesterday';
  if (diff < 7) return 'Previous 7 days';
  if (diff < 30) return 'Previous 30 days';
  return d.toLocaleString(undefined, { month: 'long', year: 'numeric' });
}

async function loadChats() {
  const req = (S.chatsReq = (S.chatsReq || 0) + 1);
  try {
    const chats = await api('/api/chats' + (S.search ? '?q=' + encodeURIComponent(S.search) : ''));
    if (req !== S.chatsReq) return; // a newer request (another search) is on its way
    S.chats = chats;
    // The first chat in a folder makes a project of it.
    if (chats.some((c) => c.project && !S.projects.some((p) => p.id === c.project))) { await loadProjects(); renderHeader(); }
  } catch (e) { toast(e.message, true); }
  renderSidebar();
}

// Chat and Code are two sides of the app, each with chats of its own. A chat's mode says where it is.
const SIDES = {
  chat: { name: 'Chat', new: 'New Chat', what: 'Ask, write and think things through', none: ['No conversations yet', 'Ask a question or pick a suggested prompt'] },
  agent: { name: 'Code', new: 'New Code Chat', what: 'An agent that reads, edits and runs code in a folder', none: ['No code chats yet', 'Say what to build, fix or explain in your folder'] },
};
const sideOf = (c) => (c.mode === 'chat' ? 'chat' : 'agent');

/// Show the chats of a side. What the page itself shows stays as it is.
function useSide(side) {
  const changed = S.side !== side;
  S.side = side;
  document.body.classList.toggle('side-chat', side === 'chat');
  for (const b of $('#sides').children) {
    b.classList.toggle('on', b.dataset.side === side);
    b.setAttribute('aria-pressed', String(b.dataset.side === side));
  }
  $('#new-label').textContent = SIDES[side].new;
  if (!changed) return;
  localStorage.setItem('noesys.draft', JSON.stringify({ ...savedDraft(), mode: side }));
  renderSidebar();
}

/// Go to a side: to the chat that was open there, or to a new one. A project has chats of
/// both, so its page stays and only starts the other kind.
function goSide(side) {
  if (S.view === 'project') {
    if (side === S.side) return;
    useSide(side);
    S.draft = { ...S.draft, mode: side, model: S.project.project.model || draftModel(side) };
    renderHeader();
    renderThread();
    return;
  }
  if (side === S.side && S.view === 'chat') return;
  useSide(side);
  const id = S.last[side];
  if (!id) { newChat(); return; }
  S.keepSidebar = true; // on a small screen: its list is what one came for
  location.hash = '#/c/' + id;
}

/// The menu entry that gives a chat to the other side. `set` changes its mode.
function sideEntry(c, set) {
  const to = sideOf(c) === 'chat' ? 'agent' : 'chat';
  return { label: 'Move to ' + SIDES[to].name, sub: to === 'chat' ? 'It goes on without tools' : 'It can then work in a folder', icon: to === 'chat' ? ICON.chat : ICON.code, run: () => set(to) };
}

async function moveToSide(c, to) {
  const open = () => S.view === 'chat' && S.chat && S.chat.id === c.id;
  if (open()) await setField('mode', to);
  else await patchChat(c.id, { mode: to });
  for (const side of ['chat', 'agent']) if (S.last[side] === c.id) S.last[side] = null;
  if (open()) { S.last[sideOf(S.chat)] = c.id; useSide(sideOf(S.chat)); }
}

/// A chat is gone from the lists: don't come back to it.
function forgetLast(id) {
  for (const side of ['chat', 'agent']) if (!id || S.last[side] === id) S.last[side] = null;
}

function chatMenu(anchor, c) {
  menu(anchor, [
    { label: 'Rename', icon: ICON.edit, run: async () => {
      const t = await prompt2('Rename chat', 'Title', c.title);
      if (t && t.trim()) { await patchChat(c.id, { title: t.trim() }); }
    } },
    { label: c.pinned ? 'Unpin' : 'Pin', icon: ICON.pin, run: () => patchChat(c.id, { pinned: !c.pinned }) },
    { label: c.project ? 'Move to another project' : 'Add to project', icon: ICON.folder, run: () => moveToProject(c) },
    c.project && !c.archived && !wkSession(c.id) ? { label: 'Open as a session', sub: 'Side by side with others of its project', icon: ICON.windows, run: () => wkTakeIn(c) } : null,
    sideEntry(c, (to) => moveToSide(c, to)),
    { label: 'Duplicate', icon: ICON.copy, run: () => branchChat(c) },
    { label: 'Export as Markdown', icon: ICON.down, run: () => exportChat(c.id) },
    S.view === 'chat' && S.chat && S.chat.id === c.id && S.items.length > 2
      ? { label: 'Compact', sub: contextText() || 'Summarise the chat to free up context', icon: ICON.minus, run: () => compactChat(c) } : null,
    c.archived
      ? { label: 'Unarchive', icon: ICON.unarchive, run: async () => { if (await patchChat(c.id, { archived: false })) toast('Chat restored'); } }
      : { label: 'Archive', icon: ICON.archive, run: async () => {
        if (await patchChat(c.id, { archived: true })) { forgetLast(c.id); if (S.chat && S.chat.id === c.id) newChat(); toast('Chat archived'); }
      } },
    { label: 'Delete', icon: ICON.trash, danger: true, run: () => deleteChat(c) },
  ].filter(Boolean));
}

function renderSidebar() {
  const nav = $('#chat-list');
  nav.innerHTML = '';
  const mine = S.chats.filter((c) => sideOf(c) === S.side);
  const others = S.search ? S.chats.filter((c) => sideOf(c) !== S.side) : []; // a search finds both
  if (!mine.length && !others.length) {
    nav.classList.add('is-empty');
    nav.append(S.search
      ? h('div', { class: 'empty-state' },
          h('span', { class: 'es-ic', html: ICON.search }),
          h('b', {}, 'No chats match'),
          h('span', {}, 'Try a different search term.'))
      : h('div', { class: 'empty-state' },
          h('span', { class: 'es-ic', html: ICON.sparkles }),
          h('b', {}, SIDES[S.side].none[0]),
          h('span', {}, SIDES[S.side].none[1])));
    return;
  }
  nav.classList.remove('is-empty');
  const code = S.side === 'agent', folders = code ? folderGroups(mine.filter((c) => !c.pinned)) : [];
  const loose = code ? mine.filter((c) => c.pinned) : mine;
  let lastGroup = null;
  const label = (c) => {
    const g = sideOf(c) !== S.side ? 'In ' + SIDES[sideOf(c)].name : c.pinned ? 'Pinned' : groupLabel(c.updated);
    if (g !== lastGroup) { nav.append(h('div', { class: 'group-label' }, g)); lastGroup = g; }
  };
  for (const c of loose) { label(c); nav.append(chatItem(c)); }
  for (const g of folders) nav.append(folderGroup(g));
  for (const c of others) { label(c); nav.append(chatItem(c)); }
}

/// A chat in the sidebar.
function chatItem(c) {
  const session = wkSession(c.id), here = S.view === 'workspace' && session; // a click goes to its window
  const busy = (S.busy && S.chat && S.chat.id === c.id) || (session && session.status === 'running');
  const pin = h('button', { type: 'button', class: 'icon-btn pin-btn' + (c.pinned ? ' on' : ''), title: c.pinned ? 'Unpin' : 'Pin to top',
    'aria-label': c.pinned ? 'Unpin chat' : 'Pin chat', 'aria-pressed': String(!!c.pinned), html: ICON.pin,
    onclick: (e) => { e.preventDefault(); e.stopPropagation(); patchChat(c.id, { pinned: !c.pinned }); } });
  const more = h('button', { class: 'icon-btn more', html: ICON.more, title: 'Options', 'aria-label': 'Chat options',
    onclick: (e) => { e.preventDefault(); e.stopPropagation(); chatMenu(e.currentTarget, c); } });
  return h('a', { class: 'chat-item' + ((here ? wkNow.active : S.chat && S.chat.id) === c.id ? ' active' : ''), href: here ? `#/w/${WK.id}/${c.id}` : '#/c/' + c.id, title: c.title, 'data-chat': c.id },
    h('span', { class: 't' }, c.title),
    c.project && (sideOf(c) === 'chat' || c.pinned || S.side === 'chat') ? h('span', { class: 'proj-tag', title: 'In project ' + projectName(c.project), html: ICON.folder }) : null,
    busy ? h('span', { class: 'busy-dot' }) : null,
    pin,
    more);
}

// --- Code: every folder is a project, and its chats are listed below it

const sameFolder = (a, b) => { const key = (p) => localDisplay(p).replace(/\/+$/, ''); return key(a) === key(b) || (S.info && S.info.platform === 'windows' && key(a).toLowerCase() === key(b).toLowerCase()); };

/// Does the chat's project only say which folder it is in? Then its name needs no place of its own.
/// The same while the projects are still loading.
function isFolderChat(c) {
  if (sideOf(c) !== 'agent') return false;
  const p = S.projects.find((x) => x.id === c.project);
  return !p || (!!p.cwd && sameFolder(p.cwd, c.cwd));
}

/// [{ key, name, cwd, project, chats }], the one that is worked in first, then by the last message.
function folderGroups(chats) {
  const groups = new Map();
  for (const c of chats) {
    const p = S.projects.find((x) => x.id === c.project), key = c.project || c.cwd;
    if (!groups.has(key)) groups.set(key, { key, project: p, name: p ? p.name : baseName(c.cwd), cwd: (p && p.cwd) || c.cwd, chats: [] });
    groups.get(key).chats.push(c);
  }
  const here = current(), at = S.view === 'workspace' ? WK.id : S.chat ? S.chat.project : null;
  for (const g of groups.values()) g.here = at ? g.key === at : here.mode !== 'chat' && sameFolder(g.cwd, here.cwd);
  return [...groups.values()].sort((a, b) => b.chats[0].updated - a.chats[0].updated);
}

const SHOWN_CHATS = 5; // of each folder, until the user asks for more

function folderGroup(g) {
  const shut = S.foldersShut.has(g.key) && !S.search, active = S.chat && g.chats.findIndex((c) => c.id === S.chat.id);
  const all = S.search || S.foldersFull.has(g.key) || active >= SHOWN_CHATS || g.chats.length <= SHOWN_CHATS + 1;
  const chats = shut ? [] : all ? g.chats : g.chats.slice(0, SHOWN_CHATS);
  const flip = (set) => { if (!set.delete(g.key)) set.add(g.key); localStorage.setItem('noesys.folders', JSON.stringify([...S.foldersShut])); renderSidebar(); };
  const button = (icon, title, run) => h('button', { type: 'button', class: 'icon-btn', html: ICON[icon], title, 'aria-label': title, onclick: run });
  return h('section', { class: 'folder' + (g.here ? ' here' : '') },
    h('div', { class: 'folder-head' },
      h('button', { type: 'button', class: 'folder-name', title: g.cwd, 'aria-expanded': String(!shut), onclick: () => flip(S.foldersShut) },
        h('span', { class: 'folder-ic', html: ICON.folder }), h('span', { class: 't' }, g.name), shut ? h('span', { class: 'folder-n' }, String(g.chats.length)) : null),
      g.project ? button('more', `Options of ${g.name}`, (e) => projectMenu(e.currentTarget, { ...g.project, chat_count: S.chats.filter((c) => c.project === g.key).length })) : null,
      button('plus', `New chat in ${g.name}`, () => workIn(g.cwd, g.project && g.project.model))),
    ...chats.map(chatItem),
    shut || all ? null : h('button', { type: 'button', class: 'folder-rest', onclick: () => flip(S.foldersFull) }, `Show ${g.chats.length - SHOWN_CHATS} more`));
}

/// Start a new code chat in a folder. The chat that is open stays in its own.
function workIn(cwd, model) {
  S.draft = { ...S.draft, project: undefined, cwd };
  rememberFolder(cwd);
  useSide('agent');
  S.chat = null; // or its folder would count
  newChat();
  if (model) { S.draft.model = model; renderHeader(); }
}

/// The folder that new code chats start in, also after a restart.
const rememberFolder = (cwd) => localStorage.setItem('noesys.draft', JSON.stringify({ ...savedDraft(), cwd }));

/// Go on in the folder last worked in, if Noesys wasn't opened in one and it still exists.
async function lastFolder() {
  const cwd = savedDraft().cwd;
  if (!cwd || !S.info.cwd_is_home || sameFolder(cwd, S.info.cwd)) return;
  try { if ((await api('/api/workspace?path=' + encodeURIComponent(cwd))).exists) S.info.cwd = cwd; } catch { /* then in the usual one */ }
}

/// Where to work: the folders known from before, or another one.
function folderMenu(anchor) {
  const now = workspaceCwd(), last = (p) => Math.max(p.created, ...S.chats.filter((c) => c.project === p.id).map((c) => c.updated));
  const known = S.projects.filter((p) => p.cwd).sort((a, b) => last(b) - last(a)).slice(0, 8);
  menu(anchor, [
    known.length ? { heading: 'Projects' } : null,
    ...known.map((p) => ({ label: p.name, sub: localDisplay(p.cwd), icon: ICON.folder, checked: sameFolder(p.cwd, now), run: () => workIn(p.cwd, p.model) })),
    known.length ? { sep: true } : null,
    { label: 'Open another folder…', icon: ICON.plus, run: async () => {
      const nav = S.nav;
      const v = S.info.folder_picker ? await pickFolder(now) : await prompt2('Open a folder', 'Folder path', now, 'A new chat starts in this folder. Every folder is a project of its own.');
      if (v && v.trim() && nav === S.nav) workIn(v.trim());
    } },
  ].filter(Boolean), { cls: 'folder-menu' });
}

async function deleteChat(c) {
  if (!(await confirm2('Delete chat?', `"${c.title}" will be deleted permanently.`))) return;
  try {
    await api('/api/chats/' + c.id, { method: 'DELETE' }).catch((e) => { if (e.status !== 404) throw e; }); // 404: another tab did it
    forgetLast(c.id);
    if (S.chat && S.chat.id === c.id) location.hash = '#/';
    await loadChats();
  } catch (e) { toast(e.message, true); }
}

async function exportChat(id) {
  try {
    const text = await api('/api/chats/' + id + '/export');
    const c = S.chats.find((x) => x.id === id) || S.chat;
    saveAs(new Blob([text], { type: 'text/markdown' }), ((c && c.title) || 'chat').replace(/[^\p{L}\p{N}_-]+/gu, '-') + '.md');
  } catch (e) { toast(e.message, true); }
}

function saveAs(blob, name) {
  const a = h('a', { href: URL.createObjectURL(blob), download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(a.href), 10000);
}

// ------------------------------------------------------------------ header

const PERM_MODES = [
  ['plan', 'Plan first', 'Only reads, and writes a plan. You start the work'],
  ['ask', 'Ask before changes', 'Asks before editing files or running commands'],
  ['accept-edits', 'Auto-accept edits', 'Edits files freely, asks before commands'],
  ['bypass', 'Never ask', 'Acts without asking; use only in a sandbox'],
];

const baseName = (p) => String(p || '').replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p || '';

// ------------------------------------------------------------------ active workspace card

const localDisplay = (p) => String(p || '').replace(/\\/g, '/');

/// Choose a folder in the system's own window; null when cancelled.
async function pickFolder(start) {
  try {
    const r = await api('/api/pick-folder', { method: 'POST', body: { start: start || '' } });
    if (r.error) throw new Error(r.error);
    return r.path;
  } catch (e) { toast(e.message, true); return null; }
}

/// A field for a folder's path, with a button that opens the picker.
function folderField(input) {
  if (!(S.info && S.info.folder_picker)) return input;
  return h('div', { class: 'folder-field' }, input, h('button', { type: 'button', class: 'btn', onclick: async () => {
    const v = await pickFolder(input.value.trim() || workspaceCwd());
    if (v) input.value = v;
  } }, 'Browse…'));
}

// ------------------------------------------------------------------ side panel

/// The panel on the right, as in Claude Desktop: where the chat works, how full
/// its context is, its connectors, and the files it made and changed.
const PANEL_WIDE = matchMedia('(min-width: 1100px)'); // narrower, it lies over the chat

/// Is there room for it beside the chat? The built-in browser may have taken it.
const panelFits = () => PANEL_WIDE.matches && !$('#main').classList.contains('narrow');

/// The room has changed: show the panel where it fits, unless the user closed it.
const fitPanel = () => showPanel(panelFits() && localStorage.getItem('noesys.panel') !== '0', false);

const panelOpen = () => document.body.classList.contains('panel-open');

function showPanel(on, remember = true) {
  const sc = $('#messages');
  const atBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120;
  document.body.classList.toggle('panel-open', on);
  if (remember && panelFits()) localStorage.setItem('noesys.panel', on ? '1' : '0');
  fillPanel();
  if (atBottom && !isPage(S.view)) scrollBottom();
}

const commandTime = (s) => (s < 60 ? 'less than a minute' : s < 7200 ? plural(Math.floor(s / 60), 'minute') : plural(Math.floor(s / 3600), 'hour'));

/// The dot of a command and what is said about it.
const commandState = (c) => (c.running ? ['ready', `Running for ${commandTime(c.seconds)}`]
  : c.code == null ? ['', 'Stopped'] : c.code === 0 ? ['', 'Finished'] : ['error', `Failed with exit code ${c.code}`]);

const plusMinus = (f) => [h('span', { class: 'pl-add' }, '+' + f.added), ' ', h('span', { class: 'pl-del' }, '−' + f.removed)];

/// What was changed in a file, line by line.
const diffLines = (f) => h('pre', { class: 'df-lines' }, f.diff.split('\n').map((l) =>
  h('span', { class: { '+': 'add', '-': 'del', '@': 'at' }[l[0]] || '' }, l || ' ')));

/// Everything the chat changed, file by file.
function diffDialog(files) {
  const file = (f) => {
    const d = h('details', { class: 'df-file' }, h('summary', {},
      h('span', { class: 'pl-chev', html: ICON.chev }), h('span', { class: 'df-path', title: f.path }, f.path),
      f.kind === 'edited' ? null : h('span', { class: 'badge' }, f.kind), h('span', { class: 'df-n' }, ...plusMinus(f))));
    const fill = () => { if (d.open && d.children.length < 2) d.append(f.note ? h('p', { class: 'df-note' }, f.note) : diffLines(f)); };
    d.addEventListener('toggle', fill);
    d.open = files.length <= 5;
    fill();
    return d;
  };
  modal('Changes in this chat', h('div', {},
    h('p', { class: 'small muted', style: 'margin:0 0 10px' }, 'What this chat changed in its folder, all replies together. Files that Git ignores are listed only when a file tool changed them. To take changes back, use Review or Revert under a reply.'),
    ...files.map(file))).el.classList.add('diff-modal');
}

/// A file the chat made, as its last reply left it.
function viewOutput(f) {
  const rows = f.diff.split('\n');
  const text = rows.filter((l) => l[0] === '+').map((l) => l.slice(1)).join('\n');
  const cut = rows.length > 1 && rows[rows.length - 1].startsWith('@@');
  modal(baseName(f.path), h('div', {},
    h('div', { class: 'out-head' }, h('span', { class: 'df-path', title: f.path }, f.path), f.note || cut ? null : h('button', { class: 'btn', onclick: () => copyText(text, null) }, 'Copy')),
    f.note ? h('p', { class: 'df-note' }, f.note) : h('pre', { class: 'kview box' }, text),
    cut ? h('p', { class: 'df-note' }, 'This file is long: the rest is not shown.') : null)).el.classList.add('diff-modal');
}

// ------------------------------------------------------------------ status strip

const fmtN = (n) => (n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(1) + 'k' : String(n || 0));

/// What was last picked for a new chat: the side, and the model of each side. How much the agent may do
/// without asking is not remembered: that always starts from the setting.
function savedDraft() {
  try { return JSON.parse(localStorage.getItem('noesys.draft')) || {}; } catch { return {}; }
}

/// The model a new chat on this side starts with. `model` is from before the sides had their own.
function draftModel(side) {
  const saved = savedDraft();
  return (saved.models || {})[side] || saved.model || S.info.default_model;
}

function rememberModel(side, model) {
  const saved = savedDraft();
  localStorage.setItem('noesys.draft', JSON.stringify({ ...saved, models: { ...saved.models, [side]: model } }));
}

/// The default model was changed: new chats start with it, also in this tab.
function useDefaultModel() {
  localStorage.setItem('noesys.draft', JSON.stringify({ ...savedDraft(), model: undefined, models: undefined }));
  if (!S.draft.project) S.draft.model = S.info.default_model;
}

// ------------------------------------------------------------------ thread

/// For the start page of Chat, by the time of day and with the user's name, once they gave one.
function greeting(hour = new Date().getHours()) {
  const name = S.ui.name && S.ui.name !== 'User' ? ', ' + S.ui.name : '';
  return (hour < 5 || hour >= 22 ? 'Hello' : hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening') + name;
}

const SUGGESTION_ICONS = {
  'Get oriented': 'compass', 'Find a bug': 'bug', 'Make a change': 'wrench', 'Review recent work': 'review',
  'Explain a concept': 'book', 'Draft something': 'edit', 'Compare options': 'sliders', 'Brainstorm': 'star',
};

/// `btn` (a copy icon) shows a tick for a moment.
async function copyText(text, btn) {
  try {
    if (navigator.clipboard) await navigator.clipboard.writeText(text);
    else if (!copyBySelection(text)) throw new Error();
  } catch { toast('Copy failed', true); return; }
  if (!btn) { toast('Copied'); return; }
  btn.innerHTML = ICON.check;
  setTimeout(() => (btn.innerHTML = ICON.copy), 1200);
}

/// Browsers offer navigator.clipboard only on https and localhost, not on http://<LAN address>.
function copyBySelection(text) {
  const ta = h('textarea', { style: 'position:fixed;top:0;left:0;opacity:0' });
  ta.value = text;
  document.body.append(ta);
  ta.select();
  const ok = document.execCommand('copy');
  ta.remove();
  return ok;
}

function msgImages(urls) {
  if (!urls || !urls.length) return null;
  return h('div', { class: 'msg-images' }, urls.map((u, i) =>
    h('img', { src: u, alt: `Attached image ${i + 1}`, onclick: () => lightbox(u, `image-${i + 1}`) })));
}

/// A message that ran a skill starts with /name: show that as a chip.
function userText(item) {
  const pre = item.skill && '/' + item.skill;
  if (!pre || !item.text.startsWith(pre)) return [item.text];
  const rest = item.text.slice(pre.length).replace(/^\s+/, '');
  return [h('span', { class: 'skill-chip', title: 'Ran the skill ' + pre, html: ICON.bolt + `<span>${esc(pre)}</span>` }), rest ? ' ' + rest : ''];
}

/// `mcp__github__create_issue` shows as `github · create_issue`.
function toolLabel(name) {
  const m = /^mcp__(.+?)__(.+)$/.exec(name || '');
  return m ? `${m[1]} · ${m[2]}` : name === 'Planner' ? 'Schedule' : name; // its name on the page
}

/// Tool input comes from the model: a field can have any type.
const str = (v) => (typeof v === 'string' ? v : v == null ? '' : JSON.stringify(v));

/// A path as short as it can be: from the chat's folder `cwd` on, when it is in there.
function shortPath(path, cwd) {
  const plain = (s) => s.replace(/\\/g, '/'), root = plain(cwd || '').replace(/\/+$/, '') + '/';
  const same = /^[a-z]:/i.test(root) ? (s) => s.toLowerCase() : (s) => s;
  return root.length > 1 && same(plain(path)).startsWith(same(root)) ? path.slice(root.length) || path : path;
}

const fileOf = (p) => str((p.input || {}).file_path || (p.input || {}).path);

/// How many lines an Edit adds and removes: those between what stays at both ends.
function editSize(p) {
  const i = p.input || {};
  if (p.name !== 'Edit' || typeof i.old_string !== 'string' || typeof i.new_string !== 'string') return null;
  const lines = (s) => (s ? s.split('\n') : []), a = lines(i.old_string), b = lines(i.new_string);
  while (a.length && b.length && a[0] === b[0]) { a.shift(); b.shift(); }
  while (a.length && b.length && a[a.length - 1] === b[b.length - 1]) { a.pop(); b.pop(); }
  return [b.length && '+' + b.length, a.length && '−' + a.length].filter(Boolean).join(' ');
}

const STEP_KINDS = { Edit: 'edit', Write: 'edit', Bash: 'run', Read: 'read', Grep: 'search', Glob: 'search', LS: 'search', WebSearch: 'web', WebFetch: 'web', TerminalRead: 'terminal', BrowserOpen: 'browse', BrowserTab: 'browse', BrowserRead: 'browse', BrowserAct: 'browse', TodoWrite: 'list' };

/// Several steps in a few words: "Edited index.html, ran 2 commands, read 3 files".
function stepsText(tools) {
  const of = (kind) => tools.filter((p) => (STEP_KINDS[p.name] || 'other') === kind);
  const some = (did, names, things) => { const all = new Set(names); return !all.size ? null : all.size === 1 ? `${did} ${baseName([...all][0])}` : `${did} ${all.size} ${things}`; };
  const times = (kind, one, many) => { const n = of(kind).length; return !n ? null : n === 1 ? one : many.replace('#', n); };
  const worked = of('edit').filter((p) => !p.is_error);
  const text = [
    some('edited', worked.map(fileOf), 'files'),
    !worked.length && of('edit').length ? 'tried to edit' : null,
    times('run', 'ran a command', 'ran # commands'),
    some('read', of('read').map(fileOf).filter((f) => !worked.some((p) => fileOf(p) === f)), 'files'),
    times('search', 'searched the files', 'searched the files # times'),
    times('web', 'looked on the web', 'looked on the web # times'),
    of('browse').length ? 'used the browser' : null,
    of('terminal').length ? 'read your terminal' : null,
    times('other', 'used a tool', 'used # tools'),
  ].filter(Boolean).join(', ') || (of('list').length ? 'updated the task list' : 'thought');
  return text[0].toUpperCase() + text.slice(1);
}

/// What a step does right now.
function stepNow(p) {
  const kind = STEP_KINDS[p.name], name = baseName(fileOf(p));
  if (kind === 'edit') return 'Editing ' + name;
  if (kind === 'read') return 'Reading ' + name;
  if (kind === 'run') return 'Running ' + str((p.input || {}).command).trim().split('\n')[0];
  return { search: 'Searching the files', web: 'Looking on the web', browse: 'Using the browser', terminal: 'Reading your terminal', list: 'Updating the task list' }[kind] || 'Using ' + toolLabel(p.name);
}

function toolArg(p) {
  const i = p.input || {};
  if (p.name === 'Agent' && i.agent) return `${str(i.agent)}: ${str(i.description)}`;
  return str(i.command || i.file_path || i.pattern || i.path || i.url || i.description) || (p.summary || '').replace(/^\w+\((.*)\)$/, '$1');
}

function toolDetails(p) {
  const i = p.input || {};
  const parts = [];
  if (p.name === 'Edit' && typeof i.old_string === 'string') {
    const diff = h('pre', { class: 'diff' });
    for (const l of i.old_string.split('\n')) diff.append(h('span', { class: 'del' }, '- ' + l));
    for (const l of str(i.new_string).split('\n')) diff.append(h('span', { class: 'add' }, '+ ' + l));
    parts.push(h('div', { class: 'label' }, str(i.file_path) || 'change'), diff);
  } else if (p.name === 'Write' && typeof i.content === 'string') {
    parts.push(h('div', { class: 'label' }, str(i.file_path) || 'content'), h('pre', {}, clip(i.content, 20000)));
  } else if (p.name === 'Bash') {
    parts.push(h('div', { class: 'label' }, (str(i.description) || 'command') + (i.background ? ' (in the background)' : '')), h('pre', {}, str(i.command)));
  } else if (p.name === 'Agent') {
    parts.push(h('div', { class: 'label' }, 'task'), h('pre', {}, str(i.prompt)));
  } else if (p.name !== 'TodoWrite') {
    parts.push(h('div', { class: 'label' }, 'input'), h('pre', {}, JSON.stringify(i, null, 2)));
  }
  if (p.sub && p.sub.length) parts.push(h('div', { class: 'label' }, 'sub-agent steps'), h('div', { class: 'subtools' }, p.sub.map((s) => h('div', {}, '↳ ' + s))));
  if (p.result != null) parts.push(h('div', { class: 'label' }, p.is_error ? 'error' : 'result'), h('pre', { class: p.is_error ? 'err' : '' }, clip(p.result, 20000)));
  return parts;
}

const clip = (s, n) => (s.length > n ? s.slice(0, n) + `\n… (${s.length - n} more characters)` : s);

/// The Memory tool shows as a small "Memory updated" line, like ChatGPT's.
function renderMemoryTool(p) {
  const i = p.input || {};
  const label = p.result == null ? 'Updating memory…' : p.is_error ? 'Memory not updated' : { add: 'Memory updated', update: 'Memory updated', delete: 'Memory deleted' }[i.action] || 'Memory updated';
  return h('div', { class: 'mem-note' + (p.is_error ? ' err' : '') },
    h('span', { class: 'mem-ic', html: p.result == null ? ICON.spin : ICON.brain }),
    h('span', { class: 'mem-label' }, label),
    i.text ? h('span', { class: 'mem-text', title: str(i.text) }, str(i.text)) : null,
    p.is_error && p.result ? h('span', { class: 'mem-text' }, p.result) : null,
    h('button', { class: 'link-btn', onclick: () => openSettings('personalization') }, 'Manage'));
}

/// What the Planner tool changed, as a line like the one of Memory. The result names
/// the task or event; the input of a change may only hold its id.
function renderPlannerTool(p) {
  const said = str(p.result).split('\n')[0].replace(/^[^:]*: (task|event) \[\w+\] /, '');
  const label = p.result == null ? 'Updating schedule…' : p.is_error ? 'Schedule not updated'
    : { add: 'Added to schedule', update: 'Schedule updated', delete: 'Moved to schedule trash', restore: 'Restored in schedule' }[p.input.action];
  return h('div', { class: 'mem-note' + (p.is_error ? ' err' : '') },
    h('span', { class: 'mem-ic', html: p.result == null ? ICON.spin : ICON.calendar }),
    h('span', { class: 'mem-label' }, label),
    p.result == null ? null : h('span', { class: 'mem-text', title: said }, said));
}

const files = (n) => `${n} file${n === 1 ? '' : 's'}`;

const RUN_TEXT = {
  passed: 'passed', failed: 'failed', empty: 'ran no tests', timeout: 'did not finish',
  unclear: 'result unclear: its exit code was hidden and the output doesn\'t say',
};

/// [tone, headline] for a reply's proof.
function proofHeadline(p) {
  const verdict = p.comparison && p.comparison.verdict;
  switch (p.status) {
    case 'failed': return ['bad', 'A check failed'];
    case 'proven': return ['ok', 'Proven: the tests fail without this change and pass with it'];
    case 'passed': return verdict === 'same' ? ['warn', 'Tests pass, but also without this change'] : ['ok', 'Tests pass'];
    case 'stale': return ['warn', 'Not proven: files were changed after the last test run'];
    case 'built': return ['warn', 'It builds, but no test shows that it works'];
    default: return ['none', p.runs.some((r) => r.kind === 'test') ? 'Not proven: no test run succeeded' : 'Not proven: no tests were run'];
  }
}

const shortModel = (m) => String(m || '').split('/').pop();

/// Dollars: cents when there are some, else two digits that say something.
const money = (n) => '$' + (n === 0 ? '0' : n >= 0.01 ? n.toFixed(2) : n >= 0.000001 ? String(Number(n.toPrecision(2))) : '0.000001');

/// How a reply came about with Climb: which models tried, and what it cost.
/// `c.model` is set while it runs.
function renderClimb(c) {
  const line = (kind, icon, ...text) => h('div', { class: 'pf-line ' + kind }, h('span', { class: 'pf-ic', html: ICON[icon] }), h('span', {}, ...text));
  const name = (m) => h('b', { title: m }, shortModel(m));
  const kept = c.model ? null : c.attempts[c.attempts.length - 1];
  const lines = c.attempts.filter((a) => a !== kept || a.ended === 'failed').map((a) => {
    const undone = a === kept ? '' : ', so its changes were undone';
    return a.ended === 'failed' ? line('bad', 'x', name(a.model), ': ', h('code', {}, a.why), ' failed' + undone) : line('bad', 'x', name(a.model), ' could not answer: ' + a.why);
  });
  let title;
  if (c.checking) title = h('span', {}, 'Checking the work of ', name(c.model), ': ', h('code', {}, c.checking));
  else if (c.model) title = h('span', {}, c.attempts.length ? 'Moved up to ' : 'Starting with ', name(c.model));
  else if (!kept) title = 'No model answered';
  else if (kept.ended === 'failed') title = kept.model === c.top ? 'No model on the list passed the tests' : h('span', {}, 'Stopped at ', name(kept.model), ', tests fail');
  else if (kept.ended === 'error') title = 'No model on the list could answer';
  else if (kept.ended === 'stopped') title = h('span', {}, 'Stopped at ', name(kept.model));
  else title = h('span', {}, c.attempts.length > 1 ? 'Moved up to ' : 'Answered by ', name(kept.model),
    kept.ended === 'passed' ? ', tests pass' : '', kept.ended === 'unchecked' ? h('span', { class: 'cl-why' }, ` · not checked: ${kept.why.replaceAll('`', '')}`) : '');
  const known = kept && c.attempts.every((a) => a.cost != null);
  const total = known ? c.attempts.reduce((sum, a) => sum + a.cost, 0) : 0;
  return h('div', { class: 'proof climb' },
    h('div', { class: 'pf-head' },
      h('span', { class: 'pf-ic', html: c.model ? ICON.spin : ICON.climb }),
      h('span', { class: 'pf-title' }, title),
      known ? h('span', { class: 'cl-cost', title: 'Estimated from the price per token of each model that tried, without sub-agents.' + (c.saved ? ` The saving assumes that ${c.top} would have used as many tokens.` : '') },
        money(total), c.saved ? h('span', { class: 'cl-saved' }, ` · about ${money(c.saved)} less than ${shortModel(c.top)}`) : null) : null),
    ...lines);
}

const STEP_TEXT = {
  revert: { restore: 'back to its earlier content', create: 'comes back', delete: 'deleted (this reply created it)' },
  undo: { restore: 'changed again', create: 'created again', delete: 'deleted again' },
};

/// The pages that are no chat: they have no message box.
const isPage = (view) => view === 'projects' || view === 'planner' || view === 'workspace';

/// Draw the open page in place of the main chat. False when none is open.
function renderPage(thread) {
  const box = $('#main');
  box.classList.toggle('is-page', isPage(S.view));
  box.classList.toggle('is-project', S.view === 'project');
  $('#proj-panel').hidden = S.view !== 'project';
  if (!plHere()) plLeave();
  const wasPage = isPage(box.dataset.view);
  box.dataset.view = S.view;
  const work = S.view === 'workspace';
  box.classList.toggle('is-work', work);
  if (wasPage && !isPage(S.view)) autoGrow(); // the composer was hidden; size it now
  if (work) box.classList.remove('is-empty');
  wkShow(work);
  if (work) return true;
  if (isPage(S.view)) {
    box.classList.remove('is-empty');
    $('#below').innerHTML = '';
    thread.append(S.view === 'planner' ? plannerPage() : projectsPage());
    return true;
  }
  if (S.view === 'project' && S.project) {
    box.classList.remove('is-empty');
    thread.append(projectHeader());
    renderProjectChats();
    renderProjectPanel();
    return true;
  }
  return false;
}

/// What else shows where the user is: the project's name, the sidebar, the title of the tab.
function renderPlace(c) {
  document.body.classList.toggle('mode-chat', c.mode === 'chat' && S.view !== 'workspace');
  const pid = S.view === 'workspace' ? WK.id : S.view === 'chat' && S.chat && !isFolderChat(S.chat) ? S.chat.project : null;
  $('#crumb').hidden = !pid;
  if (pid) { $('#crumb').href = '#/p/' + pid; $('#crumb-label').textContent = projectName(pid); }
  $('#nav-projects').classList.toggle('active', S.view === 'projects' || S.view === 'project' || S.view === 'workspace');
  $('#nav-planner').classList.toggle('active', S.view === 'planner');
  $('#new-chat').classList.toggle('active', S.view === 'chat' && !S.chat);
  if (S.view === 'workspace') wkDrawName();
  else document.title = S.view === 'projects' ? 'Projects · Noesys'
    : S.view === 'planner' ? 'Schedule · Noesys'
    : S.view === 'project' && S.project ? `${S.project.project.name} · Noesys`
    : S.chat ? `${S.chat.title} · Noesys` : 'Noesys';
}

// Generated images live under /api/images, which needs the API key when one is
// set; <img> can't send headers, so fetch them and use blob: URLs in that case.
const imageCache = new Map();
function hydrateImages(root) {
  root.querySelectorAll('img.gen-img[data-src]').forEach((img) => {
    const src = img.dataset.src;
    img.removeAttribute('data-src');
    img.onclick = () => lightbox(img.src, src.split('/').pop());
    if (!S.token) { img.src = src; return; }
    if (imageCache.has(src)) { img.src = imageCache.get(src); return; }
    fetch(src, { headers: { Authorization: 'Bearer ' + S.token } })
      .then((r) => (r.ok ? r.blob() : Promise.reject(new Error(r.statusText))))
      .then((b) => { const u = URL.createObjectURL(b); imageCache.set(src, u); img.src = u; })
      .catch(() => { img.alt = 'Image not found'; img.classList.add('broken'); });
  });
}

function lightbox(src, name) {
  const back = h('div', { class: 'lightbox', onclick: (e) => { if (e.target === back) back.remove(); } },
    h('img', { src, alt: '' }),
    h('div', { class: 'lb-bar' },
      h('a', { class: 'btn', href: src, download: name || 'image' }, 'Download'),
      h('button', { class: 'btn', onclick: () => back.remove() }, 'Close')));
  back.closeModal = () => back.remove();
  $('#modal-root').append(back);
}

// ------------------------------------------------------------------ chats

/// What the saved chat doesn't have: errors, notices after the last text ("Stopped."),
/// and why another model went on.
function unsavedParts(item) {
  let k = item.parts.length;
  while (k && ['error', 'notice'].includes(item.parts[k - 1].type)) k--;
  return item.parts.filter((p, i) => i >= k || (p.type === 'notice' && / - falling back to /.test(p.text)));
}

/// The chat that the address names. Until it is loaded the page shows the one before it.
const addressed = () => (/^#\/c\/([\w-]+)/.exec(location.hash) || [])[1];

/// Replies to the main chat, each over a connection of its own.
const ownWire = {
  async send(id, body) {
    const headers = { 'Content-Type': 'application/json' };
    if (S.token) headers.Authorization = 'Bearer ' + S.token;
    const res = await fetch(`/api/chats/${id}/send`, { method: 'POST', headers, body: JSON.stringify(body) });
    if (res.ok) return { read: (onEvent, signal) => readSSE(res, onEvent, signal), leave: () => res.body.cancel() };
    let msg = res.statusText;
    try { msg = (await res.json()).error.message; } catch { /* */ }
    throw new Error(msg);
  },
  async follow(id, from, signal) {
    const headers = S.token ? { Authorization: 'Bearer ' + S.token } : {};
    const res = await fetch(`/api/chats/${id}/live${from ? '?' + new URLSearchParams(from) : ''}`, { headers, signal });
    if (!res.ok) throw new Error(res.statusText);
    return { read: (onEvent) => readSSE(res, onEvent), leave: () => res.body.cancel() };
  },
};

/// A reply is complete. Say so when nobody is looking.
function notifyDone(title, text) {
  if (!S.ui.notifications || !document.hidden || !('Notification' in window) || Notification.permission !== 'granted') return;
  try { new Notification(title || 'Noesys', { body: text.slice(0, 160) || 'Reply finished', icon: '/assets/icon.png' }); } catch { /* unsupported */ }
}

const main = ChatView(S, $, {
  wire: ownWire,
  shown: () => true,
  pace: () => 0,
  page: renderPage,
  header: renderPlace,
  panelOpen,
  panel(shown) {
    const btn = $('#panel-btn');
    $('#main').classList.toggle('has-panel', shown);
    btn.hidden = S.view !== 'chat';
    btn.classList.toggle('on', shown);
    btn.setAttribute('aria-expanded', String(shown));
  },
  address: addressed,
  show: (meta) => { location.hash = '#/c/' + meta.id; },
  made(meta) { S.last[sideOf(meta)] = meta.id; history.replaceState(null, '', '#/c/' + meta.id); },
  opened() {
    S.last[sideOf(S.chat)] = S.chat.id;
    useSide(sideOf(S.chat));
    renderSidebar();
    wkLooked();
  },
  lost: () => { location.hash = '#/'; },
  answered(item) {
    if (S.chat && wkAnswered(S.chat.id)) return;
    notifyDone(S.chat && S.chat.title, item.parts.filter((p) => p.type === 'text').map((p) => p.text).join(' ').trim());
  },
});
const {
  current, patchChat, branchChat, setField, openChat, stopStream, send, compactChat, generateImage, applyEvent,
  renderThread, scrollBottom, renderHeader, renderStatus, renderTodos, renderAttachments, renderPanel, fillPanel,
  workspaceCwd, modelPicker, plusMenu, contextText, autoGrow, addFiles,
} = main;

function newChat() {
  const from = S.chat && S.side === 'agent' && sideOf(S.chat) === 'agent' ? S.chat.cwd : null;
  S.nav++;
  stopStream();
  S.chat = null;
  S.items = [];
  S.usage = null;
  S.tps = null;
  S.todos = [];
  S.queue = [];
  S.context = null;
  S.view = 'chat';
  S.project = null;
  if (S.draft.project) resetDraft();
  S.draft = { ...S.draft, mode: S.side, model: draftModel(S.side), agent: '' }; // not the agent of the last chat
  if (from) { S.draft.cwd = from; rememberFolder(from); } // the next chat is in the same project
  S.last[S.side] = null;
  if (location.hash !== '#/') location.hash = '#/';
  renderHeader();
  renderSidebar();
  renderThread();
  $('#input').focus();
}

const dataUrlParts = (u) => {
  const [meta, data] = u.split(',');
  return { media_type: meta.slice(5, meta.indexOf(';')), data };
};

/// `signal` ends the reading, for a request that must not be cancelled itself.
async function readSSE(res, onEvent, signal) {
  const reader = res.body.getReader();
  const stop = () => reader.cancel().catch(() => {});
  if (signal && signal.aborted) stop(); else if (signal) signal.addEventListener('abort', stop);
  const dec = new TextDecoder();
  let buf = '';
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    buf += dec.decode(value, { stream: true });
    let k;
    while ((k = buf.indexOf('\n\n')) >= 0) {
      const chunk = buf.slice(0, k);
      buf = buf.slice(k + 2);
      const data = chunk.split('\n').filter((l) => l.startsWith('data:')).map((l) => l.slice(5).replace(/^ /, '')).join('\n');
      if (data) { try { onEvent(JSON.parse(data)); } catch { /* ignore */ } }
    }
  }
}

/// What is sent for a text with attachments: the files' text goes before it.
function withAttachments(text, attachments) {
  const files = attachments.filter((a) => !a.image).map((a) => `Attached file \`${a.name}\`:\n\n\`\`\`\n${a.text}\n\`\`\``);
  return { full: [...files, ...(text || !files.length ? [text] : [])].join('\n\n'), imageUrls: attachments.filter((a) => a.image).map((a) => a.url) };
}

const imageAttachments = (urls) => urls.map((url) => ({ name: 'image', url, image: true }));

// ------------------------------------------------------------------ image generation

const imagesReady = () => !!(S.ui.images && S.ui.images.enabled && S.ui.images.connection && S.ui.images.model);

// ------------------------------------------------------------------ composer

/// A drag brings files, not text or a link.
const hasFiles = (e) => e.dataTransfer && [...e.dataTransfer.types].includes('Files');

const IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];
const MAX_IMAGE_EDGE = 2048; // larger images are scaled down before sending
const MAX_IMAGE_BYTES = 4_500_000; // stay under the 5 MB per-image API limit

const readDataUrl = (f) => new Promise((res, rej) => { const r = new FileReader(); r.onload = () => res(r.result); r.onerror = () => rej(r.error); r.readAsDataURL(f); });
const loadImage = (src) => new Promise((res, rej) => { const i = new Image(); i.onload = () => res(i); i.onerror = () => rej(new Error('not a readable image')); i.src = src; });

/// Read an image file; convert or shrink it when the type or size won't be accepted.
async function imageAttachment(f) {
  let url = await readDataUrl(f);
  const img = await loadImage(url);
  const edge = Math.max(img.naturalWidth, img.naturalHeight);
  if (!IMAGE_TYPES.includes(f.type) || f.size > MAX_IMAGE_BYTES || edge > MAX_IMAGE_EDGE) {
    const scale = Math.min(1, MAX_IMAGE_EDGE / edge);
    const c = document.createElement('canvas');
    c.width = Math.max(1, Math.round(img.naturalWidth * scale));
    c.height = Math.max(1, Math.round(img.naturalHeight * scale));
    c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
    url = f.type === 'image/png' ? c.toDataURL('image/png') : '';
    if (!url || url.length * 0.75 > MAX_IMAGE_BYTES) url = c.toDataURL('image/jpeg', 0.88);
  }
  if (url.length * 0.75 > MAX_IMAGE_BYTES) throw new Error('image is too large even after resizing');
  return { name: f.name || 'pasted image', image: true, url };
}

const MAX_DOCUMENT_BYTES = 20 * 1024 * 1024;
const isDocument = (f) => /\.(pdf|docx|docm|doc)$/i.test(f.name) || f.type === 'application/pdf';

/// The text of a PDF or Word file, which the server reads: {text, note}.
async function documentText(f, signal) {
  if (f.size > MAX_DOCUMENT_BYTES) throw new Error('this file is larger than 20 MB');
  return api('/api/extract-text', { method: 'POST', body: f, signal });
}

/// The text of a file. One that isn't Unicode is most likely in Windows' older
/// encoding, such as a CSV from Excel: as UTF-8 it would lose every ä, é and €.
async function fileText(f) {
  const text = await f.text();
  const old = text.includes('\uFFFD') && !/[\u0080-\uFFFC]/.test(text);
  return old ? new TextDecoder('windows-1252').decode(await f.arrayBuffer()) : text;
}

// ------------------------------------------------------------------ settings (Open WebUI layout)

const UI_DEFAULTS = {
  theme: 'dark', notifications: false, session_sound: true, system: '', params: {},
  chat_bubble: true, widescreen: false, direction: 'ltr', ui_scale: 1, show_name: false,
  suggestions: true, show_usage: true, title_generation: true, expand_details: false,
  ctrl_enter: false, autoscroll: true, name: 'User', hidden_models: [],
  images: { enabled: false, connection: '', model: '', size: '1024x1024', quality: '' },
};

/// One save at a time, and only the last answer counts: an earlier one would
/// undo a change made since.
let uiSaving = Promise.resolve();

async function saveUi(patch) {
  S.ui = { ...S.ui, ...patch };
  applyUi();
  // Only the change: another window may have saved other settings since this one read them.
  const mine = uiSaving.then(() => api('/api/ui-settings', { method: 'PUT', body: patch }));
  const settled = (uiSaving = mine.catch(() => {}));
  try {
    const saved = await mine;
    if (uiSaving === settled) S.ui = { ...UI_DEFAULTS, ...saved };
    return true;
  } catch (e) { toast(e.message, true); return false; }
}

function applyUi() {
  setTheme(S.ui.theme);
  const c = document.body.classList;
  c.toggle('wide', !!S.ui.widescreen);
  c.toggle('hide-usage', !S.ui.show_usage);
  const scale = +S.ui.ui_scale || 1;
  document.body.style.zoom = scale !== 1 ? scale : '';
  document.body.style.setProperty('--ui-scale', scale); // vh and vw grow with the zoom too; the CSS divides by this
  renderUserButton();
  for (const v of views) v.applyLook();
}

function rerenderAll() {
  for (const v of views) { v.renderHeader(); v.renderThread(); }
  fillModelOptions();
}

function setTheme(t) {
  localStorage.setItem('noesys.theme', t);
  const actual = t === 'system' ? (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark') : t;
  const resolved = ['dark', 'light', 'oled'].includes(actual) ? actual : 'dark';
  document.documentElement.dataset.theme = resolved;
}

const THEME_ORDER = ['dark', 'oled', 'light'];
const THEME_LABEL = { dark: 'Dark', oled: 'OLED', light: 'Light' };

const nextTheme = () => THEME_ORDER[(THEME_ORDER.indexOf(document.documentElement.dataset.theme || 'dark') + 1) % THEME_ORDER.length];

function cycleTheme() {
  const next = nextTheme();
  setTheme(next);
  saveUi({ theme: next });
}

function initials(name) {
  const parts = String(name || 'U').trim().split(/\s+/).filter(Boolean);
  return ((parts[0] || 'U')[0] + (parts.length > 1 ? parts[parts.length - 1][0] : '')).toUpperCase();
}

function avatarEl(name, cls = '') {
  let hash = 0;
  for (const ch of String(name)) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return h('span', { class: 'avatar-init ' + cls, style: `background:hsl(${hash % 360} 55% 45%)` }, initials(name));
}

/// The user's photo, or their initials.
function userAvatar(cls = '', name = S.ui.name, pic = S.ui.avatar) {
  return pic ? h('img', { class: 'avatar-init avatar-img ' + cls, src: pic, alt: '' }) : avatarEl(name || 'User', cls);
}

/// Let the user pick a photo; resolves to a small square JPEG data URL (or null).
function pickPhoto() {
  return new Promise((resolve) => {
    const input = h('input', { type: 'file', accept: 'image/*' });
    input.onchange = () => {
      const f = input.files[0];
      if (!f) return resolve(null);
      const img = new Image();
      img.onload = () => {
        const n = 160, c = document.createElement('canvas');
        c.width = c.height = n;
        const s = Math.min(img.width, img.height);
        c.getContext('2d').drawImage(img, (img.width - s) / 2, (img.height - s) / 2, s, s, 0, 0, n, n);
        URL.revokeObjectURL(img.src);
        resolve(c.toDataURL('image/jpeg', 0.85));
      };
      img.onerror = () => { toast('That file is not an image', true); resolve(null); };
      img.src = URL.createObjectURL(f);
    };
    input.click();
  });
}

function renderUserButton() {
  const b = $('#user-btn');
  if (!b) return;
  b.innerHTML = '';
  b.append(userAvatar('sm'), h('span', { class: 't' }, S.ui.name || 'User'), h('span', { id: 'sb-status' }), h('span', { class: 'user-chev', html: ICON.chev }));
  for (const v of views) v.renderStatus();
}

/// First start: a local profile, no account or password. Everything stays on this computer.
function showWelcome() {
  return new Promise((resolve) => {
    let pic = S.ui.avatar || null;
    const name = h('input', { class: 'welcome-input', placeholder: 'Your name', maxlength: '40', value: S.ui.name && S.ui.name !== 'User' ? S.ui.name : '' });
    const picBox = h('button', { type: 'button', class: 'welcome-pic', title: 'Add a photo (optional)', 'aria-label': 'Add a photo' });
    const drawPic = () => { picBox.innerHTML = ''; picBox.append(userAvatar('xl', name.value.trim() || '?', pic), h('span', { class: 'welcome-pic-edit', html: ICON.edit })); };
    picBox.onclick = async () => { const p = await pickPhoto(); if (p) { pic = p; drawPic(); } };
    name.oninput = drawPic;
    drawPic();
    const back = h('div', { class: 'welcome' });
    const finish = async () => {
      const n = name.value.trim();
      if (!n) { name.focus(); toast('Type a name to continue', true); return; }
      if (await saveUi({ name: n, avatar: pic || '', profile_done: true })) { back.remove(); renderUserButton(); renderThread(); resolve(); }
    };
    name.onkeydown = (e) => { if (e.key === 'Enter') finish(); };
    const restore = h('input', { type: 'file', accept: '.zip,application/zip', hidden: true });
    restore.onchange = async () => { if (restore.files[0] && (await restoreBackup(restore.files[0]))) location.reload(); restore.value = ''; };
    back.append(h('div', { class: 'welcome-card' },
      h('img', { class: 'welcome-logo', src: '/assets/icon.png', alt: '' }),
      h('h1', {}, 'Welcome to Noesys'),
      h('p', { class: 'muted' }, 'No account needed. Your profile, chats and settings stay on this computer, and you can change your name any time in Settings.'),
      picBox, name,
      h('button', { class: 'btn primary welcome-go', onclick: finish }, 'Get started'),
      h('button', { class: 'link-btn', onclick: () => restore.click() }, 'Restore from a backup instead'),
      restore));
    document.body.append(back);
    setTimeout(() => name.focus(), 50);
  });
}

// --- backup & restore

async function downloadBackup(withSecrets, btn) {
  const old = btn && btn.innerHTML;
  if (btn) { btn.disabled = true; btn.textContent = 'Preparing backup…'; }
  try {
    const res = await fetch('/api/backup' + (withSecrets ? '?secrets=1' : ''), { headers: S.token ? { Authorization: 'Bearer ' + S.token } : {} });
    if (!res.ok) { let m = res.statusText; try { m = (await res.json()).error.message; } catch { /* */ } throw new Error(m); }
    const blob = await res.blob();
    const name = (/filename="([^"]+)"/.exec(res.headers.get('content-disposition') || '') || [])[1] || 'noesys-backup.zip';
    saveAs(blob, name);
    toast(`Backup saved: ${name} (${fmtBytes(blob.size)})`);
  } catch (e) { toast('Backup failed: ' + e.message, true); }
  if (btn) { btn.disabled = false; btn.innerHTML = old; }
}

const fmtBytes = (n) => (n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(0) + ' KB' : (n / 1048576).toFixed(1) + ' MB');

/// Upload a backup .zip; true when it was restored.
async function restoreBackup(file) {
  if (!(await confirm2('Restore this backup?', `Chats, images, projects, settings, memory, skills and MCP servers from “${file.name}” replace the ones with the same name here. If it includes the schedule, that replaces your whole schedule: tasks and events added since the backup are removed. Your current data is saved first in ~/.noesys/backups, so you can go back.`, 'Restore'))) return false;
  toast('Restoring…');
  try {
    const res = await fetch('/api/restore', { method: 'POST', body: file, headers: { 'Content-Type': 'application/zip', ...(S.token ? { Authorization: 'Bearer ' + S.token } : {}) } });
    const r = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error((r.error && r.error.message) || res.statusText);
    toast(`Restored ${plural(r.chats, 'chat')} and ${plural(r.images, 'image')}` + (r.warning ? ' — ' + r.warning : ''), !!r.warning);
    return true;
  } catch (e) { toast('Restore failed: ' + e.message, true); return false; }
}

function userMenu(anchor) {
  const entries = [
    { label: 'Settings', icon: ICON.gear, run: () => openSettings() },
    { label: 'Theme: ' + THEME_LABEL[document.documentElement.dataset.theme || 'dark'], sub: 'Click for ' + THEME_LABEL[nextTheme()], icon: ICON.theme, run: cycleTheme },
    { label: 'Archived Chats', icon: ICON.archive, run: () => openArchived() },
    { label: 'Keyboard shortcuts', icon: ICON.info, run: () => openSettings('about') },
  ];
  if (S.token) entries.push({ sep: true }, { label: 'Sign out', icon: ICON.logout, run: () => { localStorage.removeItem('noesys.token'); S.token = ''; location.reload(); } });
  if (S.info && S.info.can_quit) entries.push({ sep: true }, { label: 'Quit Noesys', icon: ICON.power, run: quitNoesys });
  menu(anchor, entries, { cls: 'user-menu', above: true });
}

/// End Noesys itself, where this page is all there is to see of the app (src/desktop.rs).
async function quitNoesys() {
  if (!(await confirm2('Quit Noesys?', 'Replies and commands that are still running end too. If you only close this tab, Noesys keeps running.', 'Quit'))) return;
  try { await api('/api/quit', { method: 'POST' }); } catch (e) { toast(e.message, true); return; }
  // On a page of its own: nothing of this one goes on, asking a server that is gone.
  const { color, backgroundColor } = getComputedStyle(document.body);
  const bye = `<!DOCTYPE html><title>Noesys</title><body style="margin:0;height:100vh;display:grid;place-content:center;text-align:center;font:15px/1.7 system-ui;color:${color};background:${backgroundColor}"><b>Noesys has quit</b>You can close this tab.`;
  location.replace(URL.createObjectURL(new Blob([bye], { type: 'text/html' })));
}

// --- small building blocks
const section = (title, ...kids) => h('div', { class: 'st-section' }, title ? h('div', { class: 'st-title' }, title) : null, ...kids);
const row = (label, control, help) => h('div', { class: 'st-row' },
  h('div', { class: 'st-label' }, h('div', {}, label), help ? h('div', { class: 'st-help' }, help) : null), control);
const hr = () => h('hr', { class: 'st-hr' });

/// `onchange` returns false when the change could not be saved: the switch goes back.
function toggle(on, onchange) {
  const b = h('button', { type: 'button', class: 'switch', role: 'switch' });
  const set = (v) => { on = v; b.classList.toggle('on', on); b.setAttribute('aria-checked', String(on)); };
  set(!!on);
  b.set = set; // for a value that arrives after the switch is made
  b.onclick = async () => {
    set(!on);
    const now = on;
    if ((await onchange(now)) === false && on === now) set(!now);
  };
  return b;
}

function selectEl(value, options, onchange) {
  const s = h('select', { class: 'st-select', onchange: () => onchange(s.value) }, options.map(([v, l]) => h('option', { value: v }, l)));
  s.value = String(value);
  return s;
}

function saveBar(fn) {
  return h('div', { class: 'st-save' }, h('button', { class: 'btn-pill', onclick: fn }, 'Save'));
}

// --- tabs

const TABS = [
  { k: 'general', label: 'General', icon: 'gear', keys: 'theme notifications system prompt advanced parameters temperature top seed stop tokens reasoning approvals', render: generalTab },
  { k: 'interface', label: 'Interface', icon: 'layout', keys: 'chat bubble widescreen direction scale username suggestions usage title generation details enter scroll', render: interfaceTab },
  { k: 'connections', label: 'Connections', icon: 'cloud', keys: 'openai anthropic api url key provider ollama llama openrouter groq', render: connectionsTab },
  { k: 'models', label: 'Models', icon: 'cube', keys: 'default task fast model hide show', render: modelsTab },
  { k: 'images', label: 'Images', icon: 'image', keys: 'image generation dall-e gpt-image size quality vision picture', render: imagesTab },
  { k: 'search', label: 'Web Search', icon: 'globe', keys: 'internet websearch brave tavily searxng key', render: webSearchTab },
  ...(BR_HAS ? [{ k: 'browser', label: 'Browser', icon: 'compass', keys: 'web pages tabs links search engine history cookies cache bookmarks passwords tracking assistant sign-ins delete data', render: browserTab }] : []),
  { k: 'personalization', label: 'Personalization', icon: 'brain', keys: 'memory remember forget personal preferences about me planner tasks events calendar schedule reminders notifications deadline', render: personalizationTab },
  { k: 'skills', label: 'Skills', icon: 'bolt', keys: 'skill slash command skill.md claude instructions', render: skillsTab },
  { k: 'mcp', label: 'MCP', icon: 'plug', keys: 'mcp model context protocol server tools connector integration npx', render: mcpTab },
  { k: 'chats', label: 'Chats', icon: 'chat', keys: 'import export archive archived delete', render: chatsTab },
  { k: 'spending', label: 'Spending', icon: 'coins', keys: 'cost price money dollars usage budget monthly limit tokens', render: spendingTab },
  { k: 'account', label: 'Account', icon: 'user', keys: 'profile name avatar photo username backup restore export import move api key endpoint sign out', render: accountTab },
  { k: 'about', label: 'About', icon: 'info', keys: 'version shortcuts keyboard files', render: aboutTab },
];

function openSettings(tab = 'general') {
  let cur = tab;
  const body = h('div', { class: 'st-body' });
  const list = h('div', { class: 'st-tabs' });
  const search = h('input', { type: 'search', placeholder: 'Search', 'aria-label': 'Search settings' });
  const m = modal('Settings', h('div', { class: 'settings' },
    h('div', { class: 'st-nav' }, h('div', { class: 'st-search', html: ICON.search }, search), list), body), { wide: true });
  const show = (k) => {
    cur = k;
    list.querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.k === k));
    // A page of its own: a tab still loading can't write into the one opened after it.
    const pane = h('div', { class: 'st-pane' });
    body.replaceChildren(pane);
    body.scrollTop = 0;
    TABS.find((t) => t.k === k).render(pane, m);
  };
  const draw = () => {
    const q = search.value.trim().toLowerCase();
    list.innerHTML = '';
    const shown = TABS.filter((t) => !q || `${t.label} ${t.keys}`.toLowerCase().includes(q));
    for (const t of shown) list.append(h('button', { 'data-k': t.k, class: t.k === cur ? 'on' : '', html: ICON[t.icon] + `<span>${t.label}</span>`, onclick: () => show(t.k) }));
    if (!shown.length) list.append(h('div', { class: 'st-help', style: 'padding:6px 10px' }, 'No results'));
  };
  search.oninput = draw;
  draw();
  show(tab);
}

const PARAMS = [
  { k: 'reasoning_effort', label: 'Reasoning Effort', type: 'text', def: 'medium', help: 'For reasoning models, e.g. low, medium, high.' },
  { k: 'seed', label: 'Seed', type: 'int', def: 0 },
  { k: 'stop', label: 'Stop Sequence', type: 'list', def: [], help: 'Separate several with commas.' },
  { k: 'temperature', label: 'Temperature', type: 'range', min: 0, max: 2, step: 0.05, def: 0.8 },
  { k: 'top_k', label: 'Top K', type: 'range', min: 0, max: 100, step: 1, def: 40, int: true },
  { k: 'top_p', label: 'Top P', type: 'range', min: 0, max: 1, step: 0.05, def: 0.9 },
  { k: 'min_p', label: 'Min P', type: 'range', min: 0, max: 1, step: 0.05, def: 0 },
  { k: 'frequency_penalty', label: 'Frequency Penalty', type: 'range', min: -2, max: 2, step: 0.05, def: 0 },
  { k: 'presence_penalty', label: 'Presence Penalty', type: 'range', min: -2, max: 2, step: 0.05, def: 0 },
  { k: 'max_tokens', label: 'Max Tokens', type: 'range', min: 1, max: 128000, step: 1, def: 4096, int: true },
];

function paramRow(p, params) {
  const wrap = h('div', { class: 'st-param' });
  const draw = () => {
    wrap.innerHTML = '';
    const custom = Object.prototype.hasOwnProperty.call(params, p.k);
    wrap.append(row(p.label, h('button', { type: 'button', class: 'pill-btn', onclick: () => {
      if (custom) delete params[p.k];
      else params[p.k] = Array.isArray(p.def) ? [] : p.def;
      draw();
    } }, custom ? 'Custom' : 'Default')));
    if (!custom) return;
    if (p.type === 'range') {
      const parse = (v) => (p.int ? parseInt(v, 10) : parseFloat(v));
      const r = h('input', { type: 'range', min: p.min, max: p.max, step: p.step, value: params[p.k] });
      const n = h('input', { type: 'number', class: 'st-num', min: p.min, max: p.max, step: p.step, value: params[p.k] });
      r.oninput = () => { params[p.k] = parse(r.value); n.value = r.value; };
      n.oninput = () => { const v = parse(n.value); if (!Number.isNaN(v)) { params[p.k] = v; r.value = v; } };
      wrap.append(h('div', { class: 'st-range' }, r, n));
    } else if (p.type === 'int') {
      const n = h('input', { type: 'number', class: 'st-input', step: 1, value: params[p.k] });
      n.oninput = () => { const v = parseInt(n.value, 10); params[p.k] = Number.isNaN(v) ? 0 : v; };
      wrap.append(n);
    } else if (p.type === 'list') {
      const t = h('input', { class: 'st-input', value: (params[p.k] || []).join(', '), placeholder: 'e.g. ###, </answer>' });
      t.oninput = () => { params[p.k] = t.value.split(',').map((s) => s.trim()).filter(Boolean); };
      wrap.append(t);
    } else {
      const t = h('input', { class: 'st-input', value: params[p.k] || '' });
      t.oninput = () => { params[p.k] = t.value.trim(); };
      wrap.append(t);
    }
    if (p.help) wrap.append(h('div', { class: 'st-help' }, p.help));
  };
  draw();
  return wrap;
}

function cleanParams(params) {
  const out = {};
  for (const [k, v] of Object.entries(params)) {
    if (v === '' || v == null || (typeof v === 'number' && Number.isNaN(v)) || (Array.isArray(v) && !v.length)) continue;
    out[k] = v;
  }
  return out;
}

function generalTab(el, m) {
  const params = JSON.parse(JSON.stringify(S.ui.params || {}));
  const sys = h('textarea', { class: 'st-textarea', rows: 4, placeholder: 'Enter system prompt here' }, S.ui.system || '');
  const adv = h('div');
  let showAdv = Object.keys(params).length > 0;
  const advBtn = h('button', { type: 'button', class: 'pill-btn' });
  const drawAdv = () => {
    advBtn.textContent = showAdv ? 'Hide' : 'Show';
    adv.innerHTML = '';
    if (!showAdv) return;
    adv.append(h('div', { class: 'st-help', style: 'margin:2px 0 6px' },
      'Applied to every chat. Anthropic connections use only Reasoning Effort, Stop Sequence and Max Tokens: current Claude models do not accept sampling parameters.'),
    ...PARAMS.map((p) => paramRow(p, params)));
  };
  advBtn.onclick = () => { showAdv = !showAdv; drawAdv(); };
  drawAdv();
  const perm = selectEl('ask', PERM_MODES.map(([v, label]) => [v, label]), () => {});
  perm.disabled = true; // until the real value is known, so that Save can't replace it
  api('/api/settings').then((s) => { perm.value = s.permission_mode; perm.disabled = false; }, (e) => toast(e.message, true));

  el.append(
    section('WebUI Settings',
      row('Theme', selectEl(S.ui.theme, [['dark', '🌑 Dark'], ['oled', '🌃 OLED Dark'], ['light', '☀️ Light'], ['system', '⚙️ System']], (v) => saveUi({ theme: v }))),
      row('Notifications', toggle(!!S.ui.notifications, async (on) => {
        if (on && 'Notification' in window && Notification.permission !== 'granted') {
          if ((await Notification.requestPermission()) !== 'granted') toast('This browser is blocking notifications for this page', true);
        }
        return saveUi({ notifications: on });
      }), 'Notify me when a reply finishes while this tab is in the background.'),
      row('Sound of sessions', toggle(S.ui.session_sound !== false, (on) => wkMute(!on)), 'When several sessions work side by side: a soft sound when one is done, failed or waits for you.')),
    hr(),
    section('System Prompt', sys,
      h('div', { class: 'st-help' }, 'Added to every chat. In Code it is appended to Noesys\'s own instructions.')),
    hr(),
    h('div', { class: 'st-row' }, h('div', { class: 'st-title', style: 'margin:0' }, 'Advanced Parameters'), advBtn),
    adv,
    hr(),
    section('Agent', row('Default approvals', perm, 'For new Agent chats. Each chat can change it with the shield button under the message box.')),
    saveBar(async () => {
      const ok = await saveUi({ system: sys.value, params: cleanParams(params) });
      if (!ok) return;
      try {
        if (!perm.disabled && perm.value !== S.info.permission_mode) {
          await api('/api/settings', { method: 'PUT', body: { permission_mode: perm.value } });
          S.info = await api('/api/info');
          S.draft.permission_mode = S.info.permission_mode;
          renderHeader();
        }
      } catch (e) { toast(e.message, true); return; }
      m.close();
      toast('Settings saved successfully!');
    }));
}

function interfaceTab(el, m) {
  const sw = (k, label, help) => row(label, toggle(!!S.ui[k], async (on) => { const ok = await saveUi({ [k]: on }); rerenderAll(); return ok; }), help);
  el.append(
    section('UI',
      sw('chat_bubble', 'Chat Bubble UI'),
      sw('widescreen', 'Widescreen Mode'),
      row('Chat direction', selectEl(S.ui.direction, [['ltr', 'LTR'], ['rtl', 'RTL']], (v) => saveUi({ direction: v }))),
      row('UI Scale', selectEl(S.ui.ui_scale, [['0.85', '85%'], ['0.9', '90%'], ['1', '100%'], ['1.1', '110%'], ['1.25', '125%']], (v) => saveUi({ ui_scale: +v }))),
      sw('show_name', 'Display the username instead of "You" in the Chat', 'Shown when Chat Bubble UI is off.'),
      sw('suggestions', 'Show prompt suggestions'),
      sw('show_usage', 'Show token usage')),
    hr(),
    section('Chat',
      sw('title_generation', 'Title Auto-Generation', 'Uses the task model to name new chats.'),
      sw('expand_details', 'Expand details by default', 'Thinking and tool calls start open.'),
      sw('autoscroll', 'Auto-scroll while streaming'),
      row('Enter Key Behavior', selectEl(S.ui.ctrl_enter ? 'ctrl' : 'enter', [['enter', 'Enter to Send'], ['ctrl', 'Ctrl+Enter to Send']], (v) => saveUi({ ctrl_enter: v === 'ctrl' }).then(updateHint)))),
    saveBar(() => { m.close(); toast('Settings saved successfully!'); }));
}

// --- connections

async function setEnabled(name, on) {
  try { await api(`/api/connections/${encodeURIComponent(name)}/enabled`, { method: 'POST', body: { enabled: on } }); }
  catch (e) { toast(e.message, true); }
}

async function connectionsTab(el) {
  let conns;
  try { conns = await api('/api/connections'); } catch (e) { el.replaceChildren(h('div', { class: 'error-box' }, e.message)); return; }
  el.innerHTML = '';
  const reload = async () => { await refreshModels(); connectionsTab(el); };
  const group = (kind, title, blurb) => {
    const list = conns.filter((c) => c.kind === kind);
    const rows = list.map((c) => h('div', { class: 'conn-row' + (c.enabled ? '' : ' off') },
      h('span', { class: 'conn-name', title: 'Use as ' + c.name + '/<model>' }, c.name),
      h('div', { class: 'conn-url', title: c.base_url }, c.base_url),
      h('span', { class: 'badge ' + (c.key_set ? 'ok' : 'no'), title: c.key_env && !c.key_set ? `Set ${c.key_env} or add a key` : '' }, c.key_set ? 'key set' : 'no key'),
      toggle(c.enabled, async (on) => { await setEnabled(c.name, on); reload(); }),
      h('button', { class: 'icon-btn sm', title: 'Configure', 'aria-label': `Configure ${c.name}`, html: ICON.gear, onclick: () => editConnection(c, kind, reload) })));
    const add = () => editConnection(null, kind, reload, conns.map((c) => c.name));
    return section(null,
      h('div', { class: 'st-row' }, h('div', { class: 'st-title', style: 'margin:0' }, title),
        list.length ? toggle(list.some((c) => c.enabled), async (on) => { for (const c of list) if (c.enabled !== on) await setEnabled(c.name, on); reload(); }) : null),
      h('div', { class: 'st-help', style: 'margin-bottom:6px' }, blurb),
      h('div', { class: 'st-row' }, h('div', { class: 'st-label' }, `Manage ${title} Connections`),
        h('button', { class: 'icon-btn sm', title: 'Add Connection', 'aria-label': 'Add Connection', html: ICON.plus, onclick: add })),
      h('div', { class: 'conn-list' }, rows.length ? rows : h('div', { class: 'st-help' }, 'No connections.')));
  };
  el.append(
    group('openai', 'OpenAI API', 'Any OpenAI-compatible server: OpenAI, OpenRouter, Groq, Ollama, llama.cpp, LM Studio, vLLM…'),
    hr(),
    group('anthropic', 'Anthropic API', 'Claude models through the Anthropic Messages API, with thinking and streamed tool calls.'),
    hr(),
    h('div', { class: 'st-help' }, 'Pick a model as connection/model, e.g. ', h('code', {}, 'openrouter/meta-llama/llama-3.3-70b-instruct'),
      '. Connections from config.toml can be turned off or edited here; your changes are saved in ~/.noesys/webui.toml.'));
}

const PRESETS = {
  openai: { OpenAI: 'https://api.openai.com/v1', OpenRouter: 'https://openrouter.ai/api/v1', Groq: 'https://api.groq.com/openai/v1',
    Ollama: 'http://127.0.0.1:11434/v1', 'llama.cpp': 'http://127.0.0.1:18881/v1', 'LM Studio': 'http://127.0.0.1:1234/v1' },
  anthropic: { Anthropic: 'https://api.anthropic.com' },
};

/// `taken`: names a new connection can't have, since saving replaces that one.
function editConnection(c, kind, done, taken = []) {
  const models = c ? [...(c.models || [])] : [];
  const url = h('input', { class: 'st-input', value: c ? c.base_url : '', placeholder: 'API Base URL' });
  const key = h('input', { class: 'st-input', type: 'password', autocomplete: 'off',
    placeholder: c && c.key_set ? '•••••••• (unchanged)' : 'API Key (optional for local servers)' });
  const eye = h('button', { type: 'button', class: 'icon-btn sm', title: 'Show key', html: ICON.eye, onclick: () => { key.type = key.type === 'password' ? 'text' : 'password'; } });
  const name = h('input', { class: 'st-input', value: c ? c.name : '', placeholder: 'e.g. groq', disabled: !!c });
  const type = selectEl(c ? c.kind : kind, [['openai', 'OpenAI-compatible'], ['anthropic', 'Anthropic']], () => {});
  const status = h('div', { class: 'st-help' });
  const chips = h('div', { class: 'chips' });
  const drawChips = () => {
    chips.innerHTML = '';
    if (!models.length) chips.append(h('div', { class: 'st-help' }, 'Leave empty to use every model the server lists.'));
    models.forEach((mid, i) => chips.append(h('span', { class: 'chip-x' }, mid,
      h('button', { type: 'button', 'aria-label': 'Remove ' + mid, html: ICON.minus, onclick: () => { models.splice(i, 1); drawChips(); } }))));
  };
  drawChips();
  const addModel = h('input', { class: 'st-input', placeholder: 'Add a model ID' });
  const add = () => { const v = addModel.value.trim(); if (v && !models.includes(v)) models.push(v); addModel.value = ''; drawChips(); };
  addModel.onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } };
  const verify = async () => {
    status.textContent = 'Checking…';
    status.style.color = '';
    try {
      const r = await api('/api/connections-verify', { method: 'POST', body: { name: c ? c.name : null, kind: type.value, base_url: url.value, api_key: key.value || null } });
      status.textContent = r.ok ? `Server connection verified · ${r.models.length} models` : 'Connection failed: ' + r.error;
      status.style.color = r.ok ? 'var(--ok)' : 'var(--danger)';
    } catch (e) { status.textContent = e.message; status.style.color = 'var(--danger)'; }
  };
  let suggested = ''; // the name a preset filled in: the next preset replaces it
  const preset = selectEl('', [['', 'Choose a preset…'], ...Object.keys(PRESETS.openai).concat(Object.keys(PRESETS.anthropic)).map((k) => [k, k])], (v) => {
    const isAnt = v in PRESETS.anthropic;
    url.value = isAnt ? PRESETS.anthropic[v] : PRESETS.openai[v] || url.value;
    type.value = isAnt ? 'anthropic' : 'openai';
    if (name.value === suggested) name.value = suggested = v.toLowerCase().replace(/[^a-z0-9]+/g, '');
  });
  const save = async () => {
    const n = name.value.trim();
    if (!n) { toast('Give the connection a name', true); return; }
    if (taken.includes(n)) { toast(`There is already a connection named ${n}: choose another name, or change that one with its gear button`, true); return; }
    add(); // a model ID that was typed but not added with +
    try {
      await api('/api/connections/' + encodeURIComponent(n), { method: 'PUT', body: { kind: type.value, base_url: url.value.trim(), api_key: key.value || null, models } });
      sub.close();
      toast(c ? 'Connection updated' : 'Connection added');
      done();
    } catch (e) { toast(e.message, true); }
  };
  const del = async () => {
    if (!(await confirm2('Delete connection?', `Remove "${c.name}"? If it is also defined in config.toml, it goes back to those settings.`, 'Delete'))) return;
    try { await api('/api/connections/' + encodeURIComponent(c.name), { method: 'DELETE' }); sub.close(); done(); } catch (e) { toast(e.message, true); }
  };
  const field = (label, ...kids) => h('div', { class: 'field' }, h('label', {}, label), ...kids);
  const sub = modal(c ? 'Edit Connection' : 'Add Connection', h('div', {},
    c ? null : field('Preset', preset),
    field('URL', h('div', { class: 'input-row' }, url, h('button', { type: 'button', class: 'icon-btn sm', title: 'Verify Connection', 'aria-label': 'Verify Connection', html: ICON.refresh, onclick: verify })), status),
    field('Key', h('div', { class: 'input-row' }, key, eye), h('div', { class: 'help' }, 'Stored in plain text in ~/.noesys/webui.toml. On a shared computer use api_key_env in config.toml instead.')),
    h('div', { class: 'row-2' }, field('Name', name, h('div', { class: 'help' }, 'Prefix for its models: name/model')), field('Type', type)),
    field('Model IDs', chips, h('div', { class: 'input-row', style: 'margin-top:6px' }, addModel, h('button', { type: 'button', class: 'icon-btn sm', title: 'Add', 'aria-label': 'Add model ID', html: ICON.plus, onclick: add }))),
    h('div', { class: 'st-save', style: 'justify-content:space-between' },
      c && c.edited_in_ui ? h('button', { class: 'btn danger', onclick: del }, 'Delete') : h('span'),
      h('button', { class: 'btn-pill', onclick: save }, 'Save'))), { small: true });
}

// --- models

async function modelsTab(el, m) {
  let s;
  try { s = await api('/api/settings'); } catch (e) { el.append(h('div', { class: 'error-box' }, e.message)); return; }
  const was = { model: s.model, fast_model: s.fast_model };
  const def = h('input', { class: 'st-input', value: s.model, list: 'model-options' });
  const fast = h('input', { class: 'st-input', value: s.fast_model, list: 'model-options' });
  const hidden = new Set(S.ui.hidden_models || []);
  const q = h('input', { class: 'st-input', type: 'search', placeholder: 'Search Models' });
  const list = h('div', { class: 'model-list' });
  /// The model's context size; empty means the normal one.
  const contextInput = (x) => {
    const target = x.kind === 'alias' ? (x.label || '').split(' → ')[1] : '';
    const text = (n) => (n ? (n % 1000 ? String(n) : n / 1000 + 'k') : '');
    const input = h('input', { class: 'st-input ctx', value: text(s.context_windows[x.id]), placeholder: text(s.context_windows[target] || s.context_window),
      title: 'Context size in tokens, such as 8192 or 32k', 'aria-label': 'Context size of ' + x.id, spellcheck: 'false', autocomplete: 'off' });
    input.onchange = async () => {
      const n = parseTokens(input.value);
      try {
        if (Number.isNaN(n)) throw new Error('Write the context size as a number of tokens, such as 8192 or 32k');
        s = await api('/api/settings', { method: 'PUT', body: { context_windows: { [x.id]: n } } });
      } catch (e) { toast(e.message, true); }
      input.value = text(s.context_windows[x.id]);
    };
    return input;
  };
  const draw = () => {
    list.innerHTML = '';
    const needle = q.value.trim().toLowerCase();
    const shown = S.models.filter((x) => x.kind !== 'climb').filter((x) => !needle || x.id.toLowerCase().includes(needle) || (x.label || '').toLowerCase().includes(needle));
    for (const x of shown) list.append(h('div', { class: 'model-row' + (hidden.has(x.id) ? ' off' : '') },
      avatarEl(x.provider || x.id, 'sm'),
      h('div', { class: 'grow' }, h('div', { class: 'mid' }, x.id), x.kind === 'alias' ? h('div', { class: 'st-help' }, x.label) : null),
      h('span', { class: 'badge' }, x.kind === 'alias' ? 'alias' : x.provider),
      contextInput(x),
      toggle(!hidden.has(x.id), async (on) => {
        if (on) hidden.delete(x.id); else hidden.add(x.id);
        await saveUi({ hidden_models: [...hidden] });
        fillModelOptions();
        draw();
      })));
    if (!shown.length) list.append(h('div', { class: 'st-help' }, 'No models found. Add or turn on a connection.'));
  };
  q.oninput = draw;
  draw();

  // Climb is saved at once, like the context sizes.
  const ladder = h('div', { class: 'model-list' });
  const saveLadder = async (body) => {
    try {
      s = await api('/api/settings', { method: 'PUT', body });
      // Asking every connection for its models takes a while: don't wait for it.
      const now = s;
      api('/api/models').then((models) => { if (s === now) { S.models = models; fillModelOptions(); } }).catch(() => {});
    } catch (e) { toast(e.message, true); }
    drawLadder();
  };
  const priceInput = (r, key, label) => {
    const own = r.price, known = r.known;
    const input = h('input', { class: 'st-input price', value: own ? own[key] : '', placeholder: known ? String(known[key]) : label, title: `Dollars per million ${label} tokens`,
      'aria-label': `${label} price of ${r.model}`, spellcheck: 'false', autocomplete: 'off', inputmode: 'decimal' });
    input.defaultValue = input.value;
    input.onchange = () => {
      const text = input.value.trim().replace(/^\$/, '').replace(',', '.');
      if (!text) { saveLadder({ prices: { [r.model]: null } }); return; }
      const n = Number(text);
      if (!(n >= 0)) { toast('Write the price as a number of dollars, such as 0.5', true); drawLadder(); return; }
      const base = own || known || { input: n, output: n };
      saveLadder({ prices: { [r.model]: { input: base.input, output: base.output, ...(own && own.cached != null ? { cached: own.cached } : {}), [key]: n } } });
    };
    return input;
  };
  const add = h('input', { class: 'st-input', list: 'model-options', placeholder: 'Add a model, such as ' + (s.fast_model || 'provider/model'), spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Add a model to Climb' });
  const drawLadder = () => {
    // Saving one price redraws the list, maybe while the next one is being typed.
    const at = ladder.contains(document.activeElement) ? document.activeElement : null;
    const label = at && at.getAttribute('aria-label');
    const typed = at && at.matches('input') && at.value !== at.defaultValue ? at.value : null;
    if (at) at.onchange = null;
    ladder.innerHTML = '';
    const names = s.climb.map((r) => r.model);
    const move = (i, to) => { const l = [...names]; l.splice(to, 0, l.splice(i, 1)[0]); saveLadder({ climb: l }); };
    s.climb.forEach((r, i) => ladder.append(h('div', { class: 'model-row climb-row' + (r.usable ? '' : ' off') },
      h('span', { class: 'cl-n' }, String(i + 1)),
      h('div', { class: 'grow' }, h('div', { class: 'mid', title: r.model }, r.model), r.usable ? null : h('div', { class: 'st-help' }, 'Not available, so it is skipped')),
      priceInput(r, 'input', 'input'), priceInput(r, 'output', 'output'),
      h('button', { class: 'icon-btn sm', type: 'button', title: 'Move up', disabled: i === 0, html: ICON.up, onclick: () => move(i, i - 1) }),
      h('button', { class: 'icon-btn sm', type: 'button', title: 'Remove', html: ICON.x, onclick: () => saveLadder({ climb: names.filter((_, k) => k !== i) }) }))));
    if (s.climb.length === 1) ladder.append(h('div', { class: 'st-help' }, 'Add a stronger model to turn Climb on.'));
    const next = label && [...ladder.querySelectorAll('[aria-label]')].find((e) => e.getAttribute('aria-label') === label);
    if (next) next.focus();
    // Typed again as the user would, so that leaving the field saves it.
    if (next && typed != null) { next.select(); document.execCommand('insertText', false, typed); }
  };
  drawLadder();
  const addModel = () => { const m = add.value.trim(); if (m) { add.value = ''; saveLadder({ climb: [...s.climb.map((r) => r.model), m] }); } };
  add.onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); addModel(); } };

  el.append(
    section('Climb',
      h('div', { class: 'st-help', style: 'margin-bottom:6px' }, 'List models from cheap to strong, then choose Climb in the model selector. Every message starts with the first one. When its code changes fail the tests, Noesys undoes them and the next model tries. The two numbers are dollars per million input and output tokens.'),
      ladder,
      h('div', { class: 'climb-add' }, add, h('button', { class: 'btn', type: 'button', onclick: addModel }, 'Add'))),
    hr(),
    section('Default Models',
      h('div', { class: 'field' }, h('label', {}, 'Default Model'), def, h('div', { class: 'help' }, 'Used for new chats.')),
      h('div', { class: 'field' }, h('label', {}, 'Task Model'), fast, h('div', { class: 'help' }, 'Used for chat titles, summarising long conversations, and agents without a model of their own (see Agents in the panel on the right). A fast, cheap model works well.'))),
    hr(),
    section('Models', h('div', { class: 'st-help', style: 'margin-bottom:6px' }, 'Turn a model off to hide it from the model selector. The number is its context size in tokens: Noesys summarises a long conversation before it gets there. Set it for models with a small context, such as local ones (8192, 32k).'), q, list),
    saveBar(async () => {
      // Only what was edited: the rest may have been changed elsewhere since, and writing an
      // unchanged task model would pin it, so that it no longer follows the default one.
      const body = {};
      if (def.value.trim() !== was.model) body.model = def.value.trim();
      if (fast.value.trim() !== was.fast_model) body.fast_model = fast.value.trim();
      try {
        if (Object.keys(body).length) await api('/api/settings', { method: 'PUT', body });
        const before = S.info.default_model;
        S.info = await api('/api/info');
        if (S.info.default_model !== before) useDefaultModel();
        rerenderAll();
        m.close();
        toast('Settings saved successfully!');
      } catch (e) { toast(e.message, true); }
    }));
}

/// "8192", "32k", "1M" -> tokens; null when empty, NaN when it isn't a size.
function parseTokens(text) {
  // "1,5m" is one and a half million, "32,000" thirty-two thousand.
  const plain = text.trim().replace(/^(\d+),(\d{1,2})(\s*[km])$/i, '$1.$2$3');
  const m = /^([\d.]+)([km]?)$/i.exec(plain.replace(/[\s,_]/g, ''));
  if (!text.trim()) return null;
  return m ? Math.round(Number(m[1]) * { '': 1, k: 1e3, m: 1e6 }[m[2].toLowerCase()]) : NaN;
}

// --- images

async function imagesTab(el, m) {
  const cur = { ...UI_DEFAULTS.images, ...(S.ui.images || {}) };
  let conns = [];
  try { conns = (await api('/api/connections')).filter((c) => c.kind === 'openai'); } catch (e) { toast(e.message, true); }
  let enabled = !!cur.enabled;
  const conn = selectEl(cur.connection, [['', 'Choose a connection…'], ...conns.map((c) => [c.name, `${c.name} · ${c.base_url}${c.enabled ? '' : ' (off)'}`])], () => {});
  const model = h('input', { class: 'st-input', value: cur.model, placeholder: 'e.g. gpt-image-1', list: 'image-models' });
  const models = h('datalist', { id: 'image-models' }, ['gpt-image-1', 'gpt-image-1-mini', 'dall-e-3', 'dall-e-2'].map((x) => h('option', { value: x })));
  const size = h('input', { class: 'st-input', value: cur.size, placeholder: '1024x1024 or auto', list: 'image-sizes' });
  const sizes = h('datalist', { id: 'image-sizes' }, ['auto', '1024x1024', '1536x1024', '1024x1536', '1792x1024', '1024x1792', '512x512', '256x256'].map((x) => h('option', { value: x })));
  const quality = selectEl(cur.quality, [['', 'Default'], ['low', 'Low'], ['medium', 'Medium'], ['high', 'High'], ['standard', 'Standard (DALL·E 3)'], ['hd', 'HD (DALL·E 3)']], () => {});
  const field = (label, ctl, help) => h('div', { class: 'field' }, h('label', {}, label), ctl, help ? h('div', { class: 'help' }, help) : null);
  el.append(models, sizes,
    section('Image Generation',
      row('Image Generation', toggle(enabled, (on) => { enabled = on; }),
        'Adds an Image button to the message box. In Code the agent also gets a GenerateImage tool, which asks before saving files.'),
      h('div', { class: 'st-help', style: 'margin:4px 0 10px' },
        'Uses an OpenAI-compatible /images/generations endpoint: OpenAI (gpt-image, DALL·E), Azure OpenAI, LocalAI, or a local Stable Diffusion server behind an OpenAI-compatible API. Claude models read images but do not generate them.'),
      field('Connection', conn, conns.length ? null : 'Add an OpenAI-compatible connection under Connections first.'),
      h('div', { class: 'row-2' }, field('Model', model), field('Image Size', size)),
      field('Quality', quality)),
    hr(),
    section('Image Input',
      h('div', { class: 'st-help' }, 'Attach, paste or drop images into the message box for models that can see them (Claude, GPT-4o and later, Gemini, Llama 3.2 Vision, Qwen-VL…). Images larger than 2048 px are scaled down. Models without vision return an error.')),
    saveBar(async () => {
      const images = { enabled, connection: conn.value, model: model.value.trim(), size: size.value.trim(), quality: quality.value };
      if (images.enabled && (!images.connection || !images.model)) { toast('Choose a connection and a model to turn on image generation', true); return; }
      if (await saveUi({ images })) { m.close(); toast('Settings saved successfully!'); }
    }));
}

// --- web search

async function webSearchTab(el, m) {
  let s;
  try { s = await api('/api/web-search'); } catch (e) { el.append(h('div', { class: 'error-box' }, e.message)); return; }
  let enabled = s.enabled, checking = 0;
  const field = (label, ctl, help) => h('div', { class: 'field' }, h('label', {}, label), ctl, help ? h('div', { class: 'help' }, help) : null);
  const status = h('div', { class: 'st-help', id: 'ws-status', role: 'status' });
  const say = (text, color) => { checking++; status.textContent = text; status.style.color = color || ''; };
  /// The fields of each service; they keep what was typed when another one is chosen.
  const forms = {};
  for (const [id, x] of Object.entries(s.services)) {
    const input = (name, value, placeholder) => h('input', { class: 'st-input', 'data-f': name, value: value || '', placeholder, spellcheck: 'false', autocomplete: 'off', oninput: () => say('') });
    if (!x.needs_key) {
      const url = input('url', x.base_url, 'http://127.0.0.1:8888');
      forms[id] = { values: () => ({ base_url: url.value }), el: field('Server URL', url, 'Your own SearXNG server. Its settings.yml must list json under search: formats.') };
      continue;
    }
    const key = input('key', '', x.key_saved ? '•••••••• (unchanged)' : x.key_set ? 'Set outside this page' : 'API key');
    key.type = 'password';
    const env = input('env', x.key_env, 'e.g. SEARCH_API_KEY');
    const remove = x.key_saved ? h('button', { type: 'button', class: 'btn', onclick: async () => {
      try { await api('/api/web-search', { method: 'PUT', body: { provider: id, remove_key: true } }); } catch (e) { toast(e.message, true); return; }
      toast('Key removed');
      el.replaceChildren();
      webSearchTab(el, m);
    } }, 'Remove') : null;
    forms[id] = { values: () => ({ api_key: key.value || null, api_key_env: env.value }), el: h('div', {},
      field('Key', h('div', { class: 'input-row' }, key, remove), 'Stored in plain text in ~/.noesys/webui.toml.'),
      field('Or an environment variable', env, 'Used when no key is saved here. Noesys reads it when it starts.')) };
  }
  const chosen = h('div');
  const pick = (id) => { chosen.replaceChildren(forms[id].el); say(''); };
  const service = selectEl(s.provider, Object.entries(s.services).map(([id, x]) => [id, x.label]), pick);
  const results = h('input', { type: 'number', class: 'st-input', min: 1, max: s.max_results, step: 1, value: s.results, oninput: () => say('') });
  pick(s.provider);
  if (s.enabled && s.missing) say(s.missing, 'var(--danger)');
  const values = () => {
    const n = Number(results.value);
    if (!Number.isInteger(n) || n < 1 || n > s.max_results) throw new Error(`Write a number of results from 1 to ${s.max_results}`);
    return { provider: service.value, results: n, ...forms[service.value].values() };
  };
  const test = async () => {
    say('Searching…');
    const mine = checking;
    let r;
    try { r = await api('/api/web-search/test', { method: 'POST', body: values() }); } catch (e) { r = { error: e.message }; }
    if (mine !== checking) return; // something was changed since
    if (!r.ok) say(r.error, 'var(--danger)');
    else if (!r.results.length) say('It answered, but found nothing.' + (r.note ? ' ' + r.note : ''), 'var(--danger)');
    else say(`It works: ${plural(r.results.length, 'result')} in ${(r.ms / 1000).toFixed(1)} s`, 'var(--ok)');
  };
  el.append(
    section('Web Search',
      row('Web Search', toggle(enabled, (on) => { enabled = on; }), 'In Code the agent gets a WebSearch tool. It asks before each search, because the query goes to the service you choose.'),
      field('Service', service),
      chosen,
      field('Results per search', results),
      h('div', { class: 'st-row' }, status, h('button', { type: 'button', class: 'btn', title: 'Makes one real search', onclick: test }, 'Test'))),
    saveBar(async () => {
      try { await api('/api/web-search', { method: 'PUT', body: { enabled, ...values() } }); } catch (e) { toast(e.message, true); return; }
      m.close();
      toast('Settings saved successfully!');
    }));
}

// --- chats

const plural = (n, w) => `${n} ${w}${n === 1 ? '' : 's'}`;

async function exportAllChats() {
  try {
    const data = await api('/api/chats-export');
    saveAs(new Blob([JSON.stringify(data, null, 1)], { type: 'application/json' }), `noesys-chats-${new Date().toISOString().slice(0, 10)}.json`);
  } catch (e) { toast(e.message, true); }
}

async function bulkChats(action) {
  try {
    const r = await api('/api/chats-bulk', { method: 'POST', body: { action } });
    if (action !== 'unarchive_all') { forgetLast(); if (S.chat) newChat(); }
    await loadChats();
    return r.count;
  } catch (e) { toast(e.message, true); return null; }
}

function chatsTab(el, m) {
  el.innerHTML = '';
  const file = h('input', { type: 'file', accept: '.json,application/json', hidden: true });
  file.onchange = async () => {
    const f = file.files[0];
    file.value = '';
    if (!f) return;
    try {
      const data = JSON.parse(await f.text());
      const r = await api('/api/chats-import', { method: 'POST', body: data });
      toast(`Imported ${r.imported} chat${r.imported === 1 ? '' : 's'}${r.skipped ? ` (${r.skipped} skipped)` : ''}`);
      loadChats();
    } catch (e) { toast('Import failed: ' + e.message, true); }
  };
  const action = (icon, label, fn) => h('button', { class: 'st-action', html: ICON[icon] + `<span>${esc(label)}</span>`, onclick: fn });
  const confirmed = (icon, label, ask, fn) => {
    const b = action(icon, label, () => {
      b.replaceWith(h('div', { class: 'st-action confirm' },
        h('span', { html: ICON[icon] }), h('span', {}, ask), h('span', { class: 'spacer' }),
        h('button', { class: 'icon-btn sm', title: 'Confirm', 'aria-label': 'Confirm', html: ICON.check, onclick: async () => { await fn(); chatsTab(el, m); } }),
        h('button', { class: 'icon-btn sm', title: 'Cancel', 'aria-label': 'Cancel', html: ICON.x, onclick: () => chatsTab(el, m) })));
    });
    return b;
  };
  el.append(file,
    section(null,
      action('upload', 'Import Chats', () => file.click()),
      action('down', 'Export Chats', exportAllChats)),
    hr(),
    section(null,
      action('archive', 'Archived Chats', () => openArchived(m)),
      confirmed('archive', 'Archive All Chats', 'Are you sure?', async () => { const n = await bulkChats('archive_all'); if (n != null) toast(`Archived ${plural(n, 'chat')}`); }),
      confirmed('trash', 'Delete All Chats', 'Are you sure? This cannot be undone.', async () => { const n = await bulkChats('delete_all'); if (n != null) toast(`Deleted ${plural(n, 'chat')}`); })),
    h('div', { class: 'st-help', style: 'margin-top:10px' }, 'Exports are a single JSON file that Import Chats reads back, including tool calls and attached images. Generated images are not part of this export; for everything, use Settings → Account → Backup. Chats are stored in ~/.noesys/webui/chats.'));
}

/// `under`: the dialog it was opened from, which a picked chat closes too.
async function openArchived(under) {
  const q = h('input', { class: 'st-input', type: 'search', placeholder: 'Search Chats' });
  const list = h('div', { class: 'arch-list' });
  let req = 0;
  const draw = async () => {
    const mine = ++req, needle = q.value.trim();
    let chats = [];
    try { chats = await api('/api/chats?archived=true' + (needle ? '&q=' + encodeURIComponent(needle) : '')); } catch (e) { toast(e.message, true); }
    if (mine !== req) return;
    list.innerHTML = '';
    if (!chats.length) { list.append(h('div', { class: 'st-help', style: 'padding:18px 0;text-align:center' }, needle ? 'No archived chats match.' : 'You have no archived conversations.')); return; }
    list.append(h('div', { class: 'arch-row head' }, h('span', { class: 'grow' }, 'Name'), h('span', { class: 'date' }, 'Created At'), h('span', { style: 'width:68px' })));
    for (const c of chats) list.append(h('div', { class: 'arch-row' },
      h('a', { class: 'grow', href: '#/c/' + c.id, onclick: () => { m.close(); if (under) under.close(); } }, c.title),
      h('span', { class: 'date' }, new Date(c.created).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })),
      h('span', { class: 'arch-btns' },
        h('button', { class: 'icon-btn sm', title: 'Unarchive Chat', 'aria-label': 'Unarchive Chat', html: ICON.unarchive, onclick: async () => { await patchChat(c.id, { archived: false }); draw(); } }),
        h('button', { class: 'icon-btn sm', title: 'Delete Chat', 'aria-label': 'Delete Chat', html: ICON.trash, onclick: async () => { await deleteChat(c); draw(); } }))));
  };
  let timer;
  q.oninput = () => { clearTimeout(timer); timer = setTimeout(draw, 200); };
  const m = modal('Archived Chats', h('div', {}, q, list,
    h('div', { class: 'st-save', style: 'justify-content:flex-end;gap:8px' },
      h('button', { class: 'btn', onclick: async () => { const n = await bulkChats('unarchive_all'); if (n != null) { toast(`Unarchived ${plural(n, 'chat')}`); draw(); } } }, 'Unarchive All Archived Chats'))));
  draw();
}

// --- account & about

function accountTab(el, m) {
  const name = h('input', { class: 'st-input', value: S.ui.name || 'User', maxlength: '40' });
  let avatar = S.ui.avatar || '';
  const pic = h('div', { class: 'acct-pic' });
  const drawPic = () => { pic.innerHTML = ''; pic.append(userAvatar('lg', name.value || 'User', avatar)); removeBtn.hidden = !avatar; };
  const removeBtn = h('button', { class: 'btn', onclick: () => { avatar = ''; drawPic(); } }, 'Remove');
  name.oninput = drawPic;
  const withKeys = h('input', { type: 'checkbox' });
  const restoreFile = h('input', { type: 'file', accept: '.zip,application/zip', hidden: true });
  restoreFile.onchange = async () => {
    const f = restoreFile.files[0];
    restoreFile.value = '';
    if (f && (await restoreBackup(f))) setTimeout(() => location.reload(), 900);
  };
  const backupBtn = h('button', { class: 'btn primary', onclick: (e) => downloadBackup(withKeys.checked, e.currentTarget) }, h('span', { html: ICON.down }), 'Download backup');
  const endpoint = `${location.origin}/v1`;
  el.append(
    section('Your Profile',
      h('div', { class: 'acct' }, pic, h('div', { class: 'grow' },
        h('div', { class: 'field', style: 'margin:0 0 8px' }, h('label', {}, 'Name'), name),
        h('div', { style: 'display:flex;gap:8px' },
          h('button', { class: 'btn', onclick: async () => { const p = await pickPhoto(); if (p) { avatar = p; drawPic(); } } }, 'Change photo'), removeBtn))),
      h('div', { class: 'st-help', style: 'margin-top:8px' }, 'A local profile: no account or password, and nothing leaves this computer. Change your name whenever you like.')),
    hr(),
    section('Backup',
      h('div', { class: 'st-help', style: 'margin-bottom:10px' }, 'One .zip file with everything of yours: chats with their images, generated images, projects, the schedule, profile and settings, memory, skills, MCP servers, connections and spending. Use it to keep a copy or to move Noesys to another computer.'),
      h('label', { class: 'check-row' }, withKeys, h('span', {}, 'Include API keys and tokens')),
      h('div', { class: 'st-help', style: 'margin:2px 0 0 24px' }, 'Only for a file you keep safe. Without them, a restore keeps the keys already on that computer.'),
      h('div', { style: 'display:flex;gap:8px;margin-top:10px;flex-wrap:wrap' }, backupBtn,
        h('button', { class: 'btn', onclick: () => restoreFile.click() }, h('span', { html: ICON.upload }), 'Restore from backup'), restoreFile)),
    hr(),
    section('API Access',
      row('OpenAI-compatible endpoint', h('div', { class: 'input-row' }, h('code', { class: 'st-code' }, endpoint),
        h('button', { class: 'icon-btn sm', title: 'Copy', 'aria-label': 'Copy endpoint', html: ICON.copy, onclick: (e) => copyText(endpoint, e.currentTarget) }))),
      row('Authentication', h('span', { class: 'muted small' }, S.info && S.info.auth_required ? 'API key required (serve.api_key)' : 'No key: only this computer can connect'),
        'Other apps, including Open WebUI, can use Noesys as one OpenAI connection with the same routing.'),
      S.token ? row('Signed in with an API key', h('button', { class: 'btn', onclick: () => { localStorage.removeItem('noesys.token'); location.reload(); } }, 'Sign out')) : null),
    saveBar(async () => {
      if (await saveUi({ name: name.value.trim() || 'User', avatar, profile_done: true })) { renderUserButton(); renderThread(); m.close(); toast('Settings saved successfully!'); }
    }));
  drawPic();
}

function aboutTab(el) {
  const v = S.info ? 'v' + S.info.version : '';
  const kv = (k, val) => h('div', { class: 'st-row' }, h('div', { class: 'st-label' }, k), h('code', { class: 'st-code' }, val));
  el.append(
    h('div', { class: 'about-head' }, h('img', { src: '/assets/icon.png', alt: '' }),
      h('div', {}, h('div', { class: 'about-name' }, 'Noesys'), h('div', { class: 'st-help' }, `Version ${v}`))),
    h('p', { class: 'muted', style: 'font-size:13.5px' }, 'A coding agent and chat interface that routes to any model provider. Everything runs on this computer.'),
    hr(),
    section('Files',
      kv('Configuration', '~/.noesys/config.toml'),
      kv('Settings from this UI', '~/.noesys/webui.toml · ~/.noesys/webui/settings.json'),
      kv('Chats', '~/.noesys/webui/chats'),
      kv('Default folder', S.info ? S.info.cwd : '')),
    hr(),
    section('Keyboard shortcuts',
      kv('Send', S.ui.ctrl_enter ? 'Ctrl+Enter' : 'Enter'),
      kv('New line', S.ui.ctrl_enter ? 'Enter' : 'Shift+Enter'),
      kv('New chat', window.__NOESYS_DESKTOP__ ? 'Ctrl+N' : 'Ctrl+N or Ctrl+Shift+O (browsers keep Ctrl+N)'),
      kv('Search chats', 'Ctrl+K'),
      kv('Projects', 'Ctrl+Shift+P'),
      kv('Toggle sidebar', 'Ctrl+Shift+S'),
      kv('Toggle side panel', 'Ctrl+Shift+E'),
      kv('Terminal: open and close, one more', 'Ctrl+` · Ctrl+Shift+`'),
      BR_HAS ? kv('Toggle the browser', 'Ctrl+Shift+B') : null,
      BR_HAS ? kv('Browser: new tab, address', 'Ctrl+T · Ctrl+L') : null,
      kv('Sessions: go to one', 'Alt+1 … Alt+6'),
      kv('Sessions: maximize, minimize', 'Alt+↑ · Alt+↓'),
      kv('Sessions: new one', 'Alt+N'),
      kv('Stop the reply', 'Esc')));
}

// ------------------------------------------------------------------ projects (like Claude's)

function resetDraft() {
  S.draft = {
    model: draftModel(S.side),
    mode: S.side,
    cwd: S.info.cwd,
    permission_mode: S.info.permission_mode,
  };
}

async function loadProjects() {
  try { S.projects = await api('/api/projects'); } catch { S.projects = []; }
}

const projectName = (id) => {
  const p = S.projects.find((x) => x.id === id) || (S.project && S.project.project.id === id ? S.project.project : null);
  return p ? p.name : 'Project';
};

function relTime(ts) {
  const s = (Date.now() - ts) / 1000;
  const unit = (n, w) => `${n} ${w}${n === 1 ? '' : 's'} ago`;
  if (s < 60) return 'just now';
  if (s < 3600) return unit(Math.floor(s / 60), 'minute');
  if (s < 86400) return unit(Math.floor(s / 3600), 'hour');
  if (s < 86400 * 30) return unit(Math.floor(s / 86400), 'day');
  return new Date(ts).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });
}

const fmtChars = (n) => (n >= 1000 ? (n / 1000).toFixed(n >= 10000 ? 0 : 1) + 'k' : String(n)) + ' chars';

function setPageMode() {
  S.chat = null;
  S.items = [];
  S.usage = null;
  S.tps = null;
  S.todos = [];
}

// --- list page

async function showProjects() {
  S.nav++;
  stopStream();
  S.view = 'projects';
  S.projTrash = null;
  S.project = null;
  setPageMode();
  if (S.draft.project) resetDraft();
  renderHeader();
  renderSidebar();
  renderThread();
  await refreshProjectList();
}

async function refreshProjectList() {
  const archived = S.projArchived;
  if (S.projTrash) {
    try { const list = await api('/api/projects-trash'); if (!S.projTrash) return; S.projTrash = list; } catch (e) { toast(e.message, true); }
    if (S.view === 'projects') renderThread();
    return;
  }
  try {
    const list = await api('/api/projects' + (archived ? '?archived=true' : ''));
    if (!archived) S.projects = list;
    if (archived !== S.projArchived) return; // switched lists meanwhile
    S.projList = list;
  } catch (e) { toast(e.message, true); S.projList = []; }
  if (S.view === 'projects') renderThread();
}

function projectsTrashPage() {
  const list = S.projTrash;
  const act = async (x, method, done) => {
    try { await api('/api/projects-trash/' + x.id, { method }); toast(done); } catch (e) { toast(e.message, true); }
    await Promise.all([refreshProjectList(), loadProjects()]);
    loadChats();
  };
  const forget = async (x) => {
    if (await confirm2('Delete for good?', `"${x.name}" will be deleted together with its instructions, knowledge files and ${plural(x.chats, 'chat')}. This cannot be undone. Files in its folder stay.`)) act(x, 'DELETE', 'Deleted for good');
  };
  return h('div', { class: 'page' },
    h('div', { class: 'page-head' }, h('h1', {}, 'Deleted projects'),
      h('button', { class: 'pill-btn', onclick: () => { S.projTrash = null; S.projList = null; renderThread(); refreshProjectList(); } }, 'Back to projects')),
    list.length ? h('div', { class: 'pn-rows' }, list.map((x) => h('div', { class: 'pn-row' },
      h('span', { class: 'pn-ev', html: ICON.folder }),
      h('span', { class: 'pn-title grow', title: x.cwd }, x.name), h('span', { class: 'pn-when' }, `${plural(x.chats, 'chat')} · Deleted ${relTime(x.deleted)}`),
      h('button', { class: 'pill-btn', onclick: () => act(x, 'POST', 'Project restored') }, 'Restore'),
      h('button', { class: 'icon-btn sm', html: ICON.trash, title: 'Delete for good', 'aria-label': 'Delete for good: ' + x.name, onclick: () => forget(x) }))))
      : h('div', { class: 'proj-empty' }, h('div', { class: 'proj-empty-icon', html: ICON.trash }), h('b', {}, 'The trash is empty'), h('span', {}, 'Deleted projects stay here with their chats until you delete them for good.')));
}

function projectsPage() {
  if (S.projTrash) return projectsTrashPage();
  const list = S.projList;
  const q = h('input', { type: 'search', placeholder: 'Search projects…', value: S.projQuery, 'aria-label': 'Search projects' });
  const grid = h('div', { class: 'proj-grid' });
  const draw = () => {
    grid.innerHTML = '';
    if (!list) { grid.append(h('div', { class: 'proj-empty' }, 'Loading…')); return; }
    const needle = S.projQuery.toLowerCase();
    let shown = list.filter((p) => !needle || p.name.toLowerCase().includes(needle) || (p.description || '').toLowerCase().includes(needle));
    const by = { recent: (a, b) => b.updated - a.updated, name: (a, b) => a.name.localeCompare(b.name), created: (a, b) => b.created - a.created }[S.projSort];
    shown = [...shown].sort((a, b) => (b.pinned - a.pinned) || by(a, b));
    if (!shown.length) {
      grid.append(h('div', { class: 'proj-empty' },
        h('div', { class: 'proj-empty-icon', html: ICON.folder }),
        h('b', {}, S.projQuery ? 'No projects match' : S.projArchived ? 'No archived projects' : 'No projects yet'),
        h('span', {}, S.projQuery || S.projArchived ? '' : 'Every folder you work in with Code becomes a project. You can also make one for chats that share instructions and files.'),
        !S.projQuery && !S.projArchived ? h('button', { class: 'btn primary', onclick: newProject }, h('span', { html: ICON.plus }), 'New project') : null));
      return;
    }
    for (const p of shown) {
      const more = h('button', { class: 'icon-btn sm card-more', html: ICON.more, title: 'Project options', 'aria-label': 'Project options',
        onclick: (e) => { e.preventDefault(); e.stopPropagation(); projectMenu(e.currentTarget, p); } });
      grid.append(h('a', { class: 'proj-card', href: '#/p/' + p.id },
        h('div', { class: 'pc-top' }, h('span', { class: 'pc-name' }, p.name), p.pinned ? h('span', { class: 'pc-pin', title: 'Pinned', html: ICON.star }) : null, more),
        h('div', { class: 'pc-desc' }, p.description || h('span', { class: 'muted-i' }, 'No description')),
        h('div', { class: 'pc-foot' },
          h('span', {}, plural(p.chat_count || 0, 'chat')),
          p.files && p.files.length ? h('span', {}, plural(p.files.length, 'file')) : null,
          h('span', {}, 'Updated ' + relTime(p.updated)))));
    }
  };
  q.oninput = () => { S.projQuery = q.value.trim(); draw(); };
  const sort = h('select', { class: 'st-select', 'aria-label': 'Sort projects', onchange: (e) => { S.projSort = e.target.value; draw(); } },
    [['recent', 'Recent activity'], ['name', 'Name'], ['created', 'Date created']].map(([v, l]) => h('option', { value: v }, l)));
  sort.value = S.projSort;
  draw();
  return h('div', { class: 'page' },
    h('div', { class: 'page-head' }, h('h1', {}, S.projArchived ? 'Archived projects' : 'Projects'),
      h('button', { class: 'btn primary', onclick: newProject }, h('span', { html: ICON.plus }), 'New project')),
    h('div', { class: 'page-tools' },
      h('label', { class: 'page-search', html: ICON.search }, q),
      h('span', { class: 'muted small' }, 'Sort by'), sort,
      h('button', { class: 'pill-btn', onclick: () => { S.projArchived = !S.projArchived; S.projList = null; renderThread(); refreshProjectList(); } },
        S.projArchived ? 'Back to projects' : 'Archived'),
      h('button', { class: 'pill-btn', onclick: () => { S.projTrash = []; refreshProjectList(); } }, 'Trash')),
    grid);
}

function projectMenu(anchor, p, onPage = false) {
  const entries = [];
  if (!onPage) entries.push({ label: 'Open', icon: ICON.folder, run: () => (location.hash = '#/p/' + p.id) });
  if (!p.archived) entries.push({ label: 'Multi-session workspace', sub: 'Up to six chats side by side', icon: ICON.windows, run: () => (location.hash = '#/w/' + p.id) });
  entries.push(
    { label: 'Edit details', icon: ICON.edit, run: () => editProjectDetails(p) },
    { label: p.pinned ? 'Unpin' : 'Pin', icon: ICON.star, run: () => patchProject(p.id, { pinned: !p.pinned }) },
    { label: p.archived ? 'Unarchive' : 'Archive', icon: p.archived ? ICON.unarchive : ICON.archive, run: async () => {
      if (await patchProject(p.id, { archived: !p.archived })) toast(p.archived ? 'Project restored' : 'Project archived');
    } },
    { sep: true },
    { label: 'Delete', icon: ICON.trash, danger: true, run: () => deleteProject(p) });
  menu(anchor, entries);
}

async function patchProject(id, body) {
  try {
    const p = await api('/api/projects/' + id, { method: 'PATCH', body });
    await loadProjects();
    if (S.view === 'project' && S.project && S.project.project.id === id) { S.project.project = p; renderThread(); renderHeader(); }
    if (S.view === 'projects') await refreshProjectList();
    renderSidebar();
    return p;
  } catch (e) { toast(e.message, true); return null; }
}

async function deleteProject(p) {
  const n = p.chat_count != null ? p.chat_count : (S.project && S.project.chats ? S.project.chats.length : 0);
  const ok = await confirm2('Delete project?', `"${p.name}" goes to the trash, with its instructions, knowledge files and ${plural(n, 'chat')}. You can restore it on the Projects page. Files in its folder stay where they are.`, 'Move to trash');
  if (!ok) return;
  try {
    const r = await api('/api/projects/' + p.id, { method: 'DELETE' });
    toast(`Moved to the trash${r.chats ? ` with ${plural(r.chats, 'chat')}` : ''}`);
    await loadProjects();
    loadChats();
    if (location.hash === '#/projects') refreshProjectList(); else location.hash = '#/projects';
  } catch (e) { toast(e.message, true); }
}

function projectForm({ name = '', description = '' } = {}) {
  const n = h('input', { value: name, placeholder: 'Name your project', maxlength: '100' });
  const d = h('textarea', { rows: '4', placeholder: 'Describe your project, goals, subject, etc…', maxlength: '2000' }, description);
  return { n, d, body: [h('div', { class: 'field' }, h('label', {}, 'What are you working on?'), n),
    h('div', { class: 'field' }, h('label', {}, 'What are you trying to achieve?'), d)] };
}

function newProject() {
  const f = projectForm();
  const create = async () => {
    const name = f.n.value.trim();
    if (!name) { f.n.focus(); toast('Give the project a name', true); return; }
    try {
      const p = await api('/api/projects', { method: 'POST', body: { name, description: f.d.value.trim() } });
      m.close();
      await loadProjects();
      location.hash = '#/p/' + p.id;
    } catch (e) { toast(e.message, true); }
  };
  const m = modal('Create a project', h('form', { onsubmit: (e) => { e.preventDefault(); create(); } }, ...f.body,
    h('div', { class: 'modal-actions' },
      h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
      h('button', { type: 'submit', class: 'btn primary' }, 'Create project'))), { small: true });
  setTimeout(() => f.n.focus(), 30);
}

function editProjectDetails(p) {
  const f = projectForm(p);
  const m = modal('Edit details', h('form', { onsubmit: async (e) => {
    e.preventDefault();
    if (!f.n.value.trim()) { toast('Give the project a name', true); return; }
    if (await patchProject(p.id, { name: f.n.value.trim(), description: f.d.value.trim() })) m.close();
  } }, ...f.body, h('div', { class: 'modal-actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
    h('button', { type: 'submit', class: 'btn primary' }, 'Save'))), { small: true });
  setTimeout(() => f.n.focus(), 30);
}

// --- one project's page: header, composer, its chats; instructions & knowledge on the right

async function openProject(id) {
  const nav = ++S.nav;
  stopStream();
  let v;
  try { v = await api('/api/projects/' + id); } catch (e) {
    if (nav === S.nav) { toast(e.message, true); location.hash = '#/projects'; }
    return;
  }
  if (nav !== S.nav) return; // another view was opened meanwhile
  const switching = !S.project || S.project.project.id !== id;
  S.view = 'project';
  S.project = v;
  setPageMode();
  if (switching) {
    if (S.draft.project) resetDraft();
    const p = v.project;
    const mode = p.mode || S.side;
    S.draft = { ...S.draft, project: p.id, model: p.model || draftModel(mode), mode, cwd: p.cwd || S.info.cwd };
    useSide(mode);
  }
  renderHeader();
  renderSidebar();
  renderThread();
  $('#messages').scrollTop = 0;
  $('#input').focus();
}

const onProject = (id) => S.view === 'project' && !!S.project && S.project.project.id === id;

async function reloadProject() {
  if (S.view === 'project' && S.project) {
    const id = S.project.project.id;
    try {
      const v = await api('/api/projects/' + id);
      if (onProject(id)) { S.project = v; renderThread(); }
    } catch { /* deleted meanwhile */ }
  }
}

function projectHeader() {
  const p = S.project.project;
  return h('div', { class: 'proj-head' },
    h('a', { class: 'back-link', href: '#/projects', html: ICON.chev + '<span>All projects</span>' }),
    h('div', { class: 'ph-title' },
      h('h1', {}, p.name),
      p.pinned ? h('span', { class: 'pc-pin', title: 'Pinned', html: ICON.star }) : null,
      h('button', { class: 'icon-btn sm', html: ICON.more, title: 'Project options', 'aria-label': 'Project options',
        onclick: (e) => projectMenu(e.currentTarget, { ...p, chat_count: S.project.chats.length }, true) })),
    p.description ? h('p', { class: 'ph-desc' }, p.description) : null,
    p.archived ? null : wkProjectCard(p));
}

function renderProjectChats() {
  const box = $('#below');
  box.innerHTML = '';
  const chats = S.project.chats;
  // The side one is on comes first.
  const groups = [S.side, S.side === 'chat' ? 'agent' : 'chat'].map((side) => [side, chats.filter((c) => sideOf(c) === side)]).filter(([, list]) => list.length);
  box.append(h('div', { class: 'proj-chats' },
    groups.length ? groups.flatMap(([side, list]) => [
      h('div', { class: 'sugg-head', html: (side === 'chat' ? ICON.chat : ICON.code) + `<span>${plural(list.length, side === 'chat' ? 'chat' : 'code chat')} in this project</span>` }),
      ...list.map((c) => h('a', { class: 'pchat', href: '#/c/' + c.id },
        h('span', { class: 'pchat-t' }, c.title), h('span', { class: 'pchat-d' }, 'Last message ' + relTime(c.updated))))])
      : h('div', { class: 'pchat-empty' }, 'Start a chat above to keep conversations organised and reuse the project knowledge.')));
}

function renderProjectPanel() {
  const panel = $('#proj-panel');
  panel.innerHTML = '';
  const { project: p, knowledge_chars: used, capacity } = S.project;
  const pct = Math.min(100, Math.round((used / capacity) * 100));
  const fileInput = h('input', { type: 'file', multiple: true, hidden: true, onchange: (e) => { uploadKnowledge([...e.target.files]); e.target.value = ''; } });
  const card = (title, action, ...kids) => h('section', { class: 'pp-card' }, h('div', { class: 'pp-head' }, h('h3', {}, title), action), ...kids);
  const modeLabel = p.mode ? SIDES[p.mode].name : 'Chat or Code';
  panel.append(
    plProjectCard(p),
    card('Instructions', h('button', { class: 'icon-btn sm', html: p.instructions ? ICON.edit : ICON.plus, title: 'Edit instructions', 'aria-label': 'Edit instructions', onclick: editInstructions }),
      p.instructions
        ? h('button', { class: 'pp-instr', onclick: editInstructions }, p.instructions)
        : h('button', { class: 'pp-hint', onclick: editInstructions }, 'Add instructions to tailor Noesys\'s responses in every chat of this project.')),
    card('Knowledge', h('button', { class: 'icon-btn sm', html: ICON.plus, title: 'Add files', 'aria-label': 'Add knowledge files', onclick: () => fileInput.click() }),
      fileInput,
      h('div', { class: 'cap' }, h('div', { class: 'cap-bar' }, h('i', { style: `width:${pct}%`, class: pct > 85 ? 'hi' : '' })),
        h('span', {}, `${used && pct < 1 ? 'Less than 1%' : pct + '%'} of project capacity used`)),
      p.files.length
        ? h('div', { class: 'kfiles' }, p.files.map((f) => h('div', { class: 'kfile' },
          h('button', { class: 'kf-main', onclick: () => viewKnowledge(f), title: 'View ' + f.name },
            h('span', { class: 'kf-icon', html: ICON.file }), h('span', { class: 'kf-txt' }, h('span', { class: 'kf-name' }, f.name), h('span', { class: 'kf-size' }, fmtChars(f.chars)))),
          h('button', { class: 'icon-btn sm kf-x', html: ICON.x, title: 'Remove ' + f.name, 'aria-label': 'Remove ' + f.name, onclick: () => removeKnowledge(f) }))))
        : h('button', { class: 'pp-hint', onclick: () => fileInput.click() }, 'Add files (text, code, PDF, Word). Noesys reads them in every chat of this project. You can also drop files here.')),
    card('Defaults for new chats', h('button', { class: 'icon-btn sm', html: ICON.edit, title: 'Edit defaults', 'aria-label': 'Edit defaults', onclick: editProjectDefaults }),
      h('div', { class: 'pp-kv' },
        h('span', {}, 'Kind'), h('b', {}, modeLabel),
        h('span', {}, 'Model'), h('b', { title: p.model || 'Your default model' }, p.model || 'Default'),
        h('span', {}, 'Folder'), h('b', { title: p.cwd || 'The server\'s working folder' }, p.cwd ? baseName(p.cwd) : 'Default'))));
  panel.ondragover = (e) => { if ([...e.dataTransfer.types].includes('Files')) { e.preventDefault(); e.stopPropagation(); panel.classList.add('drag'); } };
  panel.ondragleave = (e) => { if (!panel.contains(e.relatedTarget)) panel.classList.remove('drag'); };
  panel.ondrop = (e) => { e.preventDefault(); e.stopPropagation(); panel.classList.remove('drag'); uploadKnowledge([...e.dataTransfer.files]); };
}

function editInstructions() {
  const p = S.project.project;
  const ta = h('textarea', { class: 'st-textarea', rows: '12', placeholder: 'e.g. "Answer in Indonesian. Use the company style guide. Prefer TypeScript examples."' }, p.instructions);
  const m = modal(`Set project instructions`, h('div', {},
    h('p', { class: 'small', style: 'margin:0 0 10px' }, 'Provide Noesys with relevant instructions and information for chats within ' + p.name + '. They are sent with every message, together with the knowledge files.'),
    ta,
    h('div', { class: 'modal-actions' },
      h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'),
      h('button', { class: 'btn primary', onclick: async () => { if (await patchProject(p.id, { instructions: ta.value })) { m.close(); reloadProject(); } } }, 'Save instructions'))));
  setTimeout(() => ta.focus(), 30);
}

function editProjectDefaults() {
  const p = S.project.project;
  const model = h('input', { value: p.model, placeholder: 'Your default model', list: 'model-options', spellcheck: 'false' });
  const mode = h('select', {}, [['', 'The side you are on'], ['agent', 'Code (reads, edits and runs code)'], ['chat', 'Chat (no tools)']].map(([v, l]) => h('option', { value: v }, l)));
  mode.value = p.mode || '';
  const cwd = h('input', { value: p.cwd, placeholder: (S.info && S.info.cwd) || 'Folder path', spellcheck: 'false' });
  const m = modal('Defaults for new chats', h('form', { onsubmit: async (e) => {
    e.preventDefault();
    const r = await patchProject(p.id, { model: model.value.trim(), mode: mode.value, cwd: cwd.value.trim() });
    if (r) {
      m.close();
      if (!onProject(p.id)) return;
      S.draft = { ...S.draft, model: r.model || S.draft.model, mode: r.mode || S.draft.mode, cwd: r.cwd || S.info.cwd };
      useSide(S.draft.mode);
      renderHeader();
      renderThread();
    }
  } },
    h('div', { class: 'field' }, h('label', {}, 'Kind'), mode),
    h('div', { class: 'field' }, h('label', {}, 'Model'), model, h('div', { class: 'help' }, 'Leave empty to use your default model.')),
    h('div', { class: 'field' }, h('label', {}, 'Working folder'), folderField(cwd), h('div', { class: 'help' }, 'Code chats in this project read, edit and run code here. Leave empty for the server\'s folder.')),
    h('div', { class: 'modal-actions' },
      h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
      h('button', { type: 'submit', class: 'btn primary' }, 'Save'))), { small: true });
}

async function uploadKnowledge(files) {
  const id = S.project.project.id;
  for (const f of files) {
    if (f.size > 1_000_000 && !isDocument(f)) { toast(`${f.name} is larger than 1 MB`, true); continue; }
    let text, note;
    if (isDocument(f)) {
      toast(`Reading ${f.name}…`);
      try { ({ text, note } = await documentText(f)); } catch (e) { toast(`${f.name}: ${e.message}`, true); continue; }
    } else try { text = await f.text(); } catch { toast(`${f.name} can't be read (folders can't be added)`, true); continue; }
    if (text.includes('\u0000')) { toast(`${f.name} is not a text file`, true); continue; }
    try {
      const r = await api(`/api/projects/${id}/files`, { method: 'POST', body: { name: f.name, text } });
      if (onProject(id)) Object.assign(S.project, { project: r.project, knowledge_chars: r.knowledge_chars, capacity: r.capacity });
      toast(`Added ${f.name}` + (note ? `: ${note}` : ''));
    } catch (e) { toast(e.message, true); }
  }
  await loadProjects();
  if (onProject(id)) renderThread();
}

async function removeKnowledge(f) {
  const id = S.project.project.id;
  try {
    const r = await api(`/api/projects/${id}/files/${encodeURIComponent(f.name)}`, { method: 'DELETE' });
    if (onProject(id)) { Object.assign(S.project, { project: r.project, knowledge_chars: r.knowledge_chars }); renderThread(); }
    loadProjects();
  } catch (e) { toast(e.message, true); }
}

async function viewKnowledge(f) {
  try {
    const text = await api(`/api/projects/${S.project.project.id}/files/${encodeURIComponent(f.name)}`);
    modal(f.name, h('div', {}, h('div', { class: 'muted small', style: 'margin-bottom:8px' }, `${fmtChars(f.chars)} · added ${relTime(f.added)}`), h('pre', { class: 'box kview' }, text)));
  } catch (e) { toast(e.message, true); }
}

async function moveToProject(c) {
  await loadProjects();
  if (!S.projects.length) {
    toast('Create a project first, then add the chat to it');
    newProject();
    return;
  }
  const list = h('div', { class: 'move-list' },
    S.projects.map((p) => h('button', { class: 'st-action' + (c.project === p.id ? ' on' : ''), html: ICON.folder + `<span>${esc(p.name)}</span>` + (c.project === p.id ? `<span class="tick">${ICON.check}</span>` : ''),
      onclick: () => move(p.id) })),
    c.project && sideOf(c) === 'chat' ? h('button', { class: 'st-action', html: ICON.x + '<span>Remove from project</span>', onclick: () => move('') }) : null);
  const m = modal(c.project ? 'Move to project' : 'Add to project', list, { small: true });
  async function move(pid) {
    m.close();
    const meta = await patchChat(c.id, { project: pid });
    if (meta) {
      toast(pid ? `Moved to ${projectName(pid)}` : 'Removed from project');
      await loadProjects();
      renderHeader();
      renderSidebar();
    }
  }
}

// ------------------------------------------------------------------ skills (like Claude's)

const skillCache = { at: 0, cwd: null, list: [], include_claude: false, user_dir: '', python_available: null, error: '' };

async function loadSkills(force = false, cwd = current().cwd || '') {
  if (!force && skillCache.cwd === cwd && skillCache.at && Date.now() - skillCache.at < 15000) return skillCache.list;
  try {
    const r = await api('/api/skills' + (cwd ? '?cwd=' + encodeURIComponent(cwd) : ''));
    Object.assign(skillCache, {
      at: Date.now(), cwd,
      list: Array.isArray(r.skills) ? r.skills : [],
      include_claude: !!r.include_claude,
      user_dir: r.user_dir || '',
      python_available: r.python_available ?? null,
      error: '',
    });
  } catch (e) {
    // Keep the last list (if any), but remember the failure so the UI does
    // not claim "No skills yet" when the request itself failed.
    skillCache.at = 0;
    skillCache.error = (e && e.message) || 'Could not reach the Noesys server';
  }
  return skillCache.list;
}

const SKILL_SOURCE = { user: 'Yours', claude: 'Claude', project: 'This folder' };

// --- Settings → Personalization (memory)

/// What the assistant may do with the planner.
async function plannerAccess(el) {
  let access, reminders, can_remind;
  try { ({ access, reminders, can_remind } = await api('/api/planner')); } catch (e) { el.append(h('div', { class: 'st-help' }, e.message), hr()); return; }
  const select = selectEl(access, [['write', 'Read and change'], ['read', 'Read only'], ['off', 'Off']], async (v) => {
    try { ({ access } = await api('/api/planner/settings', { method: 'PUT', body: { access: v } })); } catch (e) { toast(e.message, true); }
    select.value = access;
  });
  select.setAttribute('aria-label', 'Schedule access');
  el.append(row('Schedule', select, 'What Noesys may do with your tasks and events in chats. What it reads goes to the model you chat with.'), hr());
  if (can_remind) plannerReminders(el, reminders);
}

/// The notifications about tasks and events (src/planner/reminders.rs).
function plannerReminders(el, now) {
  const save = async (change) => {
    try { ({ reminders: now } = await api('/api/planner/settings', { method: 'PUT', body: { reminders: { ...now, ...change } } })); } catch (e) { toast(e.message, true); return false; }
    details.hidden = !now.on;
  };
  const ahead = [0, 5, 10, 15, 30, 60, 120, 1440];
  if (!ahead.includes(now.before)) ahead.push(now.before);
  const before = selectEl(now.before, ahead.sort((a, b) => a - b).map((m) => [m, m === 0 ? 'At the time' : m === 1440 ? '1 day before' : m % 60 ? `${m} minutes before` : plural(m / 60, 'hour') + ' before']),
    async (v) => { await save({ before: Number(v) }); before.value = now.before; });
  before.setAttribute('aria-label', 'When to remind of something with a time');
  const at = h('input', { type: 'time', class: 'st-select', value: now.at, 'aria-label': 'When to remind of the day', onchange: async () => { if (at.value) await save({ at: at.value }); at.value = now.at; } });
  const test = h('button', { type: 'button', class: 'pill-btn', onclick: async () => {
    try { await api('/api/planner/reminders/test', { method: 'POST' }); toast('Sent. If nothing appears, check Do not disturb in Windows.'); } catch (e) { toast(e.message, true); }
  } }, 'Send a test');
  const details = h('div', { hidden: !now.on }, row('Tasks and events with a time', before), row('Tasks and events for a whole day', at, 'One notification with what is due that day and what is overdue.'), row('Try it', test));
  el.append(row('Reminders', toggle(now.on, (on) => save({ on })), 'Windows notifications about your tasks and events. They come while Noesys is open, also when it is minimized.'), details, hr());
}

async function personalizationTab(el) {
  el.innerHTML = '';
  const planner = h('div');
  el.append(planner);
  await plannerAccess(planner);
  let v;
  try { v = await api('/api/memory'); } catch (e) { el.append(h('div', { class: 'st-help' }, e.message)); return; }
  const call = async (path, opts) => {
    try { v = await api(path, opts); draw(); return true; } catch (e) { toast(e.message, true); return false; }
  };
  const box = h('div');
  const input = h('textarea', { class: 'st-input', rows: '2', placeholder: 'e.g. I prefer answers in Indonesian, with code in TypeScript.', maxlength: '500' });
  const addBtn = h('button', { class: 'btn primary', onclick: async () => {
    if (!input.value.trim()) { input.focus(); return; }
    if (await call('/api/memory', { method: 'POST', body: { text: input.value } })) { input.value = ''; toast('Memory saved'); }
  } }, 'Add');
  input.onkeydown = (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); addBtn.click(); } };
  const editRow = (m, row) => {
    const ta = h('textarea', { class: 'st-input', rows: '2', maxlength: '500' }, m.text);
    row.replaceWith(h('div', { class: 'mem-row editing' }, ta, h('div', { class: 'mem-actions' },
      h('button', { class: 'btn', onclick: draw }, 'Cancel'),
      h('button', { class: 'btn primary', onclick: () => call('/api/memory/' + m.id, { method: 'PATCH', body: { text: ta.value } }) }, 'Save'))));
    ta.focus();
  };
  const draw = () => {
    box.innerHTML = '';
    const pct = Math.min(100, Math.round((v.used / v.max) * 100));
    box.append(
      row('Memory', toggle(v.enabled, (on) => call('/api/memory/settings', { method: 'PUT', body: { enabled: on } })),
        'Noesys remembers useful things about you and uses them in every chat.'),
      row('Let Noesys save memories', toggle(v.auto, (on) => call('/api/memory/settings', { method: 'PUT', body: { auto: on } })),
        'Noesys saves a memory when you ask it to remember something or share a lasting preference, and tells you when it did.'),
      hr(),
      h('div', { class: 'mem-head' },
        h('div', { class: 'st-title', style: 'margin:0' }, `Memories (${v.items.length})`),
        h('span', { class: 'muted small' }, `${pct < 1 && v.used ? 'Less than 1' : pct}% full`)),
      h('div', { class: 'cap-bar', style: 'margin:6px 0 12px' }, h('i', { style: `width:${pct}%`, class: pct > 85 ? 'hi' : '' })),
      h('div', { class: 'mem-add' }, input, addBtn));
    const list = h('div', { class: 'mem-list' });
    if (!v.items.length) list.append(h('div', { class: 'skill-empty' }, h('div', { class: 'proj-empty-icon', html: ICON.brain }), h('b', {}, 'No memories yet'),
      h('span', {}, 'Tell Noesys something to remember in any chat ("Remember that I use Windows"), or add it here.')));
    for (const m of [...v.items].reverse()) {
      const r = h('div', { class: 'mem-row' },
        h('div', { class: 'mem-body' }, h('div', { class: 'mem-t' }, m.text),
          h('div', { class: 'mem-meta' }, (m.source === 'noesys' ? 'Saved by Noesys · ' : 'Added by you · ') + relTime(m.updated))),
        h('button', { class: 'icon-btn sm', html: ICON.edit, title: 'Edit', 'aria-label': 'Edit memory', onclick: () => editRow(m, r) }),
        h('button', { class: 'icon-btn sm', html: ICON.trash, title: 'Delete', 'aria-label': 'Delete memory', onclick: () => call('/api/memory/' + m.id, { method: 'DELETE' }) }));
      list.append(r);
    }
    box.append(list);
    if (v.items.length) box.append(h('div', { style: 'margin-top:12px' }, h('button', { class: 'btn danger', onclick: async () => {
      if (await confirm2('Clear all memories?', `Noesys will forget all ${v.items.length} memories. This cannot be undone.`, 'Clear all')) call('/api/memory', { method: 'DELETE' });
    } }, 'Clear all memories')));
    box.append(h('div', { class: 'st-help', style: 'margin-top:10px' }, 'Memories are sent with every message, so they are kept short (500 characters each, 8,000 in total). Stored in ~/.noesys/memory.json. In the terminal: /memory and /remember.'));
  };
  draw();
  el.append(box);
}

// --- Settings → Skills

function skillsTab(el) {
  el.innerHTML = '';
  const listBox = h('div', { class: 'skill-list' }, h('div', { class: 'st-help' }, 'Loading…'));
  const claudeToggle = toggle(skillCache.include_claude, async (on) => {
    try { await api('/api/skills/settings', { method: 'PUT', body: { include_claude: on } }); await draw(); } catch (e) { toast(e.message, true); return false; }
  });
  const q = h('input', { class: 'st-input', type: 'search', placeholder: 'Search skills', 'aria-label': 'Search skills' });
  const warnBox = h('div');
  let all = [];
  q.oninput = () => paint();
  const draw = async () => {
    listBox.innerHTML = '';
    listBox.append(h('div', { class: 'st-help' }, 'Loading…'));
    all = await loadSkills(true);
    claudeToggle.set(skillCache.include_claude);
    q.hidden = all.length < 8;
    paint();
  };
  const paint = () => {
    const needle = q.value.trim().toLowerCase();
    const list = all.filter((s) => !needle || s.name.toLowerCase().includes(needle) || s.description.toLowerCase().includes(needle));
    warnBox.innerHTML = '';
    listBox.innerHTML = '';
    if (all.length && skillCache.python_available === false && all.some((s) => s.uses_python)) {
      warnBox.append(h('div', { class: 'st-help', style: 'margin:8px 0;padding:8px 10px;border:1px solid rgba(229,165,10,.45);border-radius:8px' },
        'Python 3 was not found on PATH. Skills that bundle Python scripts are still listed and their Markdown instructions work, but their scripts will not run until Python is installed and Noesys is restarted.'));
    }
    if (!all.length && skillCache.error) {
      listBox.append(h('div', { class: 'skill-empty' },
        h('div', { class: 'proj-empty-icon', html: ICON.bolt }),
        h('b', {}, 'Could not load skills'),
        h('span', {}, skillCache.error),
        h('button', { class: 'btn', style: 'margin-top:8px', onclick: draw }, 'Retry')));
      return;
    }
    if (!list.length && all.length) { listBox.append(h('div', { class: 'st-help', style: 'padding:14px 8px' }, 'No skill matches.')); return; }
    if (!list.length) {
      listBox.append(h('div', { class: 'skill-empty' },
        h('div', { class: 'proj-empty-icon', html: ICON.bolt }),
        h('b', {}, 'No skills yet'),
        h('span', {}, 'A skill teaches Noesys how to do one kind of task: your review checklist, a release procedure, a writing style.')));
      return;
    }
    for (const s of list) {
      const badges = [h('span', { class: 'badge' }, SKILL_SOURCE[s.source] || s.source)];
      if (s.user_only) badges.push(h('span', { class: 'badge', title: 'disable-model-invocation: true' }, 'Only you can run it'));
      if (s.uses_python && skillCache.python_available === false) badges.push(h('span', { class: 'badge', title: 'This skill includes Python scripts, but Python 3 is not on PATH' }, 'Python missing'));
      listBox.append(h('div', { class: 'skill-row' + (s.enabled ? '' : ' off') },
        h('button', { class: 'skill-main', title: s.editable ? 'Edit' : 'View', onclick: () => (s.editable ? editSkill(s, draw) : viewSkill(s)) },
          h('span', { class: 'slash-icon', html: ICON.bolt }),
          h('span', { class: 'slash-txt' },
            h('span', { class: 'skill-title' }, h('span', { class: 'slash-name' }, '/' + s.name), ...badges),
            h('span', { class: 'skill-desc' }, s.description || 'No description'))),
        s.editable ? h('button', { class: 'icon-btn sm', html: ICON.trash, title: 'Delete', 'aria-label': 'Delete ' + s.name, onclick: async () => {
          if (!(await confirm2('Delete skill?', `/${s.name} and everything in its folder (${s.dir}) will be deleted. This cannot be undone.`))) return;
          try { await api('/api/skills/' + encodeURIComponent(s.name), { method: 'DELETE' }); toast('Skill deleted'); await draw(); } catch (e) { toast(e.message, true); }
        } }) : null,
        toggle(s.enabled, async (on) => {
          try { await api('/api/skills/settings', { method: 'PUT', body: { name: s.name, enabled: on } }); s.enabled = on; skillCache.at = 0; paint(); } catch (e) { toast(e.message, true); return false; }
        })));
    }
  };
  el.append(
    h('div', { class: 'skill-intro' },
      h('div', {},
        h('div', { class: 'st-title' }, 'Skills'),
        h('div', { class: 'st-help' }, 'Packaged instructions for particular tasks. Noesys loads a skill by itself when your request matches its description, and you can run one by typing / in the message box.')),
      h('button', { class: 'btn primary', onclick: () => editSkill(null, draw) }, h('span', { html: ICON.plus }), 'New skill')),
    row('Use skills from ~/.claude/skills', claudeToggle, 'Skills you installed for Claude Code work here too. Their descriptions are sent with every agent message, so many skills use more tokens.'),
    hr(),
    warnBox,
    h('div', { class: 'skill-search' }, q),
    listBox,
    h('div', { class: 'st-help', style: 'margin-top:10px' }, `Skills are folders with a SKILL.md. Yours live in ${skillCache.user_dir || '~/.noesys/skills'}; skills in ~/.claude/skills are loaded too (switch off above if unwanted); a project can have its own in .noesys/skills (or .claude/skills) in its folder.`));
  draw().then(() => { /* the Claude toggle reflects the loaded setting */ });
}

function skillForm(s, body = '') {
  const name = h('input', { value: s ? s.name : '', placeholder: 'e.g. code-review', spellcheck: 'false', maxlength: '64', disabled: !!s });
  const desc = h('textarea', { rows: '3', placeholder: 'When should Noesys use it? e.g. "Review a diff for bugs, missing tests and unclear names. Use when the user asks for a review."', maxlength: '1024' }, s ? s.description : '');
  const ins = h('textarea', { class: 'st-textarea mono', rows: '14', placeholder: '# Code review\n\n1. Read the changed files…\n2. …\n\nUse $ARGUMENTS for what the user types after /name.' }, body);
  return { name, desc, ins, fields: [
    h('div', { class: 'field' }, h('label', {}, 'Name'), name, h('div', { class: 'help' }, 'You run it as /name. Letters, digits, - _ and . only.')),
    h('div', { class: 'field' }, h('label', {}, 'Description'), desc, h('div', { class: 'help' }, 'Noesys reads this to decide when to use the skill, so say what it does and when.')),
    h('div', { class: 'field' }, h('label', {}, 'Instructions'), ins)] };
}

async function editSkill(s, after) {
  let body = '';
  if (s) {
    try { body = (await api('/api/skills/' + encodeURIComponent(s.name))).body; } catch (e) { toast(e.message, true); return; }
  }
  const f = skillForm(s, body);
  const m = modal(s ? 'Edit skill' : 'New skill', h('form', { onsubmit: async (e) => {
    e.preventDefault();
    const payload = { name: f.name.value.trim(), description: f.desc.value.trim(), body: f.ins.value };
    try {
      if (s) await api('/api/skills/' + encodeURIComponent(s.name), { method: 'PUT', body: payload });
      else await api('/api/skills', { method: 'POST', body: payload });
      m.close();
      toast(s ? 'Skill saved' : `Created /${payload.name}`);
      skillCache.at = 0;
      if (after) after();
    } catch (err) { toast(err.message, true); }
  } }, ...f.fields, h('div', { class: 'modal-actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
    h('button', { type: 'submit', class: 'btn primary' }, s ? 'Save' : 'Create skill'))));
  setTimeout(() => (s ? f.ins : f.name).focus(), 30);
}

async function viewSkill(s) {
  let v;
  try { v = await api('/api/skills/' + encodeURIComponent(s.name) + (current().cwd ? '?cwd=' + encodeURIComponent(current().cwd) : '')); } catch (e) { toast(e.message, true); return; }
  modal('/' + s.name, h('div', {},
    h('p', { class: 'small', style: 'margin-top:0' }, s.description),
    h('div', { class: 'muted small', style: 'margin-bottom:8px' }, `${SKILL_SOURCE[s.source] || s.source} · ${s.dir}` + (v.files.length ? ` · also has ${v.files.join(', ')}` : '')),
    h('pre', { class: 'box kview' }, v.body),
    h('div', { class: 'st-help', style: 'margin-top:8px' }, 'Edit this skill in its folder; skills made here (in ~/.noesys/skills) can be edited in Noesys.')));
}

// --- Settings → MCP

const MCP_STATUS = { ready: 'Connected', connecting: 'Connecting…', error: 'Error', disabled: 'Off' };

function mcpTab(el) {
  el.innerHTML = '';
  let v = { servers: [], path: '~/.noesys/mcp.json' };
  let poll = null;
  const open = new Set();
  const listBox = h('div', { class: 'mcp-list' }, h('div', { class: 'st-help' }, 'Loading…'));
  const pathNote = h('div', { class: 'st-help', style: 'margin-top:10px' });
  const call = async (path, opts) => {
    try { v = await api(path, opts); paint(); return true; } catch (e) { toast(e.message, true); return false; }
  };
  const load = () => call('/api/mcp');
  const enc = encodeURIComponent;
  const paint = () => {
    if (!el.isConnected) { clearTimeout(poll); return; }
    S.mcp = v.servers;
    renderPanel();
    pathNote.textContent = `Saved in ${v.path}, in the mcpServers format of Claude Desktop and Claude Code. Only for Code: MCP tools ask before running unless the server marks them read-only.`;
    listBox.innerHTML = '';
    if (!v.servers.length) {
      listBox.append(h('div', { class: 'skill-empty' }, h('div', { class: 'proj-empty-icon', html: ICON.plug }), h('b', {}, 'No MCP servers yet'),
        h('span', {}, 'MCP servers give Noesys new tools: GitHub, databases, browsers, your own APIs. Add one, or paste a config from Claude Desktop.')));
    }
    for (const s of v.servers) {
      const c = s.config;
      const on = !c.disabled;
      const what = c.url || [c.command, ...(c.args || [])].join(' ');
      const st = h('span', { class: 'mcp-status ' + s.status }, h('i'), MCP_STATUS[s.status] || s.status);
      const enabledTools = s.tools.filter((t) => t.enabled).length;
      const card = h('div', { class: 'mcp-card' + (on ? '' : ' off') });
      const head = h('div', { class: 'mcp-head' },
        h('button', { class: 'mcp-main', 'aria-expanded': String(open.has(s.name)), onclick: () => { open.has(s.name) ? open.delete(s.name) : open.add(s.name); paint(); } },
          h('span', { class: 'slash-icon', html: ICON.plug }),
          h('span', { class: 'slash-txt' },
            h('span', { class: 'skill-title' }, h('span', { class: 'slash-name' }, s.name), h('span', { class: 'badge' }, c.url ? 'HTTP' : 'stdio'), st,
              s.status === 'ready' ? h('span', { class: 'muted small' }, `${enabledTools}${enabledTools !== s.tools.length ? '/' + s.tools.length : ''} tool${s.tools.length === 1 ? '' : 's'}`) : null),
            h('span', { class: 'skill-desc mono' }, what))),
        h('button', { class: 'icon-btn sm', html: ICON.redo, title: 'Reconnect', 'aria-label': 'Reconnect ' + s.name, disabled: !on, onclick: () => call(`/api/mcp/servers/${enc(s.name)}/restart`, { method: 'POST' }).then(schedule) }),
        h('button', { class: 'icon-btn sm', html: ICON.edit, title: 'Edit', 'aria-label': 'Edit ' + s.name, onclick: () => editMcp(s, (nv) => { v = nv; paint(); schedule(); }) }),
        h('button', { class: 'icon-btn sm', html: ICON.trash, title: 'Delete', 'aria-label': 'Delete ' + s.name, onclick: async () => {
          if (await confirm2('Remove MCP server?', `Noesys stops “${s.name}” and removes it from ${v.path}.`, 'Remove')) call(`/api/mcp/servers/${enc(s.name)}`, { method: 'DELETE' });
        } }),
        toggle(on, async (x) => {
          const ok = await call(`/api/mcp/servers/${enc(s.name)}`, { method: 'PUT', body: { config: { ...c, disabled: !x } } });
          schedule();
          return ok;
        }));
      card.append(head);
      if (s.error) card.append(h('pre', { class: 'mcp-error' }, s.error));
      if (open.has(s.name)) {
        const tl = h('div', { class: 'mcp-tools' });
        if (s.info) tl.append(h('div', { class: 'muted small', style: 'padding:0 0 6px' }, 'Server: ' + s.info));
        if (!s.tools.length) tl.append(h('div', { class: 'st-help' }, s.status === 'ready' ? 'This server has no tools.' : 'Tools show here once the server is connected.'));
        for (const t of s.tools) {
          tl.append(h('div', { class: 'mcp-tool' + (t.enabled ? '' : ' off') },
            h('div', { class: 'mcp-tool-txt' }, h('div', { class: 'mcp-tool-name' }, t.name, t.read_only ? h('span', { class: 'badge' }, 'read-only') : null),
              t.description ? h('div', { class: 'skill-desc' }, t.description) : null),
            toggle(t.enabled, (x) => call(`/api/mcp/servers/${enc(s.name)}/tools`, { method: 'PUT', body: { tool: t.name, enabled: x } }))));
        }
        card.append(tl);
      }
      listBox.append(card);
    }
  };
  // While a server is starting, refresh until it settles.
  const schedule = () => {
    clearTimeout(poll);
    if (v.servers.some((s) => s.status === 'connecting')) poll = setTimeout(() => { if (el.isConnected) load().then(schedule); }, 1000);
  };
  el.append(
    h('div', { class: 'skill-intro' },
      h('div', {},
        h('div', { class: 'st-title' }, 'MCP servers'),
        h('div', { class: 'st-help' }, 'Connect Model Context Protocol servers to give Noesys more tools. Local servers run as programs on this computer; remote ones are reached by URL.')),
      h('div', { style: 'display:flex;gap:8px;flex:none' },
        h('button', { class: 'btn', onclick: () => importMcp((nv) => { v = nv; paint(); schedule(); }) }, 'Paste JSON'),
        h('button', { class: 'btn primary', onclick: () => editMcp(null, (nv) => { v = nv; paint(); schedule(); }) }, h('span', { html: ICON.plus }), 'Add server'))),
    hr(), listBox, pathNote);
  load().then(schedule);
}

/// Lines of KEY=value (env) or Key: value (headers) <-> an object.
const kvText = (o, sep) => Object.entries(o || {}).map(([k, x]) => k + sep + x).join('\n');
function kvParse(text, sep) {
  const out = {};
  for (const line of text.split('\n')) {
    const i = line.indexOf(sep);
    if (line.trim() && i > 0) out[line.slice(0, i).trim()] = line.slice(i + sep.length).trim();
  }
  return out;
}

/// Split a command line into words. "…" and '…' keep their text together, also
/// inside a word (--dir="my files"). joinArgs writes words so that they come back the same.
function splitArgs(s) {
  const words = s.match(/(?:"[^"]*"|'[^']*'|\S)+/g) || [];
  return words.map((w) => w.replace(/"([^"]*)"|'([^']*)'/g, (_, a, b) => a ?? b));
}
const quoteArg = (x) => (x && !/[\s"']/.test(x) ? x
  : x.split('"').map((p, i, all) => (p || all.length === 1 ? `"${p}"` : '')).join('\'"\''));
const joinArgs = (a) => (a || []).map(quoteArg).join(' ');

function editMcp(s, after) {
  const c = s ? s.config : {};
  let kind = c.url ? 'http' : 'stdio';
  const name = h('input', { value: s ? s.name : '', placeholder: 'e.g. github', spellcheck: 'false', maxlength: '40' });
  const command = h('input', { class: 'mono', value: c.command ? joinArgs([c.command, ...(c.args || [])]) : '', placeholder: 'npx -y @modelcontextprotocol/server-filesystem C:\\Users\\me\\Documents', spellcheck: 'false' });
  const env = h('textarea', { class: 'mono', rows: '3', placeholder: 'GITHUB_TOKEN=ghp_…', spellcheck: 'false' }, kvText(c.env, '='));
  const cwd = h('input', { class: 'mono', value: c.cwd || '', placeholder: 'Optional', spellcheck: 'false' });
  const url = h('input', { class: 'mono', value: c.url || '', placeholder: 'https://example.com/mcp', spellcheck: 'false' });
  const headers = h('textarea', { class: 'mono', rows: '3', placeholder: 'Authorization: Bearer …', spellcheck: 'false' }, kvText(c.headers, ': '));
  const stdioBox = h('div', {},
    h('div', { class: 'field' }, h('label', {}, 'Command'), command, h('div', { class: 'help' }, 'The program and its arguments, as you would type them in a terminal.')),
    h('div', { class: 'field' }, h('label', {}, 'Environment variables'), env, h('div', { class: 'help' }, 'One KEY=value per line, e.g. API tokens the server needs.')),
    h('div', { class: 'field' }, h('label', {}, 'Working folder'), folderField(cwd)));
  const httpBox = h('div', {},
    h('div', { class: 'field' }, h('label', {}, 'URL'), url, h('div', { class: 'help' }, 'The server\'s Streamable HTTP endpoint.')),
    h('div', { class: 'field' }, h('label', {}, 'Headers'), headers, h('div', { class: 'help' }, 'One Name: value per line, e.g. an Authorization header.')));
  const seg = h('div', { class: 'seg' });
  const setKind = (k) => {
    kind = k;
    stdioBox.hidden = k !== 'stdio';
    httpBox.hidden = k !== 'http';
    for (const b of seg.children) b.classList.toggle('on', b.dataset.k === k);
  };
  seg.append(
    h('button', { type: 'button', 'data-k': 'stdio', onclick: () => setKind('stdio') }, 'Local (stdio)'),
    h('button', { type: 'button', 'data-k': 'http', onclick: () => setKind('http') }, 'Remote (HTTP)'));
  setKind(kind);
  // A field nobody touched keeps its value as it is: writing it out and reading it
  // back would cut a value with line breaks (a private key in env) at the first one.
  const before = [command.value, env.value, headers.value];
  const m = modal(s ? 'Edit MCP server' : 'Add MCP server', h('form', { onsubmit: async (e) => {
    e.preventDefault();
    const n = name.value.trim();
    if (!s && (S.mcp || []).some((x) => x.name === n)) { toast(`A server named ${n} already exists`, true); return; }
    const cfg = { disabled: !!c.disabled, disabledTools: c.disabledTools || [] };
    if (kind === 'stdio') {
      const words = c.command && command.value === before[0] ? [c.command, ...(c.args || [])] : splitArgs(command.value.trim());
      Object.assign(cfg, { command: words[0] || '', args: words.slice(1), env: env.value === before[1] ? c.env || {} : kvParse(env.value, '='), cwd: cwd.value.trim() || undefined });
    } else {
      Object.assign(cfg, { type: 'http', url: url.value.trim(), headers: headers.value === before[2] ? c.headers || {} : kvParse(headers.value, ':') });
    }
    try {
      const nv = await api('/api/mcp/servers/' + encodeURIComponent(n), { method: 'PUT', body: { config: cfg, previous: s ? s.name : null } });
      m.close();
      toast(s ? 'Server saved' : `Added ${n}`);
      after(nv);
    } catch (err) { toast(err.message, true); }
  } },
  h('div', { class: 'field' }, h('label', {}, 'Name'), name, h('div', { class: 'help' }, 'Its tools appear as name · tool. Letters, digits, - and _.')),
  h('div', { class: 'field' }, h('label', {}, 'Type'), seg),
  stdioBox, httpBox,
  h('div', { class: 'modal-actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
    h('button', { type: 'submit', class: 'btn primary' }, s ? 'Save' : 'Add server'))));
  setTimeout(() => (s ? command : name).focus(), 30);
}

function importMcp(after) {
  const ta = h('textarea', { class: 'st-textarea mono', rows: '12', spellcheck: 'false', placeholder: '{\n  "mcpServers": {\n    "filesystem": {\n      "command": "npx",\n      "args": ["-y", "@modelcontextprotocol/server-filesystem", "C:\\\\Users\\\\me\\\\Documents"]\n    }\n  }\n}' });
  const m = modal('Paste MCP config', h('form', { onsubmit: async (e) => {
    e.preventDefault();
    try {
      const nv = await api('/api/mcp/import', { method: 'POST', body: { json: ta.value } });
      m.close();
      toast('Servers added');
      after(nv);
    } catch (err) { toast(err.message, true); }
  } },
  h('div', { class: 'field' }, h('label', {}, 'JSON'), ta, h('div', { class: 'help' }, 'From claude_desktop_config.json, .mcp.json, Cursor or a server\'s README. Servers with the same name are replaced.')),
  h('div', { class: 'modal-actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => m.close() }, 'Cancel'),
    h('button', { type: 'submit', class: 'btn primary' }, 'Add servers'))));
  setTimeout(() => ta.focus(), 30);
}

// ------------------------------------------------------------------ models

async function refreshModels() {
  try { S.models = await api('/api/models'); } catch { S.models = []; }
  fillModelOptions();
}

function fillModelOptions() {
  const hidden = new Set(S.ui.hidden_models || []);
  const dl = $('#model-options');
  dl.innerHTML = '';
  for (const m of S.models) if (!hidden.has(m.id)) dl.append(h('option', { value: m.id }, m.kind === 'alias' ? m.label : m.provider));
  renderStatus();
}

function updateHint() {
  $('#send').title = S.ui.ctrl_enter ? 'Send (Ctrl+Enter · Enter for a new line)' : 'Send (Enter · Shift+Enter for a new line)';
}

// ------------------------------------------------------------------ boot

function route() {
  const hash = location.hash;
  let m;
  if ((m = hash.match(/^#\/c\/([\w-]+)/))) { if (!S.chat || S.chat.id !== m[1] || !S.items.length || S.view !== 'chat') openChat(m[1]); }
  else if (hash.startsWith('#/projects')) showProjects();
  else if ((m = hash.match(/^#\/planner\/item\/(\w+)/))) showPlannerItem(m[1]);
  else if ((m = hash.match(/^#\/planner(?:\/(list|board|calendar|trash))?/))) showPlanner(m[1] || 'today');
  else if ((m = hash.match(/^#\/p\/([\w-]+)/))) openProject(m[1]);
  else if ((m = hash.match(/^#\/w\/([\w-]+)(?:\/([\w-]+))?/))) showWorkspace(m[1], m[2]);
  else if (S.chat || S.view !== 'chat' || S.draft.project) newChat();
  if (innerWidth <= 860 && !S.keepSidebar) document.body.classList.add('sb-closed');
  S.keepSidebar = false;
  if (!panelFits()) showPanel(false);
}

// Desktop app (noesys app on Windows): the OS title bar is off, so the header
// carries the Minimize / Maximize / Close buttons and doubles as the drag
// handle. Messages go to the Rust side through `window.ipc.postMessage`.
function initDesktopWindow() {
  if (!window.__NOESYS_DESKTOP__) return;
  document.documentElement.classList.add('desktop');
  const ipc = (msg) => { if (window.ipc) window.ipc.postMessage(msg); };

  const controls = $('#win-controls');
  if (controls) controls.hidden = false;

  const setMaximized = (on) => {
    document.documentElement.classList.toggle('win-max', !!on);
    const b = $('#win-max');
    if (!b) return;
    const label = on ? 'Restore' : 'Maximize';
    b.title = label;
    b.setAttribute('aria-label', label);
  };
  // Called by the Rust side when the OS maximizes or restores the window.
  window.__noesysWindowState = setMaximized;
  setMaximized(!!window.__NOESYS_WINDOW_MAXIMIZED__);

  $('#win-min').onclick = () => ipc('minimize');
  $('#win-max').onclick = () => ipc('toggle-maximize');
  $('#win-close').onclick = () => ipc('close');

  // Empty space in the header and sidebar top drags the window; a double-click
  // there toggles maximize. Interactive children keep their normal clicks.
  const NO_DRAG = 'button, a, input, select, textarea, label, [role="tab"], [role="button"], [contenteditable="true"], [data-no-drag]';
  let lastToggle = 0;
  const toggleMaximize = () => {
    const now = Date.now();
    if (now - lastToggle < 400) return; // mousedown + dblclick both firing
    lastToggle = now;
    ipc('toggle-maximize');
  };
  for (const region of document.querySelectorAll('[data-drag-region]')) {
    region.addEventListener('mousedown', (e) => {
      if (e.button !== 0 || e.target.closest(NO_DRAG)) return;
      e.preventDefault();
      if (e.detail >= 2) toggleMaximize();
      else ipc('drag');
    });
    region.addEventListener('dblclick', (e) => {
      if (e.target.closest(NO_DRAG)) return;
      toggleMaximize();
    });
  }
}

function bind() {
  $('#new-chat').onclick = newChat;
  // In a browser these keys are for its own tabs.
  [...$('#sides').children].forEach((b, i) => {
    b.title = SIDES[b.dataset.side].what + (window.__NOESYS_DESKTOP__ ? ` (Ctrl+${i + 1})` : '');
    b.onclick = () => goSide(b.dataset.side);
  });
  $('#collapse').onclick = () => document.body.classList.add('sb-closed');
  $('#expand').onclick = () => document.body.classList.remove('sb-closed');
  $('#panel-btn').onclick = () => showPanel(!panelOpen());
  PANEL_WIDE.addEventListener('change', fitPanel);
  $('#scrim').onclick = () => document.body.classList.add('sb-closed');
  $('#user-btn').onclick = (e) => userMenu(e.currentTarget);
  let searchTimer;
  $('#search').oninput = (e) => { clearTimeout(searchTimer); searchTimer = setTimeout(() => { S.search = e.target.value.trim(); loadChats(); }, 200); };

  $('#set-default').onclick = async () => {
    const model = current().model;
    try {
      await api('/api/settings', { method: 'PUT', body: { model } });
      S.info = await api('/api/info');
      useDefaultModel();
      renderHeader();
      toast(`${model} is now the default model`);
    } catch (e) { toast(e.message, true); }
  };
  $('#chat-menu').onclick = (e) => S.chat && chatMenu(e.currentTarget, S.chat);

  // Anywhere else the browser would open the file in place of Noesys.
  for (const type of ['dragover', 'drop']) window.addEventListener(type, (e) => { if (hasFiles(e)) e.preventDefault(); });

  document.addEventListener('click', (e) => {
    const b = e.target.closest('[data-copy-code]');
    if (b) copyText(b.closest('.code').querySelector('pre').textContent, null);
  });
  document.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    const k = (e.key || '').toLowerCase(); // autofill sends key events without a key
    if (mod && !e.shiftKey && !e.altKey && k === 'n') { e.preventDefault(); newChat(); }
    if (mod && !e.shiftKey && !e.altKey && k === 'k') {
      e.preventDefault();
      document.body.classList.remove('sb-closed');
      const s = $('#search');
      if (s) { s.focus(); s.select(); }
    }
    if (window.__NOESYS_DESKTOP__ && mod && !e.shiftKey && !e.altKey && (k === '1' || k === '2')) { e.preventDefault(); goSide(k === '1' ? 'chat' : 'agent'); }
    if (mod && e.shiftKey && !e.altKey && k === 'p') { e.preventDefault(); location.hash = '#/projects'; }
    if (mod && e.shiftKey && !e.altKey && k === 'o') { e.preventDefault(); newChat(); }
    if (mod && e.shiftKey && !e.altKey && k === 's') { e.preventDefault(); document.body.classList.toggle('sb-closed'); }
    if (mod && e.shiftKey && !e.altKey && k === 'e' && S.view === 'chat') { e.preventDefault(); showPanel(!panelOpen()); }
    // While an input method is composing, Esc only takes back what it is composing.
    if (e.key === 'Escape' && !e.isComposing) {
      const top = $('#modal-root').lastElementChild;
      if (menuOpen()) closeMenu();
      else if (top) { if (top.closeModal) top.closeModal(); }
      else if (e.target.id === 'search' && e.target.value) return; // Esc empties the search box
      else if (plClose()) return;
      else if (S.view === 'workspace') wkStop();
      else if (!$('#stop').hidden) $('#stop').click();
    }
  });
  window.addEventListener('hashchange', route);
  matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => { if (S.ui.theme === 'system') setTheme('system'); });
}

// ------------------------------------------------------------------ spending

/// Say above the message box, and above the windows of the sessions, that the monthly limit is reached.
function showBudget(s) {
  for (const el of [$('#budget'), $('#wk-budget')]) {
    if (!el) continue;
    el.hidden = !(s && s.over);
    if (el.hidden) continue;
    el.className = s.stop ? 'stop' : '';
    el.textContent = s.problem || `Monthly spending limit reached: about ${money(s.spent)} of ${money(s.dollars)}.` + (s.stop ? ' New messages are refused. Click to change the limit.' : '');
    el.onclick = () => openSettings('spending');
  }
}

let budgetAsked = 0;
async function refreshBudget() {
  const mine = ++budgetAsked;
  let s;
  // A limit that can't be read stops everything, so say that too.
  try { s = await api('/api/spending/limit'); } catch (e) { s = { over: /spending limit/.test(e.message), stop: true, problem: e.message }; }
  if (mine === budgetAsked) showBudget(s);
}

const monthName = (m) => new Date(+m.slice(0, 4), +m.slice(5) - 1, 1).toLocaleDateString(undefined, { month: 'long', year: 'numeric' });

async function spendingTab(el, m, month = '') {
  let v, limit = null, problem = '';
  try { v = await api('/api/spending?month=' + month); } catch (e) { el.replaceChildren(h('div', { class: 'error-box' }, e.message)); return; }
  try { limit = await api('/api/spending/limit'); } catch (e) { problem = e.message; }
  const again = () => spendingTab(el, m, v.month);
  const i = v.months.indexOf(v.month);
  const step = (icon, label, to) => h('button', { class: 'icon-btn sm', type: 'button', title: label, 'aria-label': label, disabled: !v.months[to], html: icon, onclick: () => spendingTab(el, m, v.months[to]) });
  const select = selectEl(v.month, v.months.map((x) => [x, monthName(x)]), (x) => spendingTab(el, m, x));
  select.setAttribute('aria-label', 'Month');

  const { total } = v;
  const missing = [
    total.unpriced ? `${plural(total.unpriced, 'call')} had no known price, so the real total is higher.` : '',
    total.uncounted ? `${plural(total.uncounted, 'call')} ended without a token count (stopped or cut off, or the provider doesn't report it), so ${total.uncounted === 1 ? 'its cost is' : 'their costs are'} not known.` : '',
  ].filter(Boolean);

  // --- the limit: saved at once
  const save = async (dollars, stop) => {
    try {
      limit = await api('/api/spending/limit', { method: 'PUT', body: { dollars, stop } });
      showBudget(limit);
    } catch (e) { toast(e.message, true); }
    if (el.isConnected) again();
  };
  const amount = h('input', { class: 'st-input usd', value: limit ? limit.dollars : '', placeholder: 'No limit', 'aria-label': 'Monthly limit in dollars', inputmode: 'decimal', autocomplete: 'off' });
  const what = selectEl(limit && limit.stop ? 'stop' : 'warn', [['warn', 'Warn'], ['stop', 'Stop']], () => { if (limit) save(limit.dollars, what.value === 'stop'); });
  what.setAttribute('aria-label', 'When the limit is reached');
  amount.onchange = () => {
    // "1,000" is a thousand, "2,50" two and a half.
    const written = amount.value.trim().replace(/^\$/, '');
    const text = /^[1-9]\d{0,2}(,\d{3})+(\.\d*)?$/.test(written) ? written.replace(/,/g, '') : written.replace(',', '.');
    const n = Number(text);
    if (text && !(n > 0)) { toast('Write the limit as a number of dollars, such as 20', true); amount.value = limit ? limit.dollars : ''; return; }
    save(text ? n : null, what.value === 'stop');
  };

  // --- bars
  const models = Object.entries(v.models).sort(([, a], [, b]) => b.usd - a.usd || b.calls - a.calls);
  const most = Math.max(...models.map(([, s]) => s.usd), 0);
  const width = (part, all) => `width:${all > 0 ? Math.min(100, (part / all) * 100) : 0}%`;
  const askPrice = async (name) => {
    const text = await prompt2('Price of ' + shortModel(name), 'Dollars per million input and output tokens', '', 'Two numbers, such as 0.5 / 2. Counts from the next call on.');
    if (text == null) return;
    const [input, output, more] = text.split(/[\s/;]+/).filter(Boolean).map((x) => Number(x.replace(/^\$/, '').replace(',', '.')));
    if (!(input >= 0 && output >= 0) || more !== undefined) { toast('Write two numbers, such as 0.5 / 2', true); return; }
    try { await api('/api/settings', { method: 'PUT', body: { prices: { [name]: { input, output } } } }); toast('Price saved'); } catch (e) { toast(e.message, true); }
    if (el.isConnected) again();
  };
  const modelRow = ([name, s]) => {
    const t = s.tokens, unknown = s.unpriced + s.uncounted;
    return h('div', { class: 'sp-model' },
      h('div', { class: 'top' }, h('span', { class: 'name', title: name }, name),
        s.unpriced && !v.priced.includes(name) ? h('button', { class: 'pill-btn', type: 'button', onclick: () => askPrice(name) }, 'Set price') : null,
        h('span', { class: 'usd' }, unknown === s.calls ? 'unknown' : money(s.usd))),
      h('div', { class: 'sp-bar' }, h('i', { style: width(s.usd, most) })),
      h('div', { class: 'st-help' }, [plural(s.calls, 'call'), `${fmtN(t.input_tokens)} tokens in${t.cache_read_tokens ? ` (${fmtN(t.cache_read_tokens)} from the cache)` : ''}`, `${fmtN(t.output_tokens)} out`, unknown ? `${unknown} not in the amount` : ''].filter(Boolean).join(' · ')));
  };
  const count = new Date(+v.month.slice(0, 4), +v.month.slice(5), 0).getDate();
  const days = Array.from({ length: count }, (_, k) => {
    const date = `${v.month}-${String(k + 1).padStart(2, '0')}`;
    return { n: k + 1, date, ...(v.days[date] || { usd: 0, calls: 0 }) };
  });
  const top = Math.max(...days.map((d) => d.usd));
  const dayBar = (d) => {
    const label = `${new Date(d.date + 'T12:00').toLocaleDateString(undefined, { day: 'numeric', month: 'short' })}: ${money(d.usd)}, ${plural(d.calls, 'call')}`;
    return h('div', { class: 'sp-day', role: 'listitem', title: label, 'aria-label': label }, d.usd > 0 ? h('i', { style: `height:${Math.max(2, (d.usd / top) * 100)}%` }) : null);
  };

  el.replaceChildren(
    section(null,
      h('div', { class: 'st-row' }, select, h('span', {}, step(ICON.left, 'Earlier month', i + 1), step(ICON.chev, 'Later month', i - 1))),
      h('div', { class: 'sp-total' }, 'about ' + money(total.usd)),
      h('div', { class: 'st-help' }, `Estimated, ${plural(total.calls, 'model call')}`),
      ...missing.map((t) => h('div', { class: 'st-help sp-missing' }, t))),
    hr(),
    section('Monthly Limit',
      problem ? h('div', { class: 'error-box' }, problem) : null,
      row('Limit in dollars', amount),
      row('When it is reached', what, 'Warn shows a line above the message box. Stop refuses new messages until you raise the limit or the month ends; a running reply stops before its next step and keeps what it has done.'),
      limit ? h('div', {}, h('div', { class: 'sp-bar' + (limit.over ? (limit.stop ? ' stop' : ' warn') : '') }, h('i', { style: width(limit.spent, limit.dollars) })),
        h('div', { class: 'st-help' }, `About ${money(limit.spent)} of ${money(limit.dollars)} this month${limit.over ? ': limit reached' : ''}. Calls without a known price don't count.`)) : null),
    hr(),
    section('By Day', total.usd > 0 ? h('div', {},
      h('div', { class: 'st-help' }, `Most in one day: ${money(top)}`),
      h('div', { class: 'sp-days', role: 'list' }, days.map(dayBar)),
      h('div', { class: 'sp-axis', 'aria-hidden': 'true' }, days.map((d) => h('span', {}, d.n === 1 || (d.n % 5 === 0 && d.n < count - 2) || d.n === count ? String(d.n) : '')))) : h('div', { class: 'st-help' }, 'Nothing to show for this month.')),
    hr(),
    section('By Model', models.length ? h('div', {}, models.map(modelRow)) : h('div', { class: 'st-help' }, 'No model calls this month.')),
    hr(),
    h('div', { class: 'st-help' }, 'All amounts are estimates: the tokens the provider reported, at the list price or the price you set, when the call was made. Your provider\'s bill is what counts. Generated images are not included: Noesys can\'t price them. '
      + 'Counts chats, Climb, sub-agents, summaries, titles, the terminal and the API. Deleting chats doesn\'t change it. Kept in ~/.noesys/usage, without any message text.'));
}

async function boot() {
  if (innerWidth <= 860) document.body.classList.add('sb-closed');
  S.ui = { ...UI_DEFAULTS, theme: localStorage.getItem('noesys.theme') || 'dark' };
  setTheme(S.ui.theme);
  bind();
  teMake();
  brMake();
  initDesktopWindow();
  try { S.info = await api('/api/info'); } catch (e) { toast('Cannot reach Noesys: ' + e.message, true); return; }
  if (S.info.auth_required && !S.token) await askToken();
  try { S.ui = { ...S.ui, ...(await api('/api/ui-settings')) }; } catch { /* keep defaults */ }
  applyUi();
  brStart();
  teStart();
  refreshBudget();
  // A name set before profiles existed counts as a profile.
  if (!S.ui.profile_done && (!S.ui.name || S.ui.name === 'User')) await showWelcome();
  updateHint();
  S.side = sideOf(savedDraft());
  try { S.foldersShut = new Set(JSON.parse(localStorage.getItem('noesys.folders')) || []); } catch { /* all open */ }
  await lastFolder();
  useSide(S.side);
  resetDraft();
  renderHeader();
  // Open a linked chat or project right away instead of flashing the new-chat screen first.
  if (!/^#\/(c|p|w|projects|planner)/.test(location.hash)) renderThread();
  if (panelFits()) fitPanel();
  const lists = Promise.all([loadChats(), refreshModels(), loadProjects()]);
  route();
  await lists;
  if (S.view === 'planner') drawPlanner(); // now with the names of the projects; not in the middle of a click
  if (S.view === 'workspace') { renderHeader(); return; }
  autoGrow();
  if (document.activeElement === document.body) $('#input').focus(); // or the user is somewhere already
}

boot();
