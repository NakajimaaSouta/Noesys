// The tabs of the built-in browser, in a line with the buttons of the window. Empty room in it moves
// the window.

const BR_HIDE = '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="M15 4v16"/></svg>';
const BR_LARGE = '<svg viewBox="0 0 24 24"><path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7"/></svg>';
const BR_SMALL = '<svg viewBox="0 0 24 24"><path d="M20 10h-6V4M14 10l6-6M4 14h6v6M10 14l-6 6"/></svg>';

const brBtn = (icon, title, run, more = {}) => h('button', { type: 'button', class: 'icon-btn sm', html: icon, title, 'aria-label': title, onclick: run, ...more });

function brMakeStrip() {
  BR.list = h('div', { class: 'br-tabs', role: 'tablist', 'aria-label': 'Tabs' });
  // A wheel turns up and down, the tabs go left and right.
  BR.list.addEventListener('wheel', (e) => { if (!e.shiftKey && !e.deltaX) { BR.list.scrollLeft += e.deltaY; e.preventDefault(); } }, { passive: false });
  BR.list.addEventListener('keydown', (e) => {
    const i = BR.tabs.findIndex((t) => t.id === BR.active);
    const to = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: BR.tabs.length - 1 }[e.key];
    if (e.ctrlKey || e.altKey || e.metaKey || e.target.getAttribute('role') !== 'tab') return;
    if (e.key === 'Delete') { e.preventDefault(); brSay('close', { tab: BR.active }); }
    if (!BR.tabs[to]) return;
    e.preventDefault();
    BR.follow = true; // the keyboard goes along to the next tab
    brSay('select', { tab: BR.tabs[to].id });
  });
  BR.size = brBtn(BR_LARGE, 'Over the whole window', () => brWide(!BR.wide));
  return (BR.strip = h('div', { class: 'br-strip', 'data-drag-region': true }, BR.list,
    brBtn(ICON.plus, 'New tab (Ctrl+T)', brNew), h('span', { class: 'spacer' }),
    BR.size, brBtn(BR_HIDE, 'Close the browser (Ctrl+Shift+B)', () => brShow(false))));
}

const brTitle = (t) => (t.url ? t.title || brShort(t.url) : 'New tab');

function brDrawTabs() {
  if (!BR.open) return;
  const there = new Map([...BR.list.children].map((el) => [+el.dataset.tab, el]));
  BR.tabs.forEach((t, i) => {
    const el = there.get(t.id) || brMakeTab(t.id);
    there.delete(t.id);
    if (BR.list.children[i] !== el) BR.list.insertBefore(el, BR.list.children[i] || null);
    const on = t.id === BR.active, title = brTitle(t);
    el.className = 'br-tab' + (on ? ' on' : '') + (t.chat ? ' helper' : '') + (t.busy ? ' busy' : '');
    el.setAttribute('aria-selected', String(on));
    el.tabIndex = on ? 0 : -1;
    el.title = title + (t.url ? '\n' + brShort(t.url) : '') + (t.chat ? (t.lent ? '\nThe assistant may use this tab' : '\nThe assistant\'s tab') : '');
    const icon = BR.icons.get(t.id);
    const kind = t.loading ? 'spin' : t.dead ? 'warn' : icon && t.url ? 'own' : t.url ? 'globe' : 'compass';
    const pic = el.querySelector('.br-pic');
    if (pic.dataset.kind !== kind || (kind === 'own' && pic.firstChild.src !== icon)) {
      pic.dataset.kind = kind;
      pic.replaceChildren(kind === 'own' ? h('img', { src: icon, alt: '' }) : h('span', { html: ICON[kind] }));
    }
    el.querySelector('.br-name').textContent = title;
    const sound = el.querySelector('.br-sound');
    sound.hidden = !t.audio && !t.muted;
    if (!sound.hidden) { sound.innerHTML = t.muted ? ICON.mute : ICON.sound; sound.title = t.muted ? 'Unmute' : 'Mute'; sound.setAttribute('aria-label', sound.title); }
  });
  for (const el of there.values()) el.remove();
  const now = BR.list.querySelector('.on');
  if (now && BR.seen !== BR.active) { BR.seen = BR.active; now.scrollIntoView({ block: 'nearest', inline: 'nearest' }); }
  if (BR.follow && now) { BR.follow = false; now.focus(); }
}

