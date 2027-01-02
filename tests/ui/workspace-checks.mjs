// Checks of the page with several sessions side by side: that they stay apart, how their windows
// stand, the dock, the notices, and that nothing is left behind. What the server does for it is
// checked in session-checks.mjs. Functions given to `page.run` see the page's globals (`WK`,
// `wkNow`, ...), the helpers `T` of browser.mjs and those of `helpers` below.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { once, steps } from './server-checks.mjs';

const { deepEqual, equal, ok, match } = assert;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// Runs inside the page. Sessions go by their names here.
function helpers() {
  window.chat = (name) => WK.sessions.find((s) => s.name === name).chat;
  window.win = (name) => WK.wins.get(chat(name));
  window.tab = (name) => wkDockButton(chat(name));
  window.stateOf = (name) => wkSession(chat(name)).status;
  window.reads = (name) => win(name).$('#thread').innerText;
  /// The windows that can be seen, from the left and from the top.
  window.windows = () => [...document.querySelectorAll('.wk-win')].filter((e) => e.checkVisibility({ visibilityProperty: true })).map((e) => {
    const r = e.getBoundingClientRect(), desk = wkDesk.getBoundingClientRect();
    return { name: e.querySelector('.wk-name').textContent, x: r.left - desk.left, y: r.top - desk.top, w: r.width, h: r.height };
  }).sort((a, b) => a.x - b.x || a.y - b.y);
  window.names = () => windows().map((w) => w.name);
  /// Write into the window of a session and send it, like a user would.
  window.say = async (name, text) => {
    const w = win(name);
    if (!w.seen) wkActivate(w.chat);
    await T.until(() => w.view && !w.loading && !w.state.busy, 'the window of ' + name);
    w.$('#input').value = text;
    w.$('#composer').requestSubmit();
    await T.until(() => w.state.busy, 'the message to ' + name);
  };
  window.ended = (name) => T.until(() => !['running', 'waiting'].includes(stateOf(name)) && (!win(name).view || !win(name).state.busy), 'the reply of ' + name, 12000);
  /// Until nothing moves any more. What is done at the end of a movement comes a moment after it.
  window.still = async () => { await T.until(() => !document.getAnimations().some((a) => a.effect?.target?.closest?.('.wk-win') && a.playState === 'running' && a.effect.getTiming().iterations === 1) && !document.querySelector('.wk-win.leaving:not([hidden])'), 'the windows to stand still'); await T.sleep(40); };
  window.moved = async (run) => { run(); await T.sleep(40); await still(); };
}

/// Make a project with sessions of these names and open it.
async function team(page, names, { width = 1440, height = 900, cwd = '', permission_mode = 'ask' } = {}) {
  await page.size(width, height);
  await page.run(helpers);
  return page.run(async (names, cwd, permission_mode) => {
    const p = await api('/api/projects', { method: 'POST', body: { name: 'Shop', cwd } });
    await loadProjects();
    for (const title of names) await api(`/api/projects/${p.id}/sessions`, { method: 'POST', body: { title, permission_mode } });
    location.hash = '#/w/' + p.id;
    await T.until(() => WK.id === p.id && WK.ready && WK.sessions.length === names.length, 'the sessions');
    if (names.length) await T.until(() => WK.wins.get(wkNow.active)?.view && !WK.wins.get(wkNow.active).loading, 'the first window');
    await still();
    return p.id;
  }, names, cwd, permission_mode);
}

/// A folder for a project, beside the common one.
function folder(ws, name, files = {}) {
  const cwd = path.join(path.dirname(ws), 'projects', name);
  fs.mkdirSync(cwd, { recursive: true });
  for (const [file, text] of Object.entries(files)) fs.writeFileSync(path.join(cwd, file), text);
  return cwd;
}

/// Load the page again, with its sessions.
async function again(page, id) {
  await page.load('#/w/' + id);
  await page.run(helpers);
  await page.run(async () => {
    await T.until(() => WK.ready && wkNow.active && WK.wins.get(wkNow.active).view && !WK.wins.get(wkNow.active).loading, 'the sessions after a reload');
    await still();
  });
}

const mouse = (page, type, [x, y], more = {}) => page.cdp('Input.dispatchMouseEvent', { type, x, y, button: 'left', buttons: type === 'mouseReleased' ? 0 : 1, clickCount: 1, ...more });

/// Drag with the real mouse, through the points in between.
async function drag(page, from, to, { before = async () => {} } = {}) {
  await mouse(page, 'mouseMoved', from, { button: 'none', buttons: 0 });
  await mouse(page, 'mousePressed', from);
  for (let k = 1; k <= 8; k++) await mouse(page, 'mouseMoved', [from[0] + ((to[0] - from[0]) * k) / 8, from[1] + ((to[1] - from[1]) * k) / 8]);
  await sleep(60);
  await before();
  await mouse(page, 'mouseReleased', to);
  await sleep(60);
  await page.run(() => still());
}

const KEYS = { Escape: 27, Enter: 13, Tab: 9, ArrowUp: 38, ArrowDown: 40, ArrowLeft: 37, ArrowRight: 39, F2: 113 };