function brMakeTab(id) {
  const close = h('button', { type: 'button', class: 'br-x', html: ICON.x, title: 'Close (Ctrl+W)', 'aria-label': 'Close the tab', tabindex: -1, onclick: (e) => { e.stopPropagation(); brSay('close', { tab: id }); } });
  const sound = h('button', { type: 'button', class: 'br-sound', tabindex: -1, onclick: (e) => { e.stopPropagation(); const t = brTab(id); if (t) brSay('mute', { tab: id, on: !t.muted }); } });
  const el = h('div', { class: 'br-tab', role: 'tab', 'data-tab': id }, h('span', { class: 'br-pic' }, ''), h('span', { class: 'br-name' }), sound, close);
  el.addEventListener('pointerdown', (e) => { if (e.button === 0 && !e.target.closest('button')) brPull(e, el, id); });
  el.addEventListener('mousedown', (e) => { if (e.button === 1) e.preventDefault(); }); // no scrolling with the wheel button
  el.addEventListener('auxclick', (e) => { if (e.button === 1) { e.preventDefault(); brSay('close', { tab: id }); } });
  el.addEventListener('contextmenu', (e) => { e.preventDefault(); brTabMenu(el, id); });
  return el;
}

/// Select a tab, and take it to another place when it is pulled.
function brPull(e, el, id) {
  BR.page = '';
  if (id === BR.active) brDraw(); else brSay('select', { tab: id });
  const from = e.clientX;
  let at = from, pulled = false;
  const scale = el.getBoundingClientRect().width / el.offsetWidth || 1;
  el.setPointerCapture(e.pointerId);
  const move = (ev) => {
    if (!pulled && Math.abs(ev.clientX - from) < 6) return;
    pulled = true;
    el.classList.add('pulled');
    // Past the middle of its neighbour it takes that one's place.
    const i = BR.tabs.findIndex((t) => t.id === id), step = ev.clientX > at ? 1 : -1, other = BR.list.querySelector(`[data-tab="${BR.tabs[i + step]?.id}"]`);
    if (other) {
      const o = other.getBoundingClientRect(), mine = el.getBoundingClientRect();
      const past = step > 0 ? mine.right > o.left + o.width / 2 : mine.left < o.left + o.width / 2;
      if (past) {
        BR.tabs.splice(i + step, 0, ...BR.tabs.splice(i, 1));
        brSay('move', { tab: id, to: i + step });
        brDrawTabs();
        el.classList.add('pulled');
        at += step * o.width;
      }
    }
    el.style.transform = `translateX(${(ev.clientX - at) / scale}px)`;
  };
  const end = () => {
    el.removeEventListener('pointermove', move);
    el.removeEventListener('lostpointercapture', end);
    el.classList.remove('pulled');
    el.style.transform = '';
  };
  el.addEventListener('pointermove', move);
  el.addEventListener('lostpointercapture', end);
}

function brTabMenu(el, id) {
  const t = brTab(id);
  if (!t) return;
  menu(el, [
    { label: 'New tab', icon: ICON.plus, run: () => { brSay('new'); brShow(true, false); } },
    t.url && { label: 'Reload', icon: ICON.redo, run: () => brReload(false, id) },
    t.url && { label: 'Duplicate', icon: ICON.copy, run: () => brSay('copy', { tab: id }) },
    t.url && { label: t.muted ? 'Unmute' : 'Mute', icon: t.muted ? ICON.sound : ICON.mute, run: () => brSay('mute', { tab: id, on: !t.muted }) },
    t.lent && { label: 'Take it back from the assistant', icon: ICON.shield, run: () => brSay('unlend', { tab: id }) },
    { sep: true },
    { label: 'Close', icon: ICON.x, run: () => brSay('close', { tab: id }) },
    BR.tabs.length > 1 && { label: 'Close the others', icon: ICON.x, run: () => brSay('only', { tab: id }) },
    BR.closed && { label: 'Reopen the closed tab', icon: ICON.undo, run: () => brSay('reopen') },
  ].filter(Boolean));
}