/// Press a real key: 'Alt+2', 'Ctrl+Shift+E', 'Escape'.
async function press(page, keys) {
  const parts = keys.split('+'), key = parts.pop();
  const modifiers = (parts.includes('Alt') ? 1 : 0) + (parts.includes('Ctrl') ? 2 : 0) + (parts.includes('Shift') ? 8 : 0);
  const code = /^\d$/.test(key) ? 'Digit' + key : /^[A-Z]$/.test(key) ? 'Key' + key : key;
  const event = { key: key.length === 1 ? key.toLowerCase() : key, code, windowsVirtualKeyCode: KEYS[key] || key.charCodeAt(0), modifiers };
  await page.cdp('Input.dispatchKeyEvent', { type: 'keyDown', ...event, ...(key === 'Enter' ? { text: '\r' } : {}) });
  await page.cdp('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
  await sleep(30);
}

/// Runs inside the page: counts the notes that are played, in place of the loudspeaker.
function listen() {
  window.notes = [];
  const node = () => ({ connect: (x) => x });
  window.AudioContext = class {
    state = 'running'; currentTime = 0; destination = {};
    createOscillator() { const o = { ...node(), frequency: {}, start: () => notes.push(o.frequency.value), stop() {} }; return o; }
    createGain() { return { ...node(), gain: { setValueAtTime() {}, linearRampToValueAtTime() {}, exponentialRampToValueAtTime() {} } }; }
    async resume() {} async suspend() {}
  };
}

export const workspaceChecks = {
  async 'Sessions: they answer at the same time, and each only in its own window'({ page, api }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const r = await page.run(async () => {
      await say('Main', '#slow 40');
      await say('Frontend', '#slow 25');
      await say('Backend', '#md **Only** the backend');
      await T.until(() => /w1/.test(reads('Main')) && /w1/.test(reads('Frontend')), 'both to write');
      const together = WK.sessions.filter((s) => s.status === 'running').length;
      const early = reads('Main');
      // The rest of the app is there meanwhile, and nothing of this gets into the single chat.
      location.hash = '#/';
      await T.sleep(400);
      const single = [S.items.length, S.busy, $('#thread').innerText.includes('w1')];
      location.hash = '#/w/' + WK.id;
      await Promise.all(['Main', 'Frontend', 'Backend'].map(ended));
      await T.sleep(100);
      const words = (name) => win(name).$('#thread').querySelector('.msg.assistant .md').innerText.trim();
      return { together, partly: /w0/.test(early) && !/w39/.test(early), single, main: words('Main'), front: words('Frontend'), back: words('Backend'), chats: WK.sessions.map((s) => s.chat) };
    });
    ok(r.together >= 2, `only ${r.together} at once`);
    const words = (n) => Array.from({ length: n }, (_, k) => 'w' + k).join(' ');
    deepEqual([r.partly, r.single, r.main, r.front, r.back], [true, [0, false, false], words(40), words(25), 'Only the backend']);
    // On the disk as well.
    for (const [k, said] of ['#slow 40', '#slow 25', '#md **Only** the backend'].entries()) {
      deepEqual((await api.call('/api/chats/' + r.chats[k])).value.items.filter((i) => i.role === 'user').map((i) => i.text), [said]);
    }
  },

  async 'Sessions: the windows fill the room, from one to six of them'({ page }) {
    await team(page, ['Main', 'Two', 'Three', 'Four', 'Five', 'Six'], { width: 1700, height: 1000 });
    const r = await page.run(async () => {
      const all = WK.sessions.map((s) => s.chat), shapes = {};
      for (let n = 1; n <= 6; n++) {
        WK.small = new Set(all.slice(n));
        WK.used = [...all];
        await moved(() => wkArrange());
        const list = windows(), over = list.some((a, i) => list.some((b, k) => k > i && a.x < b.x + b.w - 1 && b.x < a.x + a.w - 1 && a.y < b.y + b.h - 1 && b.y < a.y + a.h - 1));
        const inside = list.every((w) => w.x >= -1 && w.y >= -1 && w.x + w.w <= wkArea.w + 1 && w.y + w.h <= wkArea.h + 1);
        const filled = list.reduce((sum, w) => sum + w.w * w.h, 0) / (wkArea.w * wkArea.h);
        shapes[n] = [list.length, over, inside, filled > .96, [...new Set(list.map((w) => Math.round(w.y)))].length, wkNow.key];
      }
      const add = document.querySelector('.wk-new');
      add.click();
      await T.sleep(50);
      return { shapes, full: [add.getAttribute('aria-disabled'), add.title, add.innerText, !!document.querySelector('.wk-form'), $('#toast').textContent],
        refused: await api(`/api/projects/${WK.id}/sessions`, { method: 'POST', body: {} }).then(() => 0, (e) => e.status) };
    });
    // One: all of it. Two: halves. Three: a large one and two. Four: two by two. Five and six: two rows.
    deepEqual(r.shapes, { 1: [1, false, true, true, 1, 'c1'], 2: [2, false, true, true, 1, 'c1,1'], 3: [3, false, true, true, 2, 'c1,2'],
      4: [4, false, true, true, 2, 'c2,2'], 5: [5, false, true, true, 2, 'r3,2'], 6: [6, false, true, true, 2, 'r3,3'] });
    equal(r.full[0], 'true');
    for (const text of [r.full[1], r.full[4]]) match(text, /its 6 sessions\. Close one/);
    match(r.full[2], /6 of 6/);
    deepEqual([r.full[3], r.refused], [false, 409]);
  },

  async 'Sessions: minimize, restore and maximize with the mouse, while one goes on'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const states = async (run) => { await page.run(async () => { await T.sleep(40); await still(); }); return page.run(run); };
    await page.run(() => say('Frontend', '#slow 30'));
    await page.click(() => win('Frontend').bar.querySelector('.min'));
    // Its movement can be over some time before it is hidden: it must not show up again in between.
    equal(await page.run(async () => {
      const w = win('Backend');
      wkMinimize(w.chat);
      const { anim, el } = w;
      anim.onfinish = null; // as long as it takes
      await T.until(() => anim.playState === 'finished', 'the end of the movement');
      const seen = getComputedStyle(el).opacity;
      wkActivate(w.chat);
      await still();
      return seen + ' ' + getComputedStyle(el).opacity + ' ' + el.hidden;
    }), '0 1 false');
    await page.run(() => wkActivate(chat('Main')));
    const away = await states(() => ({ names: names(), open: tab('Frontend').parentElement.classList.contains('open'), says: tab('Frontend').innerText, active: wkSession(wkNow.active).name, hidden: win('Frontend').el.hidden }));
    deepEqual(away.names, ['Main', 'Backend']);
    deepEqual([away.open, away.hidden, away.active], [false, true, 'Main']);
    match(away.says, /Frontend\s+(Writing|Thinking|Working)/);
    // It ends in the dock: green, a notice, and the answer is there when the window opens.
    const done = await page.run(async () => {
      await ended('Frontend');
      await T.until(() => document.querySelector('.wk-notice'), 'the notice');
      return { dock: tab('Frontend').parentElement.classList.contains('done'), says: tab('Frontend').innerText, notice: document.querySelector('.wk-notice').innerText, focus: document.activeElement === win('Main').$('#input') };
    });
    deepEqual([done.dock, /Done/.test(done.says), /Frontend is done/.test(done.notice), done.focus], [true, true, true, true]);
    await page.click(() => tab('Frontend'));
    const back = await states(() => ({ names: names(), text: reads('Frontend').includes('w29'), status: stateOf('Frontend'), notices: document.querySelectorAll('.wk-notice:not(.gone)').length, focus: document.activeElement === win('Frontend').$('#input') }));
    deepEqual(back, { names: ['Main', 'Frontend', 'Backend'], text: true, status: 'idle', notices: 0, focus: true });
    // Maximized it fills the desk, and the others keep their places behind it.
    const before = await page.run(() => windows());
    await page.click(() => win('Frontend').bar.querySelector('.max'));
    const big = await states(() => ({ list: windows(), area: wkArea, inert: win('Main').el.inert }));
    deepEqual([big.list.map((w) => [w.name, Math.round(w.w), Math.round(w.h)]), big.inert], [[['Frontend', big.area.w, big.area.h]], true]);
    await page.click(() => tab('Main')); // like a task bar: the other one now
    deepEqual(await states(() => names()), ['Main']);
    await page.click(() => win('Main').bar.querySelector('.max'));
    deepEqual(await states(() => windows()), before);
    // A click on the active one in the dock minimizes it; when all are, the desk says so.
    for (let k = 0; k < 3; k++) await page.click(() => tab(wkSession(wkNow.active).name));
    const none = await states(() => ({ names: names(), text: document.querySelector('.wk-bare').innerText, sessions: WK.sessions.length }));
    deepEqual([none.names, /in the dock/.test(none.text), none.sessions], [[], true, 3]);
    await page.click(() => T.button('.wk-bare', 'Open the windows'));
    equal((await states(() => names())).length, 3);
  },

  async 'Sessions: windows, the bars between them and the dock are dragged with the mouse'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const point = async (what, name, dx, dy) => page.run((what, name, dx, dy) => {
      const el = { bar: () => win(name).bar, tab: () => tab(name), split: () => document.querySelector('.wk-split.' + name), win: () => win(name).el }[what]();
      const r = el.getBoundingClientRect();
      return [r.left + (dx ?? r.width / 2), r.top + (dy ?? r.height / 2)];
    }, what, name, dx, dy);
    // The bar in the middle: 150 pixels to the left, and the cursor stays in the message box.
    const wide = (list) => list.map((w) => [w.name, Math.round(w.w)]);
    const before = wide(await page.run(() => windows()));
    const bar = await point('split', 'col', undefined, 200);
    await page.run(() => wkFocus());
    await drag(page, bar, [bar[0] - 150, bar[1]]);
    const after = wide(await page.run(() => windows()));
    deepEqual(after, before.map(([name, w]) => [name, name === 'Main' ? w - 150 : w + 150]));
    ok(await page.run(() => document.activeElement.classList.contains('v-input')));
    // Not further than a window needs.
    await drag(page, [bar[0] - 150, bar[1]], [bar[0] - 900, bar[1]]);
    equal((await page.run(() => windows())).find((w) => w.name === 'Main').w, 340);
    // Twice on it: the usual sizes.
    const now = await point('split', 'col', undefined, 200);
    for (const clickCount of [1, 2]) { await mouse(page, 'mousePressed', now, { clickCount }); await mouse(page, 'mouseReleased', now, { clickCount }); }
    await page.run(async () => { await T.sleep(50); await still(); });
    deepEqual(wide(await page.run(() => windows())), before);
    // A window by its title onto another one: they change places. Esc gives it up.
    const from = await point('bar', 'Main', 160), to = await point('win', 'Backend');
    let over;
    await drag(page, from, to, { before: async () => { over = await page.run(() => [win('Backend').el.classList.contains('target'), document.querySelector('.wk-ghost').lastChild.textContent]); await press(page, 'Escape'); } });
    deepEqual(over, [true, 'Main']);
    deepEqual(await page.run(() => names()), ['Main', 'Frontend', 'Backend']);
    await drag(page, from, to);
    deepEqual(await page.run(() => [names(), document.querySelectorAll('.wk-ghost, .target, .moved').length, [...document.querySelectorAll('.wk-win .wk-name')].map((x) => x.textContent)]), [['Backend', 'Frontend', 'Main'], 0, ['Backend', 'Frontend', 'Main']]);
    // A button of the dock to the end. That is no click on it.
    await drag(page, await point('tab', 'Main'), await point('tab', 'Backend', 150));
    const order = await page.run(async () => { await T.until(() => WK.sessions[2].name === 'Main', 'the new order'); return [[...document.querySelectorAll('.wk-tab b')].map((x) => x.textContent), names().length]; });
    deepEqual(order, [['Frontend', 'Backend', 'Main'], 3]);
    deepEqual(await page.run(async () => (await api(`/api/projects/${WK.id}/sessions`)).sessions.map((s) => s.name)), ['Frontend', 'Backend', 'Main']);
  },

  async 'Sessions: everything is where it was after a reload, also in another tab'({ page }) {
    const id = await team(page, ['Main', 'Frontend', 'Backend', 'Tests']);
    await page.run(async () => {
      await say('Main', '#md The first answer');
      await ended('Main');
      await moved(() => wkMinimize(chat('Tests')));
      await moved(() => wkSwap(chat('Main'), chat('Backend')));
      WK.pick[3] = 'r1,2';
      WK.shares['r1,2'] = { o: [.6, .4], i: [[1], [.3, .7]] };
      await moved(() => wkArrange());
      wkOpenSide('files');
      wkActivate(chat('Frontend'));
      await still();
    });
    const look = () => page.run(() => ({ windows: windows().map((w) => ({ ...w, w: Math.round(w.w), h: Math.round(w.h), x: Math.round(w.x), y: Math.round(w.y) })), active: wkSession(wkNow.active).name, side: WK.side, dock: [...document.querySelectorAll('.wk-tab b')].map((x) => x.textContent) }));
    const before = await look();
    deepEqual([before.windows.map((w) => w.name), before.active, before.side], [['Backend', 'Frontend', 'Main'], 'Frontend', 'files']);
    await again(page, id);
    deepEqual(await look(), before);
    match(await page.run(async () => { await T.until(() => !win('Main').loading, 'the chat'); return reads('Main'); }), /The first answer/);
    // Another tab has nothing of its own yet: it gets what was used last. The page tells it when it is left.
    await page.run(() => sessionStorage.clear());
    await again(page, id);
    deepEqual(await look(), before);
    // Maximized stays maximized, a session that is gone leaves no gap.
    await page.run(async () => { await moved(() => wkToggleBig(chat('Main'))); await api(`/api/projects/${WK.id}/sessions/${chat('Backend')}`, { method: 'DELETE' }); await T.until(() => WK.sessions.length === 3, 'the news'); });
    await again(page, id);
    deepEqual(await page.run(() => [names(), WK.sessions.map((s) => s.name), WK.places.length]), [['Main'], ['Main', 'Frontend', 'Tests'], 3]);
  },

  async 'Sessions: a sound and a notice once for each end, and only when nobody looks'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    await page.run(listen);
    const r = await page.run(async () => {
      const r = {}, told = () => [...document.querySelectorAll('.wk-notice:not(.gone)')].map((e) => [[...e.classList].pop(), e.querySelector('b').textContent]);
      const quiet = async () => { await T.sleep(700); return notes.splice(0).length; };
      for (const name of ['Frontend', 'Backend']) await moved(() => wkMinimize(chat(name)));
      // The one that is being read: the state shows, and that is all.
      await say('Main', '#md Hello');
      await ended('Main');
      r.watched = [await quiet(), told(), stateOf('Main')];
      // In the dock: done, failed, and one that waits.
      const send = (name, text) => api(`/api/chats/${chat(name)}/send`, { method: 'POST', body: { text, detached: true } });
      await send('Frontend', '#md **Done** with `it`');
      await T.until(() => stateOf('Frontend') === 'done', 'the end');
      r.done = [await quiet(), told(), document.querySelector('.wk-notice.done .wk-notice-t > span').textContent, tab('Frontend').parentElement.classList.contains('flash')];
      await send('Backend', '#fail');
      await T.until(() => stateOf('Backend') === 'error', 'the failure');
      r.failed = [await quiet(), told().at(-1), getComputedStyle(tab('Backend').querySelector('small')).color === getComputedStyle(document.querySelector('.wk-says.error') || tab('Backend').querySelector('small')).color];
      r.title = document.title;
      wkActivate(chat('Backend'));
      wkMinimize(chat('Backend'));
      r.seen = [stateOf('Backend'), told().length];
      await send('Frontend', '#tool Write ' + JSON.stringify({ file_path: 'a.txt', content: 'x' }));
      await T.until(() => stateOf('Frontend') === 'waiting', 'the question');
      r.waiting = [await quiet(), told(), tab('Frontend').querySelector('small').textContent];
      await T.sleep(100);
      // The notice leads to the window, where the question is.
      document.querySelector('.wk-notice.waiting .wk-notice-go').click();
      await T.until(() => win('Frontend').$('#thread').querySelector('.perm'), 'the question in the window');
      r.open = [names().includes('Frontend'), told().length];
      T.button('.wk-win.active .perm', 'Deny').click();
      await ended('Frontend');
      await quiet();
      // Muted: no sound, the rest as before.
      $('#wk-mute').click();
      wkActivate(chat('Main'));
      await moved(() => wkMinimize(chat('Frontend')));
      await send('Frontend', '#md More');
      await T.until(() => stateOf('Frontend') === 'done', 'the end');
      r.muted = [await quiet(), told().at(-1), $('#wk-mute').getAttribute('aria-pressed'), S.ui.session_sound];
      $('#wk-mute').click();
      r.again = [await quiet(), $('#wk-mute').getAttribute('aria-pressed')];
      return r;
    });
    deepEqual(r.watched, [0, [], 'done']);
    deepEqual(r.done, [2, [['done', 'Frontend is done']], 'Done with it', true]);
    deepEqual(r.failed, [2, ['error', 'Backend failed'], true]);
    match(r.title, /^\(1\) Shop/);
    deepEqual(r.seen, ['idle', 1]);
    deepEqual([r.waiting[0], r.waiting[1]], [2, [['waiting', 'Frontend waits for you']]]);
    match(r.waiting[2], /Wants to change /);
    deepEqual(r.open, [true, 0]);
    deepEqual(r.muted, [0, ['done', 'Frontend is done'], 'false', false]);
    deepEqual(r.again, [2, 'true']); // turning it on lets it be heard
  },

  async 'Sessions: with the keyboard alone'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const at = () => page.run(async () => { await T.sleep(30); await still(); return [wkNow.active && wkSession(wkNow.active).name, names().length, document.activeElement === WK.wins.get(wkNow.active)?.$('#input')]; });
    await press(page, 'Alt+3');
    deepEqual(await at(), ['Backend', 3, true]);
    await press(page, 'Alt+ArrowUp');
    deepEqual(await at(), ['Backend', 1, true]);
    await press(page, 'Alt+1');
    deepEqual(await at(), ['Main', 1, true]);
    await press(page, 'Alt+ArrowUp');
    await press(page, 'Alt+ArrowDown');
    deepEqual(await at(), ['Backend', 2, true]);
    // Esc stops the reply in the active window, and no other one.
    await page.run(async () => { await say('Frontend', '#slow 200'); await say('Backend', '#slow 200'); });
    await press(page, 'Escape');
    await page.run(() => ended('Backend'));
    deepEqual(await page.run(() => [stateOf('Frontend'), stateOf('Backend')]), ['running', 'idle']);
    await page.run(async () => { win('Frontend').$('#stop').click(); await ended('Frontend'); });
    // Along the dock with the arrows; F2 renames.
    await page.run(() => tab('Main').focus());
    await press(page, 'ArrowRight');
    await press(page, 'ArrowRight');
    equal(await page.run(() => document.activeElement === tab('Backend')), true);
    await press(page, 'F2');
    await page.run(async () => { await T.until(() => document.querySelector('.modal input'), 'the dialog'); document.querySelector('.modal input').value = 'Server'; document.querySelector('.modal input').form.requestSubmit(); await T.until(() => S.chats.some((c) => c.title === 'Server'), 'the new name'); });
    deepEqual(await page.run(() => WK.sessions.map((s) => s.name)), ['Main', 'Frontend', 'Server']);
    // A menu that was opened with the keyboard is used with it.
    await page.run(() => win('Frontend').bar.querySelector('.opts').focus());
    await press(page, 'Tab');
    await press(page, 'Shift+Tab');
    await press(page, 'Enter');
    await press(page, 'ArrowDown');
    deepEqual(await page.run(() => [document.activeElement.textContent, !!document.activeElement.closest('.wk-menu')]), ['Say what it is for', true]);
    await press(page, 'Escape');
    deepEqual(await page.run(() => [menuOpen(), document.activeElement === win('Frontend').bar.querySelector('.opts')]), [false, true]);
    // The bar between the windows.
    const size = () => page.run(() => Math.round(windows()[0].w)), was = await size();
    await page.run(() => document.querySelector('.wk-split').focus());
    await press(page, 'ArrowLeft');
    equal(await size(), was - 16);
    await press(page, 'Enter');
    await page.run(async () => { await T.sleep(40); await still(); });
    equal(await size(), was);
    // A new session, and the way back without one.
    await press(page, 'Alt+N');
    equal(await page.run(() => document.activeElement.id), 'wk-new-name');
    await press(page, 'Escape');
    deepEqual(await page.run(() => [menuOpen(), document.activeElement.classList.contains('v-input')]), [false, true]);
    await press(page, 'Ctrl+Shift+E');
    equal(await page.run(() => WK.side), 'session');
  },

  async 'Sessions: new, renamed, another color, closed and open again'({ page }) {
    await team(page, []);
    const r = await page.run(async () => {
      const r = { welcome: document.querySelector('.wk-welcome').innerText };
      T.button('.wk-welcome', 'Start 3 sessions').click();
      await T.until(() => WK.sessions.length === 3 && WK.wins.get(wkNow.active)?.view, 'the team');
      await still();
      r.team = WK.sessions.map((s) => [s.name, s.color]);
      r.first = [names(), wkSession(wkNow.active).name, !!document.querySelector('.wk-welcome')];
      document.querySelector('.wk-new').click();
      const [name, focus] = document.querySelectorAll('.wk-form input');
      r.suggested = [name.value, focus.value.length > 10];
      name.value = 'Prices';
      name.dispatchEvent(new Event('input'));
      r.cleared = focus.value;
      focus.value = 'How prices are counted';
      document.querySelector('.wk-form [aria-label="lime"]').click();
      T.button('.wk-form', 'Start session').click();
      await T.until(() => WK.sessions.length === 4 && wkSession(wkNow.active).name === 'Prices', 'the new session');
      await still();
      const s = wkSession(chat('Prices'));
      r.made = [s.color, s.focus, win('Prices').el.classList.contains('wk-lime')];
      win('Prices').bar.querySelector('.opts').click();
      document.querySelector('.wk-menu [aria-label="violet"]').click();
      await T.until(() => wkSession(chat('Prices')).color === 'violet', 'the color');
      await T.sleep(150);
      r.kept = (await api(`/api/projects/${WK.id}/sessions`)).sessions.at(-1).color;
      // Closed: its chat stays, and it can come back as it was.
      await say('Prices', '#md In cents');
      await ended('Prices');
      const id = chat('Prices');
      win('Prices').bar.querySelector('.close').click();
      await T.until(() => WK.sessions.length === 3, 'the close');
      r.closed = [!!(await api('/api/chats/' + id)).items.length, document.querySelector('.wk-notice .wk-notice-t').innerText.replace(/\s+/g, ' '), document.querySelectorAll('.wk-win:not(.closed)').length];
      T.button('.wk-notice', 'Open again').click();
      await T.until(() => WK.sessions.length === 4 && WK.wins.get(id)?.view && !WK.wins.get(id).loading, 'the session again');
      r.back = [wkSession(id).name, wkSession(id).color, wkSession(id).focus, /In cents/.test(reads('Prices'))];
      // While it works: it is asked, and can finish without a window.
      await say('Prices', '#slow 15');
      win('Prices').bar.querySelector('.close').click();
      await T.until(() => T.button('.modal', 'Close, let it finish'), 'the question');
      T.button('.modal', 'Close, let it finish').click();
      await T.until(() => WK.sessions.length === 3, 'the close');
      // The items of a chat once no reply runs in it.
      const over = async (id) => { for (;;) { const c = await api('/api/chats/' + id); if (!c.busy) return c.items; await T.sleep(100); } };
      r.finished = JSON.stringify((await over(id)).at(-1)).includes('w14');
      // Open again after it ended without a window: what comes from elsewhere shows in it as before.
      await wkCreate({ chat: id });
      await T.until(() => WK.wins.get(id)?.view && !WK.wins.get(id).loading, 'the session again');
      await api(`/api/chats/${id}/send`, { method: 'POST', body: { text: '#md Told from elsewhere', detached: true } });
      await T.until(() => /Told from elsewhere/.test(WK.wins.get(id).$('#thread').querySelector('.msg.assistant:last-child')?.innerText), 'the reply in its window');
      await T.until(() => !wkBusy(wkSession(id)) && !WK.wins.get(id).state.busy, 'its end');
      await wkClose(id);
      // One without a message leaves nothing behind.
      const empty = chat('Backend');
      win('Backend').bar.querySelector('.close').click();
      await T.until(() => WK.sessions.length === 2, 'the close');
      r.empty = await api('/api/chats/' + empty).then(() => 200, (e) => e.status);
      // Closed while its first message is on its way: that arrives before.
      const late = chat('Frontend');
      T.rules.push([/^POST .*\/send$/, { delay: 400 }]);
      await say('Frontend', 'just in time #slow 3');
      win('Frontend').bar.querySelector('.close').click();
      await T.until(() => T.button('.modal', 'Close, let it finish'), 'the question');
      T.button('.modal', 'Close, let it finish').click();
      await T.until(() => WK.sessions.length === 1, 'the close');
      r.late = (await over(late))[0].text;
      return r;
    });
    match(r.welcome, /Several sessions, one project[\s\S]*Main[\s\S]*Testing/);
    deepEqual(r.team, [['Main', 'indigo'], ['Frontend', 'pink'], ['Backend', 'teal']]);
    deepEqual([r.first[0].length, r.first[1], r.first[2]], [3, 'Main', false]);
    deepEqual([r.suggested, r.cleared], [['Debugging', true], '']);
    deepEqual([r.made, r.kept], [['lime', 'How prices are counted', true], 'violet']);
    deepEqual(r.closed, [true, 'Prices is closed Its chat is still in the project. Open again', 3]);
    deepEqual(r.back, ['Prices', 'violet', 'How prices are counted', true]);
    deepEqual([r.finished, r.empty, r.late], [true, 404, 'just in time #slow 3']);
  },

  async 'Sessions: what they do is told as it happens, and notes reach them once'({ page, ws, mock }) {
    await team(page, ['Main', 'Frontend', 'Backend'], { cwd: folder(ws, 'feed'), permission_mode: 'accept-edits' });
    const r = await page.run(async (prices, index) => {
      const r = {};
      window.feed = () => [...document.querySelectorAll('.wk-feed .wk-entry')].map((li) => li.querySelector('p').innerText.replace(/\s+/g, ' '));
      wkOpenSide('activity');
      await say('Backend', prices);
      await T.until(() => /^Backend (created|changed)/.test(feed()[0]), 'the files');
      r.ticker = $('#wk-ticker').innerText.replace(/\s+/g, ' ');
      await ended('Backend');
      await T.until(() => /is done/.test(feed()[0]), 'the end');
      r.feed = feed();
      // The same name in two folders: the click shows the right one.
      await say('Main', index);
      await ended('Main');
      wkOpenSide('files');
      const rows = () => [...document.querySelectorAll('.wk-file')];
      await T.until(() => rows().length === 3, 'the files');
      r.files = rows().map((b) => b.innerText.replace(/\s+/g, ' '));
      r.diffs = [];
      for (const name of ['index.js', 'src/index.js']) {
        rows().find((b) => b.title === name).click();
        await T.until(() => document.querySelector('.diff-modal .df-lines'), 'what was done to ' + name);
        r.diffs.push([...document.querySelectorAll('.diff-modal .df-file')].map((s) => [s.querySelector('b').textContent, s.querySelector('.df-lines .add').textContent]));
        document.querySelector('.modal [aria-label="Close"]').click();
      }
      // A note to all.
      wkOpenSide('activity');
      document.querySelector('.wk-tell textarea').value = 'We count in cents';
      T.button('.wk-tell', 'Tell them').click();
      await T.until(() => /cents/.test(feed()[0]), 'the note');
      r.note = feed()[0];
      return r;
    }, steps([['Write', { file_path: 'src/prices.js', content: 'export const price = 3;\n' }], ['Write', { file_path: 'src/index.js', content: 'of Backend\n' }]], 'The price is 3.'), steps([['Write', { file_path: 'index.js', content: 'of Main\n' }]], 'Done.'));
    match(r.ticker, /^B Backend (created|changed 2 files: )/);
    deepEqual(r.feed.slice(0, 2), ['Backend is done: The price is 3.', 'Backend changed 2 files: index.js, prices.js']);
    match(r.feed[2], /^Backend works on: #steps/);
    deepEqual(r.feed.slice(3), ['Backend was opened', 'Frontend was opened', 'Main was opened']);
    deepEqual(r.files.map((f) => f.replace(/ · .*/, '')), ['index.js index.js M created by Main', 'index.js src/index.js B created by Backend', 'prices.js src/prices.js B created by Backend']);
    deepEqual(r.diffs, [[['Main', '+of Main']], [['Backend', '+of Backend']]]);
    equal(r.note, 'You Note We count in cents');

    // What the model of Frontend gets: all of it with the next message, and only then.
    const told = await page.run(async () => {
      await say('Frontend', 'go on, Frontend');
      await ended('Frontend');
      await T.until(() => feed().some((t) => /^Frontend was told/.test(t)), 'that it was told');
      const line = [...document.querySelectorAll('.wk-feed .wk-entry')].find((li) => /^Frontend was told/.test(li.querySelector('p').innerText));
      line.querySelector('summary').click();
      const text = line.querySelector('pre').innerText;
      await say('Frontend', 'once more, Frontend');
      await ended('Frontend');
      await T.sleep(100);
      const eyes = [...win('Frontend').el.querySelectorAll('[title^="What this session was told"]')];
      eyes[0]?.click();
      const inThread = [eyes.length, document.querySelector('.modal .told')?.textContent];
      document.querySelector('.modal [aria-label="Close"]')?.click();
      return { text, inThread, still: line.isConnected && line.querySelector('details').open, times: feed().filter((t) => /^Frontend was told/.test(t)).length, thread: reads('Frontend') };
    });
    const prompt = (what) => mock.asked.map(([, text]) => text).findLast((text) => text.includes(what));
    match(told.text, /Backend[\s\S]*prices\.js/);
    equal(told.inThread[0], 1, 'only the first of the two messages came with news');
    match(told.inThread[1], /We count in cents/);
    match(told.text, /We count in cents/);
    match(prompt('go on, Frontend'), /prices\.js[\s\S]*We count in cents|We count in cents[\s\S]*prices\.js/);
    ok(!/cents|prices/.test(prompt('once more, Frontend')), prompt('once more, Frontend'));
    deepEqual([told.still, told.times], [true, 1]);
    ok(!/We count in cents/.test(told.thread), 'what it was told is not shown as words of the user');

    // Taken back: the text is there to be written anew, and nobody is told.
    const back = await page.run(async () => {
      T.button('.wk-feed', 'Take back').click();
      await T.until(() => !feed().some((t) => /^You/.test(t)), 'the note to go');
      const box = document.querySelector('.wk-tell textarea');
      const text = box.value;
      box.value = '';
      await say('Main', 'and you, Main');
      await ended('Main');
      return text;
    });
    equal(back, 'We count in cents');
    ok(!/cents/.test(prompt('and you, Main')), prompt('and you, Main'));
  },

  async 'Sessions: a conflict is refused and shown, and over once the file was read again'({ page, ws }) {
    const cwd = folder(ws, 'conflict', { 'shop.js': 'one\ntwo\n' });
    await team(page, ['Frontend', 'Backend'], { cwd, permission_mode: 'bypass' });
    const read = (file_path) => ['Read', { file_path }], edit = (file_path, old_string, new_string) => ['Edit', { file_path, old_string, new_string }];
    const shop = () => fs.readFileSync(path.join(cwd, 'shop.js'), 'utf8');
    const run = (name, list) => page.run(async (name, text) => {
      await say(name, text);
      await ended(name);
      const part = win(name).state.items.at(-1).parts.findLast((p) => p.type === 'tool');
      return [part.is_error, String(part.result)];
    }, name, steps(list, 'Done.'));
    await run('Frontend', [read('shop.js')]);
    await run('Backend', [read('shop.js'), edit('shop.js', 'two', 'TWO')]);
    const refused = await run('Frontend', [edit('shop.js', 'one', 'ONE')]);
    equal(refused[0], true);
    match(refused[1], /Backend[\s\S]*[Rr]ead/);
    equal(shop(), 'one\nTWO\n', 'nothing was written');
    const shown = await page.run(async () => {
      wkOpenSide('activity');
      document.querySelector('.wk-kinds [data-kind="conflict"]').click();
      const lines = [...document.querySelectorAll('.wk-feed .wk-entry')];
      const r = lines.map((li) => [li.className, li.querySelector('p').innerText.replace(/\s+/g, ' ')]);
      document.querySelector('.wk-kinds [data-kind=""]').click();
      return r;
    });
    equal(shown.length, 1);
    match(shown[0][0], /conflict bad/);
    match(shown[0][1], /^Frontend .*shop\.js/);
    deepEqual([(await run('Frontend', [read('shop.js'), edit('shop.js', 'one', 'ONE')]))[0], shop()], [false, 'ONE\nTWO\n']);

    // Both at the same time: it goes on, and the file is marked as long as they work.
    const marks = () => page.run(() => {
      wkOpenSide('files');
      const badge = (el) => { const b = el.querySelector('.wk-clashes'); return b && b.checkVisibility() ? b.textContent : ''; };
      return { top: badge($('#wk-side-btn')), tab: badge(document.querySelector('.wk-side-head')), files: [...document.querySelectorAll('.wk-file.clash')].map((b) => b.title) };
    });
    deepEqual(await marks(), { top: '', tab: '', files: [] });
    const wait = ['Bash', { command: once('go.txt', 'echo went') }], made = path.join(cwd, 'new.js');
    await page.run((text) => say('Backend', text), steps([['Write', { file_path: 'new.js', content: 'a\nb\n' }], wait], 'Done.'));
    while (!fs.existsSync(made)) await sleep(50);
    await page.run((text) => say('Frontend', text), steps([read('new.js'), edit('new.js', 'b', 'B'), wait], 'Done.'));
    await page.run(() => T.until(() => WK.files.some((f) => f.path === 'new.js' && f.by.length === 2), 'both in the list'));
    equal(fs.readFileSync(made, 'utf8'), 'a\nB\n');
    deepEqual(await marks(), { top: '', tab: '1', files: ['new.js'] });
    // With the side panel closed its button says so.
    equal(await page.run(() => { wkOpenSide(''); const b = $('#wk-side-btn .wk-clashes'), n = b.hidden ? '' : b.textContent; wkOpenSide('files'); return n; }), '1');
    fs.writeFileSync(path.join(cwd, 'go.txt'), '');
    await page.run(() => Promise.all(['Backend', 'Frontend'].map(ended)));
    deepEqual(await marks(), { top: '', tab: '', files: [] });
  },

  async 'Sessions: menus stay on the screen, from every window'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend', 'Debugging'], { width: 1440, height: 760 });
    const r = await page.run(async () => {
      const r = { open: 0, cut: [], names: [] };
      WK.small = new Set();
      S.models = [...S.models, ...Array.from({ length: 20 }, (_, k) => ({ id: 'mock/more' + k, provider: 'mock' }))]; // a long list
      for (const scale of [1, 1.25]) {
        S.ui.ui_scale = scale;
        applyUi();
        await T.sleep(60);
        await moved(() => wkArrange());
        for (const name of names()) for (const button of ['.opts', '#model-btn', '#perm-btn', '#plus']) {
          const b = win(name).$(button) || win(name).bar.querySelector(button);
          if (!b.checkVisibility()) continue;
          b.click();
          const box = document.querySelector('#menu-root > *').getBoundingClientRect();
          r.open++;
          if (box.top < 0 || box.left < 0 || box.bottom > innerHeight || box.right > innerWidth) r.cut.push([scale, name, button, Math.round(box.top), Math.round(box.bottom)]);
          closeMenu();
        }
        // A narrow window shows its name in full; its model is in the menu.
        for (const { name, w } of windows()) {
          const title = win(name).bar.querySelector('.wk-name');
          if (title.scrollWidth > title.clientWidth) r.names.push([scale, name, w]);
        }
      }
      return r;
    });
    ok(r.open > 24, `only ${r.open} menus`);
    deepEqual([r.cut, r.names], [[], []]);
  },

  async 'Sessions: a broken connection loses nothing'({ page }) {
    await team(page, ['Main', 'Frontend']);
    const r = await page.run(async () => {
      // The next connection breaks after 600 ms, and there is none for a while.
      const real = window.fetch;
      let opened = 0, breaks = 2;
      window.fetch = async (url, o) => {
        if (!/sessions-live$/.test(url)) return real(url, o);
        opened++;
        if (opened === 2) throw new TypeError('network error');
        const res = await real(url, o);
        if (!breaks) return res;
        breaks--;
        const reader = res.body.getReader(), lost = T.sleep(600).then(() => { throw new TypeError('network error'); });
        lost.catch(() => {});
        return new Response(new ReadableStream({ pull: (c) => Promise.race([reader.read(), lost]).then((x) => (x.done ? c.close() : c.enqueue(x.value))) }), { headers: res.headers });
      };
      wkDisconnect();
      wkConnect();
      await T.until(() => WK.online, 'the connection');
      await say('Main', '#slow 70');
      await say('Frontend', '#slow 12');
      let said = '';
      await T.until(() => { if (!$('#wk-offline').hidden) said = $('#wk-offline').textContent; return said; }, 'the note');
      await T.until(() => breaks === 0 && WK.online && $('#wk-offline').hidden && opened >= 4, 'the third connection');
      await Promise.all(['Main', 'Frontend'].map(ended));
      await T.until(() => /w69/.test(reads('Main')) && /w11/.test(reads('Frontend')), 'both answers');
      const words = (name) => [...win(name).$('#thread').querySelectorAll('.msg.assistant .md')].map((e) => e.innerText.trim());
      return { said, main: words('Main'), front: words('Frontend'), states: [stateOf('Main'), stateOf('Frontend')], errors: document.querySelectorAll('.wk-win .error-box').length };
    });
    const words = (n) => Array.from({ length: n }, (_, k) => 'w' + k).join(' ');
    match(r.said, /connection to Noesys was lost.* The sessions go on working/i);
    deepEqual([r.main, r.front, r.errors], [[words(70)], [words(12)], 0]);
  },

  async 'Sessions: what happened while the connection was broken is shown and told afterwards'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    await page.run(listen);
    const r = await page.run(async () => {
      const real = window.fetch;
      let cut = false, snap;
      window.fetch = async (url, o) => {
        if (!/sessions-live$/.test(url)) return real(url, o);
        if (cut) throw new TypeError('network error');
        const res = await real(url, o), reader = res.body.getReader(), lost = new Promise((_, no) => { snap = () => no(new TypeError('network error')); });
        lost.catch(() => {});
        return new Response(new ReadableStream({ pull: (c) => Promise.race([reader.read(), lost]).then((x) => (x.done ? c.close() : c.enqueue(x.value))) }), { headers: res.headers });
      };
      const post = (name, text) => api(`/api/chats/${chat(name)}/send`, { method: 'POST', body: { text, detached: true } });
      const told = () => [...document.querySelectorAll('.wk-notice:not(.gone) b')].map((b) => b.textContent);
      const there = async () => Object.fromEntries((await wkApi('sessions')).sessions.map((s) => [s.name, s.status]));
      const talk = async (...texts) => { for (const text of texts) { await say('Main', '#md ' + text); await ended('Main'); } };
      await talk('one', 'two', 'three', 'four');
      for (const name of ['Frontend', 'Backend']) await moved(() => wkMinimize(chat(name)));
      wkDisconnect();
      wkConnect();
      await T.until(() => WK.online, 'the connection');
      const quiet = $('#wk-offline').hidden;
      await post('Backend', '#tool Write {"file_path":"y.txt","content":"x"}');
      await T.until(() => told().length, 'the question');
      await T.sleep(400);
      const asked = told();
      notes.length = 0;
      cut = true;
      snap();
      await T.until(() => !$('#wk-offline').hidden, 'the note');
      await api(`/api/chats/${chat('Backend')}/stop`, { method: 'POST' });
      await post('Frontend', '#md second');
      await api('/api/chats/' + chat('Main'), { method: 'PATCH', body: { permission_mode: 'bypass' } });
      await api(`/api/chats/${chat('Main')}/compact`, { method: 'POST' });
      for (let k = 0; k < 60; k++) { const now = await there(); if (now.Frontend === 'done' && now.Backend === 'idle') break; await T.sleep(100); }
      cut = false;
      wkConnect();
      await T.until(() => WK.online, 'the connection again');
      await T.until(() => /summarised/.test(reads('Main')), 'the short version of Main');
      await T.sleep(600);
      const after = { told: told(), notes: notes.length, may: win('Main').state.chat.permission_mode };
      // The same while it is connected, from another tab.
      await talk('five', 'six', 'seven', 'eight');
      await api(`/api/chats/${chat('Main')}/compact`, { method: 'POST' });
      await T.until(() => !/five/.test(reads('Main')), 'the short version again');
      return { quiet, asked, after };
    });
    deepEqual(r, { quiet: true, asked: ['Backend waits for you'], after: { told: ['Frontend is done'], notes: 2, may: 'bypass' } });
  },

  async 'Sessions: a drag that is given up changes nothing, and none leaves the windows dead'({ page, mock }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    await page.run(async () => { await moved(() => wkMinimize(chat('Backend'))); await say('Main', '#until DRAGGED'); await T.until(() => stateOf('Main') === 'running', 'the reply'); });
    const bar = () => page.run(() => { const r = document.querySelector('.wk-split').getBoundingClientRect(); return [r.left + r.width / 2, r.top + 200]; });
    const now = () => page.run(() => ({ widths: windows().map((w) => Math.round(w.w)), sizing: wkDesk.classList.contains('sizing'), dragging: document.body.classList.contains('wk-dragging'), main: stateOf('Main'), names: names() }));
    const before = await now(), at = await bar();
    let during;
    await drag(page, at, [at[0] + 150, at[1]], { before: async () => { during = await now(); await press(page, 'Escape'); } });
    ok(during.widths[0] > before.widths[0] + 100 && during.sizing, JSON.stringify(during));
    equal(before.main, 'running');
    deepEqual(await now(), before);
    // In the dock, letting go afterwards is no click on the button: that would minimize the window.
    const tabs = await page.run(() => ['Main', 'Frontend'].map((n) => { wkActivate(chat(n)); const r = tab(n).getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }));
    await drag(page, tabs[1], tabs[0], { before: () => press(page, 'Escape') });
    deepEqual((await now()).names, before.names);
    mock.enough.add('DRAGGED');
    // One of the two windows goes while the bar is held.
    const at2 = await bar();
    await drag(page, at2, [at2[0] + 80, at2[1]], { before: () => page.run(async () => { await wkApi('sessions/' + chat('Frontend'), 'DELETE'); await T.until(() => WK.sessions.length === 2, 'one less'); await still(); }) });
    const end = await now();
    deepEqual([end.names, end.sizing, end.dragging], [['Main'], false, false]);
    ok(await page.run(() => { const r = win('Main').$('#input').getBoundingClientRect(); return !!document.elementFromPoint(r.left + 20, r.top + r.height / 2).closest('.wk-win'); }), 'the window can be clicked');
    // And the one that is dragged itself: it takes nobody's place any more.
    await page.run(async () => { await ended('Main'); await moved(() => wkActivate(chat('Backend'))); });
    const [title, onto] = await page.run(() => ['Main', 'Backend'].map((n) => { const r = win(n).bar.getBoundingClientRect(); return [r.left + 160, r.top + r.height / 2]; }));
    await drag(page, title, onto, { before: () => page.run(async () => { await wkApi('sessions/' + chat('Main'), 'DELETE'); await T.until(() => WK.sessions.length === 1, 'one less'); await still(); }) });
    deepEqual(await page.run(() => [names(), WK.places.map((c) => wkSession(c)?.name), document.querySelectorAll('.wk-ghost, .target').length]), [['Backend'], ['Backend'], 0]);
  },

  async 'Sessions: a chosen arrangement waits while there is no room for it'({ page }) {
    await team(page, ['A', 'B', 'C', 'D'], { width: 1800 });
    const widths = () => page.run(async () => { await T.sleep(150); await still(); return windows().map((w) => Math.round(w.w)); });
    await page.run(async () => { WK.small.clear(); WK.pick[4] = 'c1,1,1,1'; WK.pick[2] = 'c1,1'; await moved(() => wkArrange()); });
    equal((await page.run(() => new Set(windows().map((w) => w.y)).size)), 1, 'four columns');
    await page.size(1100, 900);
    const small = await widths();
    ok(small.length > 1 && small.every((w) => w >= 339), 'none is too narrow: ' + small);
    equal(await page.run(() => { wkArrangeMenu($('#wk-arrange')); const off = [...document.querySelectorAll('.wk-tile:disabled')].length; closeMenu(); return off > 0; }), await page.run(() => !wkSuits('c1,1,1,1', 4) && wkNow.on.length === 4), 'what has no room can\'t be chosen');
    await page.size(1800, 900);
    equal((await widths()).length, 4);
    equal((await page.run(() => new Set(windows().map((w) => w.y)).size)), 1, 'four columns again');
    // Two windows, one of them as narrow as it can be: in less room both have enough.
    await page.run(async () => { for (const n of ['C', 'D']) WK.small.add(chat(n)); WK.shares['c1,1'] = { o: [.8, .2], i: [[1], [1]] }; await moved(() => wkArrange()); });
    ok(Math.min(...await widths()) >= 339);
    await page.size(1100, 900);
    ok(Math.min(...await widths()) >= 339);
  },

  async 'Sessions: one that is open on its own is read there, and a chat becomes a session'({ page }) {
    await team(page, ['Main', 'Frontend']);
    await page.run(listen);
    const r = await page.run(async () => {
      const id = chat('Main');
      location.hash = '#/c/' + id;
      await T.until(() => S.view === 'chat' && S.chat && S.chat.id === id && !S.busy, 'the chat');
      $('#input').value = '#md alone';
      $('#composer').requestSubmit();
      await T.until(() => S.busy, 'the message');
      await T.until(() => !S.busy, 'the reply');
      await T.sleep(700);
      const told = document.querySelectorAll('.wk-notice').length + notes.length;
      await T.until(() => wkSession(id).seen && stateOf('Main') === 'idle', 'that it was seen', 8000);
      // A long draft keeps its height when somebody looks into the workspace.
      $('#input').value = 'a\nb\nc\nd\ne\nf';
      autoGrow();
      const tall = $('#input').offsetHeight;
      location.hash = '#/w/' + WK.id;
      await T.until(() => WK.open, 'the workspace');
      await T.sleep(100);
      location.hash = '#/c/' + id;
      await T.until(() => S.view === 'chat' && S.chat && S.chat.id === id, 'the chat again');
      await T.sleep(100);
      const again = $('#input').offsetHeight;
      // The list of sessions is old by now: the stream was closed.
      wkDisconnect();
      const c = await api('/api/chats', { method: 'POST', body: { title: 'Later', project: WK.id } });
      await wkTakeIn(c);
      await T.until(() => WK.open && wkNow.active === c.id, 'the new session');
      await still();
      const line = $('#wk-offline').hidden;
      return { told, tall: tall > 100 && tall === again, line, typing: WK.wins.get(c.id).el.contains(document.activeElement) };
    });
    deepEqual(r, { told: 0, tall: true, line: true, typing: true });
  },

  async 'Sessions: a page that was left gives its connection back'({ page }) {
    // The browser keeps the pages before this one, and has six connections for all of them.
    const id = await team(page, ['Main', 'Frontend', 'Backend']);
    for (let k = 0; k < 7; k++) await again(page, id);
    // Back to a page that was kept: it goes on listening.
    await page.run(() => { window.kept = 1; });
    await page.cdp('Page.navigate', { url: 'about:blank' });
    await sleep(200);
    const { result } = await page.cdp('Page.getNavigationHistory');
    await page.cdp('Page.navigateToHistoryEntry', { entryId: result.entries[result.currentIndex - 1].id });
    for (let k = 0; k < 40 && !(await page.run(() => typeof WK !== 'undefined' && WK.online).catch(() => false)); k++) await sleep(100);
    const r = await page.run(async () => {
      const kept = window.kept === 1;
      if (!kept) return { kept };
      await say('Main', '#md Still here');
      await ended('Main');
      return { kept, text: /Still here/.test(reads('Main')) };
    });
    if (r.kept) equal(r.text, true); // else the browser loaded it afresh, which is as good
  },

  async 'Sessions: going in and out leaves nothing behind'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const count = async () => {
      const of = async (expression) => {
        const { result } = await page.cdp('Runtime.evaluate', { expression });
        return (await page.cdp('DOMDebugger.getEventListeners', { objectId: result.result.objectId })).result.listeners.length;
      };
      return [await of('window'), await of('document'), await of('wkDesk')];
    };
    const round = () => page.run(async () => {
      location.hash = '#/';
      await T.sleep(60);
      location.hash = '#/w/' + WK.id;
      await T.sleep(80);
      await moved(() => wkMinimize(chat('Frontend')));
      await moved(() => wkActivate(chat('Frontend')));
      await moved(() => wkToggleBig(chat('Frontend')));
      await moved(() => wkToggleBig(chat('Frontend')));
      const s = await wkCreate({ title: 'Extra' });
      await T.until(() => WK.wins.get(s.chat)?.view && !WK.wins.get(s.chat).loading, 'the new window');
      await say('Extra', '#md x');
      await ended('Extra');
      await wkClose(s.chat);
      for (const key of [...wkNotices.keys()]) wkHush(key);
      await T.sleep(250);
      return { windows: document.querySelectorAll('.wk-win').length, views: views.size ?? views.length, readers: wkReaders.size, items: document.querySelectorAll('.wk-item').length, notices: document.querySelectorAll('.wk-notice').length, bars: document.querySelectorAll('.wk-split').length };
    });
    const first = await round(), listeners = await count();
    let last;
    for (let k = 0; k < 4; k++) last = await round();
    deepEqual(last, first);
    deepEqual(await count(), listeners);
    deepEqual([first.windows, first.readers, first.items], [3, 0, 3]);
    // Another project: nothing of the first one is there any more, and one connection is open.
    const r = await page.run(async () => {
      let open = 0;
      const real = window.fetch;
      window.fetch = async (url, o) => {
        if (/sessions-live$/.test(url)) { open++; o.signal.addEventListener('abort', () => open--); }
        return real(url, o);
      };
      const p = await api('/api/projects', { method: 'POST', body: { name: 'Other' } });
      await loadProjects();
      const { session } = await api(`/api/projects/${p.id}/sessions`, { method: 'POST', body: { title: 'Alone' } });
      const before = WK.id;
      for (const id of [p.id, before, p.id]) {
        location.hash = '#/w/' + id;
        await T.until(() => WK.id === id && WK.ready, 'the project');
      }
      await T.sleep(300);
      return { open, windows: names(), items: document.querySelectorAll('.wk-item').length, chat: session.chat === wkNow.active };
    });
    deepEqual(r, { open: 1, windows: ['Alone'], items: 1, chat: true });
  },

  async 'Sessions: those of an archived or deleted project are not shown'({ page }) {
    await team(page, ['Main', 'Frontend']);
    const r = await page.run(async () => {
      const { id } = WK, state = () => [location.hash, S.view, WK.id, WK.wins.size, !!wkLink];
      const away = () => T.until(() => location.hash === '#/projects' && S.view === 'projects', 'the list of projects');
      const archive = (archived) => api('/api/projects/' + id, { method: 'PATCH', body: { archived } });
      await archive(true);
      await away();
      const archived = state(), told = $('#toast').textContent;
      location.hash = '#/w/' + id; // from an old link
      await T.sleep(100);
      await away();
      const link = state();
      await archive(false);
      location.hash = '#/w/' + id;
      await T.until(() => WK.ready && WK.sessions.length === 2, 'the sessions, out of the archive');
      await T.until(() => names().length === 2, 'their windows, without those from before');
      await api('/api/projects/' + id, { method: 'DELETE' });
      await away();
      return { archived, told, link, deleted: state() };
    });
    const gone = ['#/projects', 'projects', null, 0, false];
    deepEqual([r.archived, r.link, r.deleted], [gone, gone, gone]);
    match(r.told, /deleted or archived/);
  },

  async 'Sessions: on a small screen one window at a time'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend'], { width: 390, height: 780 });
    const r = await page.run(async () => {
      const r = { first: names(), fits: document.documentElement.scrollWidth <= innerWidth };
      const w = windows()[0];
      r.fills = [Math.round(w.w), Math.round(w.h)].join() === [wkArea.w, wkArea.h].join();
      await say('Main', '#slow 15');
      tab('Backend').click();
      await T.sleep(60);
      await still();
      r.next = names();
      await ended('Main');
      await T.until(() => document.querySelector('.wk-notice') && !document.querySelector('.wk-notice').getAnimations().length, 'the notice');
      const n = document.querySelector('.wk-notice').getBoundingClientRect();
      r.notice = n.left >= 0 && n.right <= innerWidth;
      document.querySelector('.wk-notice-go').click();
      await T.sleep(60);
      await still();
      r.back = [names(), /w14/.test(reads('Main'))];
      // A second click on it doesn't put away the only window.
      tab('Main').click();
      await T.sleep(60);
      r.stays = names();
      r.buttons = [...win('Main').bar.querySelectorAll('.wk-btn')].filter((b) => b.checkVisibility()).map((b) => b.title);
      wkOpenSide('activity');
      await T.sleep(60);
      const side = document.querySelector('.wk-side').getBoundingClientRect();
      r.side = [side.left >= 0, side.right <= innerWidth, side.width > 300];
      wkOpenSide('');
      return r;
    });
    deepEqual([r.first, r.fits, r.fills, r.next, r.notice, r.back, r.stays], [['Main'], true, true, ['Backend'], true, [['Main'], true], ['Main']]);
    deepEqual([r.buttons, r.side], [['Session options', 'Close session'], [true, true, true]]);
    // Wider: all of them again.
    await page.size(1440, 900);
    equal(await page.run(async () => { await T.until(() => names().length === 3, 'the other windows'); return names().length; }), 3);
  },

  async 'Sessions: where someone reads stays in view when a window changes its size'({ page }) {
    await team(page, ['Main', 'Frontend', 'Backend']);
    const r = await page.run(async () => {
      const long = Array.from({ length: 50 }, (_, k) => `Paragraph ${k + 1}. ` + 'The quick brown fox jumps over the lazy dog and runs on. '.repeat(3)).join('\n\n');
      await say('Main', '#md ' + long);
      await ended('Main');
      const sc = win('Main').$('#messages'), list = () => [...win('Main').$('#thread').querySelectorAll('.msg.assistant p')];
      const at = () => { const top = sc.getBoundingClientRect().top; return list().find((p) => p.getBoundingClientRect().bottom > top + 2).textContent.slice(0, 13); };
      const end = () => sc.scrollHeight - sc.scrollTop - sc.clientHeight < 4;
      const r = { ends: [end()], places: [] };
      await moved(() => wkToggleBig(chat('Main')));
      r.ends.push(end());
      list()[19].scrollIntoView();
      await T.sleep(60);
      r.places.push(at());
      await moved(() => wkToggleBig(chat('Main')));
      r.places.push(at());
      await moved(() => wkMinimize(chat('Main')));
      await moved(() => wkActivate(chat('Main')));
      r.places.push(at());
      location.hash = '#/';
      await T.sleep(100);
      location.hash = '#/w/' + WK.id;
      await T.sleep(100);
      r.places.push(at());
      return r;
    });
    deepEqual(r, { ends: [true, true], places: Array(4).fill('Paragraph 20.') });
  },
};
