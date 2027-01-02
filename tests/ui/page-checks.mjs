// Checks of the web page. Each one starts with a freshly loaded page and default
// settings. Functions given to `page.run` run inside the page: they see the
// page's own globals (`S`, `api`, `md`, ...) and the helpers `T` of browser.mjs.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { docx, lockedPdf, page as pageOf, pdf } from './documents.mjs';
import { LIMIT, NO_CREDIT } from './mock.mjs';
import { once, put, steps, there } from './server-checks.mjs';

const { deepEqual, equal, ok, match } = assert;

/// Turned back into a file inside the page.
const b64 = (file) => file.toString('base64');

async function emptyPlanner(api) {
  const { items, trash } = (await api.call('/api/planner')).value;
  for (const i of items) await api.call('/api/planner/items/' + i.id, 'DELETE');
  for (const i of [...items, ...trash]) await api.call(`/api/planner/items/${i.id}?forever=true`, 'DELETE');
}

export const pageChecks = {
  // ---- What the model writes

  async 'Claude leaves no empty box when it thinks without a word'({ page, api, mock }) {
    await api.call('/api/connections/silent', 'PUT', { kind: 'anthropic', base_url: mock.url.replace(/\/v1$/, ''), models: ['claude-x'] });
    const boxes = await page.run(async () => {
      await T.open(await T.chat(null, { model: 'silent/claude-x' }));
      send('#silent');
      await T.until(() => $('#thread .msg.assistant .md')?.innerText.trim() === 'ok', 'the answer');
      return document.querySelectorAll('#thread details.thinking').length;
    });
    mock.enough.add('silent');
    await page.run(() => T.until(() => !S.busy, 'the end'));
    await api.call('/api/connections/silent', 'DELETE');
    equal(boxes, 0);
  },

  async 'Model text cannot add scripts or attributes'({ page }) {
    const bad = await page.run(() => {
      const allowed = ['class', 'href', 'target', 'rel', 'alt', 'title', 'data-src', 'style', 'type', 'data-copy-code', 'start'];
      const inputs = [
        '![a https://x/onerror=window.__x=1// b](/api/images/img_x.png)',
        '[https://a/onmouseover=1 x](https://b)',
        '![`"onerror=1`](/api/images/img_x.png)',
        '![ https://x/"onerror=alert(1) ](/api/images/img_x.png)',
        '[a](https://x/*onclick=1*)',
        '[a *b](https://x/*c) https://q/*onload=1*',
        '\u00000\u0000 `<img src=x onerror=1>`',
        '<img src=x onerror=1>',
        '[x](javascript:alert(1))',
        '[_ https://x/style=a_ ](https://y/_onclick=1_)',
      ];
      return inputs.filter((s) => [...T.html(s).querySelectorAll('*')].some((e) =>
        [...e.attributes].some((a) => !allowed.includes(a.name))
        || (e.tagName === 'A' && e.querySelector('a'))
        || /^javascript/i.test(e.getAttribute('href') || '')));
    });
    deepEqual(bad, []);
  },

  async 'Planner page: Today, quick add, the panel, trash'({ page, api }) {
    const r = await page.run(async () => {
      const r = {};
      const add = (body) => api('/api/planner/items', { method: 'POST', body });
      const today = plToday();
      await add({ title: 'Late one', when: plAfter(today, -2) });
      await add({ title: 'Some day' });
      await add({ kind: 'event', title: 'Trip', when: plAfter(today, -1), end: plAfter(today, 1) });
      const meet = await add({ kind: 'event', title: 'Meet', when: plAfter(today, 2) + 'T10:00', end: plAfter(today, 2) + 'T10:45' });
      const text = () => $('.pn-body').innerText;
      const get = async (title) => (await api('/api/planner')).items.find((i) => i.title === title);
      const row = (title) => [...document.querySelectorAll('.pn-row')].find((e) => e.querySelector('.pn-title').textContent === title);
      const prop = (label) => $(`#pn-detail [aria-label^="${label}:"]`);
      const pick = async (label, value) => { prop(label).click(); T.button('#menu-root', value).click(); await T.sleep(150); };
      const date = async (label, day, time = '') => {
        prop(label).click();
        const [d, t] = document.querySelectorAll('#menu-root input');
        d.value = day; t.value = time;
        closeMenu();
        await T.sleep(150);
      };

      $('#nav-planner').click();
      await T.until(() => row('Late one'), 'Today');
      r.today = [/Overdue1?\s*1?[\s\S]*Late one[\s\S]*Today[\s\S]*Trip[\s\S]*Next 7 days[\s\S]*Meet[\s\S]*10:00–10:45/.test(text()), text().includes('Some day')];
      // Under its days an event is listed once, with its end.
      r.trip = [document.querySelectorAll('.pn-row .pn-title').length, /until Tomorrow/.test(row('Trip').innerText)];
      r.composer = getComputedStyle($('#composer-wrap')).display;
      const box = $('.pn-add input');
      box.value = 'Quick <i>one</i>'; box.dispatchEvent(new Event('input'));
      $('.pn-add').requestSubmit();
      await T.until(() => row('Quick <i>one</i>'), 'the new task');
      r.quick = [(await get('Quick <i>one</i>')).when === today, box.value];
      row('Quick <i>one</i>').querySelector('.pn-check').click();
      await T.until(() => row('Quick <i>one</i>').classList.contains('done'), 'the tick');

      // A moved event stays as long. What a chat changed meanwhile stays too.
      row('Meet').querySelector('.pn-open').click();
      r.eventProps = [...document.querySelectorAll('.pn-plabel')].map((e) => e.textContent).join();
      await api('/api/planner/items/' + meet.id, { method: 'PATCH', body: { notes: 'from a chat' } });
      await date('Starts', plAfter(today, 3), '23:30');
      const m = await get('Meet');
      r.meet = [m.when === plAfter(today, 3) + 'T23:30', m.end === plAfter(today, 4) + 'T00:15', m.notes];

      // Something new waits for Add, and needs a title.
      T.button('.page-head', 'New').click();
      await pick('Type', 'Event');
      T.button('#pn-detail', 'Add').click();
      await T.sleep(150);
      r.open = PL.open;
      await date('Starts', plAfter(today, 1));
      const title = $('.pn-dtitle');
      title.value = 'Party'; title.dispatchEvent(new Event('input'));
      T.button('#pn-detail', 'Add').click();
      await T.until(() => PL.open && PL.open !== 'new', 'it to be added');
      const party = await get('Party');
      r.party = [party.kind, party.when === plAfter(today, 1), PL.open === party.id];

      row('Late one').querySelector('.pn-open').click();
      $('#pn-detail [aria-label="Delete"]').click();
      await T.until(() => !row('Late one'), 'the task to go');
      r.closed = $('#pn-detail').hidden;
      location.hash = '#/planner/trash';
      await T.until(() => S.view === 'planner' && PL.tab === 'trash' && row('Late one'), 'the trash');
      T.button('.pn-body', 'Restore').click();
      await T.until(() => !row('Late one'), 'it to be restored');
      r.restored = !!(await get('Late one'));
      $('#new-chat').click();
      await T.until(() => S.view === 'chat', 'the chat');
      r.back = getComputedStyle($('#composer-wrap')).display !== 'none' && !$('#pn-detail');
      return r;
    });
    await emptyPlanner(api);
    deepEqual(r, { today: [true, false], trip: [3, true], composer: 'none', quick: [true, ''], eventProps: 'Starts,Ends,Repeats,Project,Tags,Type', meet: [true, true, 'from a chat'],
      open: 'new', party: ['event', true, true], closed: true, restored: true, back: true });
  },

  async 'Planner page: the table edits, filters and sorts, and the board follows'({ page, api }) {
    const p = (await api.call('/api/projects', 'POST', { name: 'Garden' })).value;
    const add = (body) => api.call('/api/planner/items', 'POST', body);
    await add({ title: 'Plant trees', project: p.id, priority: 'high', tags: ['Outside'], when: '2030-05-01' });
    await add({ title: 'Read', notes: 'a book', add_subtasks: ['chapter one'], when: '2030-04-01', priority: 'low' });
    await add({ title: 'Archive', status: 'done' });
    equal((await add({ title: 'x', project: 'nope' })).status, 400);
    await page.load('#/planner/list', { clear: true });
    const r = await page.run(async () => {
      const r = {};
      const titles = (root = '.pn-body') => [...document.querySelectorAll(root + ' .pn-title')].map((e) => e.textContent);
      const get = async (title) => (await api('/api/planner')).items.find((i) => i.title === title);
      const row = (title) => [...document.querySelectorAll('tr[data-id]')].find((e) => e.querySelector('.pn-title')?.textContent === title);
      const cell = (title, label) => row(title).querySelector(`[aria-label^="${label}:"]`);
      const pick = async (value) => { T.button('#menu-root', value).click(); await T.sleep(150); };
      const filter = async (name, value) => { document.querySelector(`[data-key="f.${name}"]`).click(); await pick(value); closeMenu(); return titles(); };
      await T.until(() => titles().length === 2 && $('[data-key="f.project"]'), 'the table');
      r.start = titles(); // by date; what is done is folded away
      r.row = [...row('Plant trees').querySelectorAll('.pn-val')].map((e) => e.textContent.replace(/\S+ \S+ \S+ 2030|.*2030.*/, 'date'));

      // Every cell is an editor.
      cell('Read', 'Status').click(); await pick('Doing');
      cell('Read', 'Priority').click(); await pick('Medium');
      cell('Read', 'Project').click(); await pick('Garden');
      cell('Read', 'Due').click();
      $('#menu-root input').value = '2030-06-01'; closeMenu(); await T.sleep(150);
      cell('Read', 'Due').click(); // Esc changes nothing
      $('#menu-root input').value = '2031-01-01';
      $('#menu-root input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await T.sleep(100);
      cell('Read', 'Tags').click();
      let q = $('#menu-root .pn-input');
      q.value = 'Cosy'; q.dispatchEvent(new Event('input'));
      q.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await T.until(() => plTagOf('Cosy'), 'the new tag');
      $('#menu-root [aria-label="Outside"]').click(); await T.sleep(150);
      let i = await get('Read');
      r.edited = [i.status, i.priority, i.project === PL.items.find((x) => x.title === 'Plant trees').project, i.when, i.tags.join()];

      // A tag is renamed and coloured everywhere.
      $('#menu-root [aria-label="Edit tag Outside"]').click();
      $('#menu-root [aria-label="red"]').click();
      await T.until(() => $('#menu-root [aria-label="Edit tag Outside"]'), 'the colour');
      $('#menu-root [aria-label="Edit tag Outside"]').click();
      $('#menu-root .pn-input').value = 'Outdoors'; T.button('#menu-root', 'Save').click();
      await T.until(() => plTagOf('Outdoors'), 'the new name');
      closeMenu();
      r.tag = [cell('Plant trees', 'Tags').textContent, cell('Plant trees', 'Tags').querySelector('.c-red') !== null];

      // The name: a refused one puts the old one back.
      const rename = async (from, to) => {
        row(from).querySelector('.pn-ren').click();
        const f = $('.pn-rename');
        f.value = to; f.dispatchEvent(new Event('input'));
        f.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await T.sleep(250);
        return titles();
      };
      T.rules.push([/PATCH/, { status: 500 }]);
      r.refused = await rename('Read', 'Lost');
      T.rules.length = 0;
      r.empty = await rename('Read', ' ');
      r.renamed = await rename('Read', 'Read more');

      // Sorting: up, down, off; the empty ones stay last.
      const sort = (k) => { $(`[data-key="h.${k}"]`).click(); return titles(); };
      await api('/api/planner/items', { method: 'POST', body: { title: 'Empty' } });
      await loadPlanner();
      r.sort = [sort('priority'), sort('priority'), sort('priority'), sort('title')];
      r.aria = $('th.pc-title').getAttribute('aria-sort');

      const search = (v) => { const q = $('.page-search input'); q.value = v; q.dispatchEvent(new Event('input')); return titles(); };
      r.search = [search('BOOK'), search('#outdoors'), search('chapter'), search('zzz'), search('archive'), search('').length];
      r.status = await filter('status', 'Doing');
      r.two = await filter('status', 'To do');
      T.button('.pn-filters', 'Clear').click();
      r.priority = await filter('priority', 'High');
      T.button('.pn-filters', 'Clear').click();
      r.due = await filter('due', 'No date');
      T.button('.pn-filters', 'Clear').click();
      document.querySelector('[data-key="f.due"]').click();
      const from = $('#menu-root [aria-label="Due from"]');
      from.value = '2030-05-15'; from.dispatchEvent(new Event('change'));
      closeMenu();
      r.range = titles();
      T.button('.pn-filters', 'Clear').click();
      r.project = await filter('project', 'Garden');

      // A new task fits the filters. The board has the same ones, and so has a new start.
      const box = $('.pn-add input');
      box.value = 'Mow'; $('.pn-add').requestSubmit();
      await T.until(() => row('Mow'), 'the new task');
      return r;
    });
    deepEqual(r, {
      start: ['Read', 'Plant trees'], row: ['To do', 'High', 'date', 'Garden', 'Outside'],
      edited: ['doing', 'medium', true, '2030-06-01', 'Cosy,Outside'], tag: ['Outdoors', true],
      refused: ['Plant trees', 'Read'], empty: ['Plant trees', 'Read'], renamed: ['Plant trees', 'Read more'],
      sort: [['Plant trees', 'Read more', 'Empty'], ['Read more', 'Plant trees', 'Empty'], ['Plant trees', 'Read more', 'Empty'], ['Empty', 'Plant trees', 'Read more']], aria: 'ascending',
      search: [['Read more'], ['Plant trees', 'Read more'], ['Read more'], [], ['Archive'], 3],
      status: ['Read more'], two: ['Empty', 'Plant trees', 'Read more'], priority: ['Plant trees'], due: ['Empty'], range: ['Read more'], project: ['Plant trees', 'Read more'],
    });
    // On a phone the names have the most room, and nothing sticks out.
    await page.size(390, 700);
    await page.load('#/planner/list');
    const phone = await page.run(async () => {
      await T.until(() => $('.pn-table .pn-open'), 'the narrow table');
      const wide = (q) => $(q).getBoundingClientRect().width;
      return [wide('td.pc-title') > 130, wide('.pn-table') <= wide('.pn-scroll') + 1, wide('td.pc-tags')];
    });
    await page.size();
    deepEqual(phone, [true, true, 0]);
    await page.load('#/planner/board');
    const b = await page.run(async () => {
      const r = {};
      const titles = (root) => [...document.querySelectorAll(root + ' .pn-title')].map((e) => e.textContent);
      await T.until(() => titles('[data-status="todo"]').length === 2, 'the board');
      r.board = [titles('[data-status="todo"]'), titles('[data-status="doing"]'), titles('[data-status="done"]')];
      // A column adds to itself, and keeps the keyboard for the next one.
      const f = $('[data-status="doing"] input');
      f.focus(); f.value = 'Dig'; f.dispatchEvent(new Event('input'));
      f.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await T.until(() => titles('[data-status="doing"]').length === 2, 'the new card');
      const dig = PL.items.find((i) => i.title === 'Dig');
      r.added = [dig.status, !!dig.project, document.activeElement.value, document.activeElement === $('[data-status="doing"] input')];
      const card = [...document.querySelectorAll('.pn-card')].find((c) => c.innerText.includes('Mow'));
      card.click(); // anywhere on it
      r.opened = PL.open === PL.items.find((i) => i.title === 'Mow').id;
      await plDelete(dig);
      const dataTransfer = new DataTransfer();
      card.dispatchEvent(new DragEvent('dragstart', { dataTransfer, bubbles: true }));
      $('[data-status="done"]').dispatchEvent(new DragEvent('drop', { dataTransfer, bubbles: true, cancelable: true }));
      await T.until(() => titles('[data-status="done"]').length, 'the dropped card');
      // And without a mouse. When the server refuses, the card stays where it is.
      T.rules.push([/PATCH/, { status: 500 }]);
      const move = async (to) => { $('[data-status="doing"] .icon-btn').click(); T.button('#menu-root', to).click(); await T.sleep(250); };
      await move('Done');
      r.refused = titles('[data-status="doing"]');
      T.rules.length = 0;
      await move('Done');
      r.done = titles('[data-status="done"]');
      return r;
    });
    await emptyPlanner(api);
    await api.call('/api/projects/' + p.id, 'DELETE');
    deepEqual(b, { added: ['doing', true, '', true], opened: true, board: [['Mow', 'Plant trees'], ['Read more'], []], refused: ['Read more'], done: ['Mow', 'Read more'] });
  },

  async 'Planner board: long columns come in parts, and a filter says what it hides'({ page, api }) {
    for (let n = 0; n < 60; n += 10) await Promise.all(Array.from({ length: 10 }, (_, k) => api.call('/api/planner/items', 'POST', { title: 'Card ' + (n + k), tags: ['a', 'b', 'c', 'd', 'e'] })));
    await page.load('#/planner/board', { clear: true });
    const r = await page.run(async () => {
      const cards = () => document.querySelectorAll('[data-status="todo"] .pn-card').length;
      await T.until(cards, 'the cards');
      const r = [cards(), $('.pn-meta').textContent];
      T.button('.pn-cards', 'Show more (10 left)').click();
      r.push(cards());
      PL.filter.status = ['doing'];
      drawPlanner();
      r.push(cards(), $('[data-status="todo"] .pn-none').textContent, $('[data-status="doing"] .pn-none').textContent);
      return r;
    });
    await emptyPlanner(api);
    deepEqual(r, [50, 'abc+2', 60, 0, 'Hidden by the status filter', 'No tasks']);
  },

  async 'Planner calendar: tasks and events in their month, adding, moving, filters'({ page, api }) {
    const add = async (body) => (await api.call('/api/planner/items', 'POST', body)).value;
    await add({ title: 'Tax', when: '2030-05-14T09:00', priority: 'high' });
    await add({ title: 'No date' });
    await add({ kind: 'event', title: 'Trip', when: '2030-05-10', end: '2030-05-14' }); // over a weekend
    await add({ kind: 'event', title: 'Party', when: '2030-05-22T20:00', end: '2030-05-23T00:00' });
    for (let n = 0; n < 7; n++) await add({ title: 'Many ' + n, when: '2030-05-29' });
    await page.load('#/planner/calendar', { clear: true });
    const r = await page.run(async () => {
      const r = {};
      const cell = (day) => $(`[data-key="d.${day}"]`);
      const bars = (title) => [...document.querySelectorAll('.pn-bar2')].filter((b) => b.querySelector('.pn-title').textContent === title);
      const get = (title) => PL.items.find((i) => i.title === title);
      const key = (el, k) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
      // The days a bar lies over.
      const days = (b) => { const x = b.getBoundingClientRect(); return [...b.parentNode.querySelectorAll('.pn-cell')].filter((c) => { const y = c.getBoundingClientRect(); return y.left < x.right - 5 && y.right > x.left + 5; }).map((c) => c.dataset.day.slice(8)); };
      await T.until(() => $('.pn-cell'), 'the calendar');
      r.now = [!!$('.pn-cell.today'), PL.month === plToday().slice(0, 7)];
      $('[data-key="next"]').click();
      r.next = PL.month === plMonthAfter(plToday().slice(0, 7), 1);
      PL.month = '2030-05'; drawPlanner();
      r.weeks = [plWeeks('2026-02').length, plWeeks('2030-05').every((w) => w.length === 7), plWeeks('2030-05').flat().includes('2030-05-31'), plMonthAfter('2026-12', 1), plMonthAfter('2026-01', -1)];
      r.trip = [bars('Trip').flatMap(days).join(), bars('Trip').length > 1];
      // The first free line is used, also before something longer.
      const at = (title, when, end) => ({ kind: end ? 'event' : 'task', title, when, end, priority: 'none', created: 1 });
      r.lanes = plLanes([at('a', '2030-05-07'), at('b', '2030-05-08'), at('c', '2030-05-10'), at('long', '2030-05-08', '2030-05-10')], Array.from({ length: 7 }, (_, n) => plAfter('2030-05-05', n))).map((x) => x.i.title + x.lane).sort().join();
      r.party = bars('Party').flatMap(days).join(); // it ends at midnight
      r.hidden = [bars('No date').length, $('.pn-calmore').textContent, document.querySelectorAll('.pn-bar2[aria-label*="Many"]').length];
      $('.pn-calmore').click();
      r.list = document.querySelectorAll('#menu-root .mi').length;
      closeMenu();

      // A click on a day adds there. Another click moves the new one, with what was typed.
      cell('2030-05-02').click();
      const title = () => $('.pn-dtitle');
      title().value = 'Call Budi'; title().dispatchEvent(new Event('input'));
      cell('2030-05-03').click();
      r.draft = [title().value, PL.draft.when, cell('2030-05-03').classList.contains('on')];
      key(title(), 'Enter');
      await T.until(() => bars('Call Budi').length, 'the new task');
      r.added = [get('Call Budi').when, days(bars('Call Budi')[0]).join()];
      plClose();
      cell('2030-05-06').click(); plClose();
      r.back = document.activeElement === cell('2030-05-06');
      key(document.activeElement, 'ArrowDown'); key(document.activeElement, 'ArrowRight');
      r.keys = document.activeElement.dataset.day;

      // Dragged by the days between where it was taken and where it is put.
      const drag = async (bar, from, to) => {
        const dataTransfer = new DataTransfer(), at = (day) => { const x = cell(day).getBoundingClientRect(); return { clientX: x.left + 9, clientY: x.top + 40, dataTransfer, bubbles: true, cancelable: true }; };
        bar.dispatchEvent(new DragEvent('dragstart', at(from)));
        cell(to).dispatchEvent(new DragEvent('drop', at(to)));
        await T.sleep(250);
      };
      await drag(bars('Tax')[0], '2030-05-14', '2030-05-16');
      await drag(bars('Trip').at(-1), '2030-05-14', '2030-05-15');
      r.moved = [get('Tax').when, get('Trip').when, get('Trip').end];

      const titles = () => [...new Set([...document.querySelectorAll('.pn-bar2 .pn-title')].map((e) => e.textContent))].sort().join();
      const filter = (v) => { PL.filter = { ...PL_FILTER, ...v }; drawPlanner(); return titles(); };
      r.filters = [filter({ priority: ['high'] }), filter({ due: 'range', from: '2030-05-20', to: '2030-05-23' })];
      filter({});
      const q = $('.page-search input'); q.value = 'trip'; q.dispatchEvent(new Event('input'));
      r.search = titles();
      r.sort = !!$('[data-key="f.sort"]');
      return r;
    });
    await page.size(390, 700);
    await page.load('#/planner/calendar');
    const phone = await page.run(async () => { await T.until(() => $('.pn-cell'), 'the calendar'); const m = $('#messages');
      const fits = m.scrollWidth <= m.clientWidth;
      // A tap on a day with something on it lists that first; the bars are too small to hit.
      PL.query = ''; PL.month = '2030-05'; drawPlanner();
      $('[data-key="d.2030-05-29"]').click();
      const list = [...document.querySelectorAll('#menu-root .mi')].map((e) => e.innerText.trim());
      T.button('#menu-root', 'Add a task').click();
      return [fits, getComputedStyle($('.pn-bar2')).pointerEvents, list.length, PL.draft.when];
    });
    await page.size();
    await emptyPlanner(api);
    deepEqual(phone, [true, 'none', 8, '2030-05-29']);
    deepEqual(r, { now: [true, true], next: true, weeks: [r.weeks[0], true, true, '2027-01', '2025-12'], trip: ['10,11,12,13,14', true], lanes: 'a0,b1,c1,long0', party: '22', hidden: [0, '+3 more', 4], list: 8, // the seven, and "Add a task"
      draft: ['Call Budi', '2030-05-03', true], added: ['2030-05-03', '03'], back: true, keys: '2030-05-14', moved: ['2030-05-16T09:00', '2030-05-11', '2030-05-15'],
      filters: ['Tax', 'Party'], search: 'Trip', sort: false });
  },

  async 'Planner: leaving a field with a click saves it, and the click still counts'({ page, api }) {
    await api.call('/api/planner/items', 'POST', { title: 'Old name' });
    await page.load('#/planner/list', { clear: true });
    await page.run(async () => { await T.until(() => $('.pn-table .pn-open'), 'the table'); $('.pn-table .pn-open').click(); });
    const type = (v) => page.run((v) => { const t = $('.pn-dtitle'); t.focus(); t.value = v; t.dispatchEvent(new Event('input')); }, v);
    await type('New name');
    await page.click(() => $('.pn-table .pc-status .pn-val'));
    const table = await page.run(() => [PL.items[0].title, !!$('#menu-root .pn-pop')]);
    await page.run(async () => { closeMenu(); plClose(); location.hash = '#/planner/calendar'; await T.until(() => $('.pn-cell'), 'the calendar'); });
    await page.click(() => document.querySelectorAll('.pn-cell')[8]);
    await type('Typed');
    await page.click(() => document.querySelectorAll('.pn-cell')[9]);
    const day = await page.run(() => [PL.draft?.title, PL.draft?.when === document.querySelectorAll('.pn-cell')[9].dataset.day, document.activeElement === $('.pn-dtitle')]);
    await emptyPlanner(api);
    deepEqual([table, day], [['New name', true], ['Typed', true, true]]);
  },

  async 'Planner: a project page shows its tasks, and opens them there'({ page, api }) {
    const [p, other] = [(await api.call('/api/projects', 'POST', { name: 'Garden' })).value, (await api.call('/api/projects', 'POST', { name: 'House' })).value];
    const add = (body) => api.call('/api/planner/items', 'POST', body);
    await add({ title: 'Plant', project: p.id, when: '2030-05-01', priority: 'high' });
    await add({ title: 'Dug', project: p.id, status: 'done' });
    await add({ title: 'Past fair', kind: 'event', project: p.id, when: '2020-01-01' });
    await add({ title: 'Paint', project: other.id });
    await add({ title: 'Loose' });
    await page.load('#/p/' + p.id, { clear: true });
    const r = await page.run(async (otherId) => {
      const r = {};
      const titles = () => [...document.querySelectorAll('.pn-pcard .pn-title')].map((e) => e.textContent);
      const add = async (v) => { const f = $('.pn-pcard input'); f.focus(); f.value = v; f.dispatchEvent(new Event('input')); f.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); await T.until(() => titles().includes(v), v); };
      await T.until(() => titles().length, 'the tasks');
      r.start = [titles(), $('.pn-pfoot').innerText.replace(/\s+/g, ' ').trim()];
      const input = $('#input');
      await add('Water');
      r.added = PL.items.find((i) => i.title === 'Water').project === S.project.project.id;
      $('.pn-pcard .pn-open').click();
      r.open = [$('.pn-dtitle').value, S.view, $('#input') === input];
      $('#pn-detail .pn-check, #pn-detail [aria-label^="Status"]').click();
      T.button('#menu-root', 'Done').click();
      await T.until(() => !titles().includes('Plant'), 'the finished one to go');
      plClose();
      r.closed = $('#pn-detail').hidden;
      $('.pn-pcard [data-key="new"]').click();
      r.draft = PL.draft.project === S.project.project.id;
      location.hash = '#/p/' + otherId;
      await T.until(() => titles().join() === 'Paint', 'the other project');
      r.other = $('#pn-detail')?.hidden ?? true;
      T.button('.pn-pfoot', 'Open in Schedule').click();
      await T.until(() => $('.pn-table .pn-title'), 'the planner');
      r.planner = [...document.querySelectorAll('.pn-table .pn-title')].map((e) => e.textContent);
      return r;
    }, other.id);
    await emptyPlanner(api);
    for (const x of [p, other]) await api.call('/api/projects/' + x.id, 'DELETE');
    deepEqual(r, { start: [['Plant'], '1 done Open in Schedule'], added: true, open: ['Plant', 'project', true], closed: true, draft: true, other: true, planner: ['Paint'] });
  },

  async 'Planner: reminders are set in the settings, and a click on one opens it'({ page, api }) {
    const made = (await api.call('/api/planner/items', 'POST', { title: 'Reminded', when: '2030-01-01' })).value;
    await page.load('#/', { clear: true });
    const r = await page.run(async (id) => {
      const r = {};
      openSettings('personalization');
      const row = (name) => [...document.querySelectorAll('.st-row')].find((e) => e.querySelector('.st-label > div').textContent === name);
      await T.until(() => row('Reminders'), 'the setting');
      const saved = async (test, what) => { // the server has it
        for (let i = 0; i < 100; i++) { if (test((await api('/api/planner')).reminders)) return; await T.sleep(50); }
        throw new Error('not saved: ' + what);
      };
      const before = row('Tasks and events with a time').querySelector('select'), at = $('input[type=time]');
      r.start = [before.value, at.value, row('Reminders').querySelector('.switch').getAttribute('aria-checked')];
      before.value = '60'; before.dispatchEvent(new Event('change'));
      await saved((v) => v.before === 60, 'the time before');
      at.value = '07:30'; at.dispatchEvent(new Event('change'));
      await saved((v) => v.at === '07:30' && v.before === 60, 'the time of day');
      row('Reminders').querySelector('.switch').click();
      await saved((v) => !v.on, 'off');
      await T.until(() => !at.offsetParent, 'the rest to go');
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await T.until(() => !$('.settings'), 'the settings to close');
      for (let i = 0; i < 2; i++) {
        location.hash = '#/planner/item/' + id;
        await T.until(() => $('.pn-dtitle')?.value === 'Reminded', 'the item');
        plClose();
      }
      r.hash = location.hash;
      return r;
    }, made.id);
    await api.call('/api/planner/settings', 'PUT', { reminders: { on: true, at: '09:00', before: 15 } });
    await emptyPlanner(api);
    deepEqual(r, { start: ['15', '09:00', 'true'], hash: '#/planner' });
  },

  async 'Planner panel: description, subtasks and comments save by themselves'({ page, api }) {
    await api.call('/api/planner/items', 'POST', { title: 'Move', notes: 'Old <img src=x onerror=1> **plan**' });
    await page.load('#/planner/list', { clear: true });
    const r = await page.run(async () => {
      const r = {};
      const item = async () => (await api('/api/planner')).items[0];
      const panel = (s) => $('#pn-detail ' + s);
      const type = (el, v) => { el.focus(); el.value = v; el.dispatchEvent(new Event('input')); };
      const enter = (el) => el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await T.until(() => $('.pn-table .pn-open'), 'the table');
      $('.pn-table .pn-open').click();
      r.md = [panel('.pn-md strong').textContent, !!panel('.pn-md img[onerror]')];

      // While it is written, a change from elsewhere redraws the page: nothing is lost.
      T.button('#pn-detail', 'Edit').click();
      type(panel('.pn-notes'), 'New plan ');
      panel('.pn-notes').setSelectionRange(3, 3);
      await api('/api/planner/items/' + PL.open, { method: 'PATCH', body: { priority: 'high' } });
      await loadPlanner();
      r.writing = [panel('.pn-notes').value, document.activeElement === panel('.pn-notes'), panel('.pn-notes').selectionStart, panel('[aria-label^="Priority"]').textContent];
      await T.until(() => PL.items[0].notes === 'New plan', 'it to save by itself');
      r.still = panel('.pn-notes').value;
      // Refused: the text stays in its field.
      T.rules.push([/PATCH/, { status: 500 }]);
      type(panel('.pn-notes'), 'Newer plan');
      panel('.pn-notes').blur();
      await T.sleep(300);
      r.kept = panel('.pn-notes')?.value;
      T.rules.length = 0;
      panel('.pn-notes').focus(); panel('.pn-notes').blur();
      await T.until(() => PL.items[0].notes === 'Newer plan' && !panel('.pn-notes'), 'the second try');

      for (const t of ['Pack', 'Rent a van']) { const f = panel('[aria-label="Add a subtask"]'); type(f, t); enter(f); }
      await T.until(() => PL.items[0].subtasks.length === 2, 'the subtasks');
      r.focus = document.activeElement.getAttribute('aria-label');
      panel('[aria-label="Done: Pack"]').click();
      await T.until(() => PL.items[0].subtasks[0].done, 'the tick');
      const sub = document.querySelectorAll('#pn-detail [aria-label="Subtask"]')[1];
      type(sub, 'Borrow a van'); enter(sub);
      await T.until(() => PL.items[0].subtasks[1].title === 'Borrow a van', 'the new title');
      const c = panel('[aria-label="Add a comment"]');
      type(c, 'Budi **helps**'); enter(c);
      await T.until(() => panel('.pn-comment strong'), 'the comment');
      r.marks = [...document.querySelectorAll('.pn-table .pn-mark')].map((e) => e.title);

      // Esc: first the field, then the panel.
      const esc = () => (document.activeElement || document.body).dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      type(panel('.pn-dtitle'), 'Nope');
      esc(); r.esc = [panel('.pn-dtitle').value, !!PL.open];
      esc(); r.esc.push(PL.open, document.activeElement === $('.pn-table .pn-open'));
      const i = await item();
      r.saved = [i.title, i.notes, i.priority, i.subtasks.map((s) => s.title + s.done).join(), i.comments[0].source + ': ' + i.comments[0].text];
      return r;
    });
    await emptyPlanner(api);
    deepEqual(r, {
      md: ['plan', false], writing: ['New plan ', true, 3, 'High'], still: 'New plan ', kept: 'Newer plan', focus: 'Add a subtask',
      marks: ['1 of 2 subtasks done', '1 comment', 'Has a description'], esc: ['Move', true, null, true],
      saved: ['Move', 'Newer plan', 'high', 'Packtrue,Borrow a vanfalse', 'user: Budi **helps**'],
    });
  },

  async 'Planner: a change shows as one line, and the access can be set'({ page, api }) {
    const line = await page.run(async () => {
      await T.open(await T.chat('#tool Planner {"action":"add","title":"Buy <b>milk</b>","when":"2030-01-05"}'));
      await T.until(() => document.querySelector('.mem-note'), 'the line');
      const el = document.querySelector('.mem-note');
      return [el.innerText, el.querySelectorAll('b').length];
    });
    match(line[0], /Added to schedule\s+Buy <b>milk<\/b> · due Sat 2030-01-05/);
    equal(line[1], 0);
    await page.run(async () => {
      openSettings('personalization');
      await T.until(() => document.querySelector('[aria-label="Schedule access"]'), 'the setting');
      const s = document.querySelector('[aria-label="Schedule access"]');
      s.value = 'read';
      s.dispatchEvent(new Event('change'));
    });
    let access;
    for (let i = 0; i < 40 && access !== 'read'; i++) { await new Promise((r) => setTimeout(r, 50)); ({ access } = (await api.call('/api/planner')).value); }
    equal(access, 'read');
    await api.call('/api/planner/settings', 'PUT', { access: 'write' });
  },

  async 'A script in a reply does not run'({ page }) {
    const ran = await page.run(async () => {
      window.__x = 0;
      await T.open(await T.chat('#md ![a https://x/onerror=window.__x=1// b](/api/images/img_x.png)'));
      await T.sleep(700);
      return window.__x;
    });
    equal(ran, 0);
  },

  async 'Markdown: text styles, lists, tables'({ page }) {
    const r = await page.run(() => ({
      styles: md('**b** *i* ~~d~~ `c` __x__ _y_'),
      lists: md('- a\n- b\n\n1. x\n2. y'),
      nested: T.html('- a\n  - b\n- c').querySelectorAll('ul ul li').length,
      table: [...T.html('| a | b |\n|---|--:|\n| 1 | 2 |').querySelectorAll('td')].map((e) => e.innerText ?? e.textContent),
      lines: md('one\ntwo'),
    }));
    match(r.styles, /<strong>b<\/strong> <em>i<\/em> <del>d<\/del> <code>c<\/code> <strong>x<\/strong> <em>y<\/em>/);
    equal(r.lists, '<ul><li>a</li><li>b</li></ul><ol><li>x</li><li>y</li></ol>');
    equal(r.nested, 1);
    deepEqual(r.table, ['1', '2']);
    match(r.lines, /one<br>two/);
  },

  async 'Markdown: links keep their address'({ page }) {
    const links = await page.run(() => ['see https://h/a_b_c/d*e*f.', '[w](https://en.org/Foo_(bar))', '[w](https://h/x "T")', '(https://h/p(1))', 'https://h/?a=1&b=2', '**bold [l](https://h/_a_)**']
      .map((s) => T.html(s).querySelector('a')?.getAttribute('href')));
    deepEqual(links, ['https://h/a_b_c/d*e*f', 'https://en.org/Foo_(bar)', 'https://h/x', 'https://h/p(1)', 'https://h/?a=1&b=2', 'https://h/_a_']);
  },

  async 'Markdown: code blocks end where they should'({ page }) {
    const blocks = await page.run(() => ['```\n```js\nx\n```\nafter', '````md\n```\na\n```\n````\nz'].map((s) => T.html(s).querySelectorAll('.code').length));
    deepEqual(blocks, [1, 1]);
  },

  async 'Markdown: what belongs to a point of a list stays in it'({ page }) {
    const r = await page.run(() => ['- a\n\tb', '1. a\n\t- b\n\t\t- c\n2. d', '1. a\n\n\t```sh\n\tnpm test\n\t```\n2. b', '1. a\n\n   ```py\n   import os\n\n\n   def f():\n       pass\n   ```\n\n2. b',
      '- ```js\n  x\n  ```\n- b', '- a\n\n\n- b', 'a:\n\n  ```\n  b\n    c\n  ```']
      .map((s) => md(s).replace(/<div class="code"><div.*?<\/div><pre><code>(.*?)<\/code><\/pre><\/div>/gs, (_, code) => `{${code.replace(/<[^>]*>/g, '')}}`)));
    deepEqual(r, ['<ul><li>a<p>  b</p></li></ul>', '<ol><li>a<ul><li>b<ul><li>c</li></ul></li></ul></li><li>d</li></ol>', '<ol><li>a{npm test}</li><li>b</li></ol>',
      '<ol><li>a{import os\n\n\ndef f():\n    pass}</li><li>b</li></ol>', '<ul><li>{x}</li><li>b</li></ul>', '<ul><li>a</li><li>b</li></ul>', '<p>a:</p>{b\n  c}']);
  },

  async 'Markdown: what a backslash escapes, and line breaks in a table'({ page }) {
    const r = await page.run(() => ['\\*args and \\*\\*kw\\*\\*', 'node\\_modules \\`x\\` \\<b> 1\\. \\$5', 'my\\_own\\_var', '`\\*a\\*`', 'C:\\temp\\*.txt or D:\\*.js', '..\\*.js, %TEMP%\\_x\\_y, src\\*.rs, \\d+\\.\\d', 'https://h/a\\_b', '<br>']
      .map((s) => T.html(s).firstChild.innerHTML.replace(/ target.*?>/, '>')));
    deepEqual(r, ['*args and **kw**', 'node_modules `x` &lt;b&gt; 1. $5', 'my_own_var', '<code>\\*a\\*</code>', 'C:\\temp\\*.txt or D:\\*.js', '..\\*.js, %TEMP%\\_x\\_y, src\\*.rs, \\d+\\.\\d', '<a href="https://h/a_b">https://h/a_b</a>', '<br>']);
    equal(await page.run(() => T.html('| a |\n|---|\n| x<br>y <br/> z |').querySelector('td').innerHTML), 'x<br>y <br>z');
  },

  async 'Markdown: asterisks that are not emphasis stay'({ page }) {
    const r = await page.run(() => ['*.txt and *.md', 'a * b + c * d', '**Use *.txt files**', '**a * b**', '***x***', 'x *y* **z**', '**a *b***', '*see **this***', '*.md and src/**/*.rs', '# C#', '## F# ##']
      .map((s) => md(s)));
    deepEqual(r, ['<p>*.txt and *.md</p>', '<p>a * b + c * d</p>', '<p><strong>Use *.txt files</strong></p>', '<p><strong>a * b</strong></p>',
      '<p><strong><em>x</em></strong></p>', '<p>x <em>y</em> <strong>z</strong></p>',
      '<p><strong>a <em>b</em></strong></p>', '<p><em>see <strong>this</strong></em></p>', '<p>*.md and src/**/*.rs</p>', '<h1>C#</h1>', '<h2>F#</h2>']);
  },

  async 'Markdown: tables with pipes in cells, and under a line of text'({ page }) {
    const r = await page.run(() => ['| a | b |\n|---|---|\n| `x|y` | u\\|v |', 'Results:\n| a | b |\n|---|---|\n| 1 |  |']
      .map((s) => [...T.html(s).querySelectorAll('p, td')].map((e) => e.textContent)));
    deepEqual(r, [['x|y', 'u|v'], ['Results:', '1', '']]);
  },

  async 'Dialogs: Esc and a click beside them keep what is being written'({ page }) {
    const r = await page.run(() => {
      const open = () => $('#modal-root').children.length;
      const outside = () => $('#modal-root').lastElementChild.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
      const esc = (isComposing) => document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing, bubbles: true }));
      const ta = h('textarea', {}, 'as saved');
      modal('t', ta);
      const seen = [];
      esc(true); seen.push(open());
      ta.value = 'changed'; outside(); seen.push(open());
      ta.value = 'as saved'; outside(); seen.push(open());
      return seen;
    });
    deepEqual(r, [1, 1, 0]);
  },

  async 'Markdown: very deep nesting does not crash'({ page }) {
    const ms = await page.run(() => {
      const t0 = performance.now();
      md('>'.repeat(6000) + ' x');
      md('- '.repeat(3000) + 'x');
      return performance.now() - t0;
    });
    ok(ms < 5000, `took ${ms} ms`);
  },

  async 'Odd tool input does not break the thread'({ page }) {
    await page.run(async () => {
      S.draft.permission_mode = 'bypass';
      await send('#tool Edit {"file_path":"x.txt","old_string":"a","new_string":5}');
      S.ui.expand_details = true;
      renderThread();
      applyEvent({ parts: [] }, { type: 'tool_call', id: '1', name: 'TodoWrite', input: { todos: [null] } });
      renderTodos();
    });
  },

  // ---- Replies: errors, Stop, switching

  async 'A failed reply keeps its error on screen'({ page }) {
    const boxes = await page.run(async () => {
      await send('#fail');
      await T.sleep(600);
      return [...document.querySelectorAll('.error-box')].map((e) => e.innerText);
    });
    equal(boxes.length, 1);
    match(boxes[0], /mock bad request/);
  },

  async 'Stop keeps the partial reply and says so'({ page }) {
    const r = await page.run(async () => {
      const turn = send('#slow 60');
      await T.until(() => /w5/.test(T.thread()), 'the reply to start');
      $('#stop').click();
      await turn;
      await T.sleep(400);
      return { text: T.thread(), busy: S.busy };
    });
    match(r.text, /w5/);
    match(r.text, /stopped|interrupted/i);
    equal(r.busy, false);
  },

  async 'A Stop that is faster than its message stops the reply too'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('earlier'));
      T.rules.push([/\/send$/, { delay: 500 }]);
      const turn = send('#slow 60');
      await T.until(() => !$('#stop').hidden, 'the button');
      $('#stop').click();
      await turn;
      return { text: T.thread(), busy: S.busy };
    });
    match(r.text, /stopped|interrupted/i);
    ok(!/w59/.test(r.text) && !r.busy, r.text);
  },

  async 'A retried reply does not repeat its text'({ page }) {
    const repeated = await page.run(async () => {
      let seen = false;
      const timer = setInterval(() => { if (T.thread().split('ONCE').length > 2) seen = true; }, 20);
      await send('#flaky page ' + Date.now());
      clearInterval(timer);
      return seen;
    });
    equal(repeated, false);
  },

  async 'The end of a reply keeps the place and the open cards of someone reading'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('#md ' + 'A paragraph\n\n'.repeat(80), { permission_mode: 'bypass' }));
      const turn = send('#tool LS {} #thenhang');
      await T.until(() => $('details.tool') && !$('details.tool .run'), 'the result');
      $('details.tool summary').click();
      await T.sleep(100);
      const sc = $('#messages');
      sc.scrollTop = 50;
      $('#stop').click();
      await turn;
      const r = { top: sc.scrollTop, open: $('details.tool').open };
      sc.scrollTop = sc.scrollHeight;
      await send('and now');
      return { ...r, follows: sc.scrollHeight - sc.scrollTop - sc.clientHeight < 2 };
    });
    deepEqual(r, { top: 50, open: true, follows: true });
  },

  async 'Steps in a row are one line that opens, and a quiet one says what changed'({ page, ws }) {
    const steps = [['Write', { file_path: 'fold/a.txt', content: 'one\ntwo\n' }], ['Edit', { file_path: 'fold/a.txt', old_string: 'two', new_string: 'TWO\nthree' }],
      ['Read', { file_path: 'fold/a.txt' }], ['Read', { file_path: 'fold/none.txt' }], ['Bash', { command: 'echo hi; sleep 1' }]];
    const r = await page.run(async (cwd, prompt) => {
      const id = await T.chat('', { cwd, permission_mode: 'accept-edits' });
      await T.open(id);
      const turn = send(prompt);
      await T.until(() => $('.perm'), 'the question');
      const r = { ask: $('.steps summary').innerText.trim() };
      T.button('.perm', 'Allow').click();
      await T.until(() => /^Running echo hi/.test($('.steps summary').innerText) && $('.steps > summary .run'), 'the command');
      await turn;
      await T.sleep(300);
      r.done = $('.steps summary').innerText.trim();
      r.seen = $('.steps .tool').checkVisibility({ contentVisibilityAuto: true }) && $('.steps').open;
      r.calm = [document.querySelectorAll('.perm, .steps .run, .typing').length, document.querySelectorAll('.steps').length];
      $('.steps summary').click();
      await T.sleep(50);
      r.lines = [...document.querySelectorAll('.steps-body .tool summary')].map((e) => e.innerText.replace(/\s+/g, ' ').trim());
      await send('and now');
      await T.sleep(300);
      r.open = $('.steps').open;
      return r;
    }, ws, `#steps ${JSON.stringify(steps)} #then Done.`);
    match(r.ask, /^Edited a\.txt, read none\.txt\s+· 1 failed$/, 'the command did not run yet');
    match(r.done, /^Edited a\.txt, ran a command, read none\.txt\s+· 1 failed$/);
    deepEqual([r.seen, r.calm, r.open], [false, [0, 1], true]);
    deepEqual(r.lines, ['Write fold/a.txt', 'Edit fold/a.txt +2 −1', 'Read fold/a.txt', 'Read fold/none.txt failed', 'Bash echo hi; sleep 1']);
  },

  async 'Switching away and back follows the running reply'({ page }) {
    const r = await page.run(async () => {
      const other = await T.chat('BBB');
      send('#slow 35');
      await T.until(() => /w4/.test(T.thread()), 'the reply to start');
      const id = S.chat.id;
      await T.open(other);
      const clean = !/w4/.test(T.thread()) && !S.busy;
      await T.open(id);
      await T.until(() => S.busy && /w5/.test(T.thread()), 'the reply to continue');
      await T.until(() => !S.busy, 'the reply to end');
      await T.sleep(300);
      return { clean, complete: /w34/.test(T.thread()), copies: T.thread().split('w10 ').length - 1 };
    });
    deepEqual(r, { clean: true, complete: true, copies: 1 });
  },

  async 'A running reply and its approval come back when the connection breaks twice'({ page }) {
    const r = await page.run(async () => {
      const real = window.fetch;
      let breaks = 2;
      window.fetch = async (url, o) => {
        const res = await real(url, o);
        if (!breaks || !/\/(send|live)(\?|$)/.test(url)) return res;
        breaks--;
        const reader = res.body.getReader();
        const lost = T.sleep(400).then(() => { throw new TypeError('network error'); });
        lost.catch(() => {});
        return new Response(new ReadableStream({ pull: (c) => Promise.race([reader.read(), lost]).then((x) => (x.done ? c.close() : c.enqueue(x.value))) }), { headers: res.headers });
      };
      await T.open(await T.chat('earlier'));
      send('#tool Bash ' + JSON.stringify({ command: 'echo 1' }));
      await T.until(() => !breaks, 'the second connection');
      await T.sleep(2200);
      const r = { card: !!$('.perm'), errors: document.querySelectorAll('.error-box').length, sent: S.items.filter((x) => x.role === 'user').length };
      $('#stop').click();
      await T.until(() => !S.busy, 'the end');
      return r;
    });
    deepEqual(r, { card: true, errors: 0, sent: 2 });
  },

  async 'The last chat opened wins over a slower one'({ page }) {
    const r = await page.run(async () => {
      const a = await T.chat('AAA'), b = await T.chat('BBB');
      T.rules.push([new RegExp(`GET /api/chats/${a}$`), { delay: 700 }]);
      location.hash = '#/c/' + a;
      await T.sleep(100);
      location.hash = '#/c/' + b;
      await T.sleep(1200);
      const lastWins = S.chat.id === b;
      location.hash = '#/c/' + a;
      await T.sleep(100);
      newChat();
      await T.sleep(1000);
      return { lastWins, newChatStays: !S.chat };
    });
    deepEqual(r, { lastWins: true, newChatStays: true });
  },

  async 'A message sent right after a reply stays on the screen'({ page }) {
    const r = await page.run(async () => {
      const id = await T.chat('one');
      await T.open(id);
      T.rules.push([new RegExp(`GET /api/chats/${id}$`), { delay: 500 }]);
      T.submit('two');
      await T.until(() => /echo: two/.test(T.thread()) && !S.busy, 'the reply to end');
      T.submit('#tool Bash ' + JSON.stringify({ command: 'echo 1' }));
      await T.sleep(900); // the chat as it was after the reply has loaded by now
      const r = { card: !!$('.perm'), sent: S.items.filter((x) => x.role === 'user').length };
      $('#stop').click();
      await T.until(() => !S.busy, 'the end');
      return r;
    });
    deepEqual(r, { card: true, sent: 3 });
  },

  async 'A message written while another chat opens does not go to the one before'({ page }) {
    const r = await page.run(async () => {
      const a = await T.chat('AAA'), b = await T.chat('BBB');
      await T.open(a);
      T.rules.push([new RegExp(`GET /api/chats/${b}$`), { delay: 500 }]);
      location.hash = '#/c/' + b;
      await T.sleep(100);
      T.submit('for B');
      const typed = $('#input').value;
      await T.until(() => S.chat.id === b, 'the other chat');
      const r = { typed, busy: S.busy, inA: (await api('/api/chats/' + a)).items.length };
      // Back before the other one has loaded: the first stays.
      await T.open(a);
      location.hash = '#/c/' + b;
      await T.sleep(100);
      location.hash = '#/c/' + a;
      await T.sleep(700);
      return { ...r, stays: S.chat.id === a };
    });
    deepEqual(r, { typed: 'for B', busy: false, inA: 2, stays: true });
  },

  async 'A slow project page does not replace the chat'({ page }) {
    const view = await page.run(async () => {
      const p = await api('/api/projects', { method: 'POST', body: { name: 'P' } });
      T.rules.push([/GET \/api\/projects\/p/, { delay: 600 }]);
      location.hash = '#/p/' + p.id;
      await T.sleep(100);
      newChat();
      await T.sleep(900);
      return S.view;
    });
    equal(view, 'chat');
  },

  // ---- Sending

  async '@ in the message box names files of the project'({ page, ws }) {
    const cwd = path.join(ws, 'at-files');
    fs.mkdirSync(path.join(cwd, 'src'), { recursive: true });
    fs.mkdirSync(path.join(cwd, 'old things'));
    for (const f of ['README.md', 'src/main.rs', 'src/my notes.md', 'old things/a b.md']) fs.writeFileSync(path.join(cwd, f), '');
    const r = await page.run(async (cwd) => {
      Object.assign(S.draft, { cwd, mode: 'agent' });
      const i = $('#input'), r = {};
      const names = () => [...document.querySelectorAll('.slash-row .slash-desc')].map((e) => e.textContent);
      const type = (text, caret = text.length) => { i.focus(); i.value = text; i.setSelectionRange(caret, caret); i.dispatchEvent(new Event('input')); };
      const key = (key) => i.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
      const menu = (first) => T.until(() => names()[0] === first, first);
      type('Look at @ma');
      await menu('src/main.rs');
      r.found = names();
      key('Enter');
      r.file = [i.value, !!$('.slash-menu')];
      // In the middle of a message, and a folder leads to what is in it.
      type('Is @sr right?', 6);
      await menu('src/');
      key('Tab');
      r.folder = i.value;
      await menu('src/main.rs');
      key('ArrowDown');
      key('Enter');
      r.spaces = [i.value, i.selectionStart];
      type('@old');
      await menu('old things/');
      key('Enter');
      await menu('old things/a b.md');
      r.quoted = i.value;
      key('Enter');
      r.inside = [i.value, !!$('.slash-menu')];
      // No file, or no file name: no menu, and Enter sends.
      for (const [name, text] of [['mail', 'to a@ma'], ['unknown', '@nothing-like-it']]) {
        type(text);
        await T.sleep(300);
        r[name] = !!$('.slash-menu');
      }
      type('@READ');
      await menu('README.md');
      key('Escape');
      r.closed = [i.value, !!$('.slash-menu')];
      // The + menu knows the way, too.
      type('');
      plusMenu($('#plus'));
      [...document.querySelectorAll('#menu-root button')].find((b) => /Name a file or folder/.test(b.innerText)).click();
      await menu('src/');
      r.plus = i.value;
      type('');
      return r;
    }, cwd);
    deepEqual(r, {
      found: ['src/main.rs'],
      file: ['Look at @src/main.rs ', false],
      folder: 'Is @src/ right?',
      spaces: ['Is @"src/my notes.md" right?', 22],
      quoted: '@"old things/',
      inside: ['@"old things/a b.md" ', false],
      mail: false,
      unknown: false,
      closed: ['@READ', false],
      plus: '@',
    });
  },

  async 'Messages sent during a reply follow it, each once'({ page }) {
    const r = await page.run(async () => {
      T.submit('#slow 10');
      await T.until(() => /w1/.test(T.thread()), 'the reply to start');
      const idle = $('#send').hidden;
      for (let i = 0; i < 3; i++) T.submit('again ' + i);
      await T.until(() => document.querySelectorAll('.queued').length === 3, 'the waiting messages');
      const waiting = [...document.querySelectorAll('.queued-t')].map((e) => e.innerText);
      $('#input').value = 'draft';
      autoGrow();
      const offered = !$('#send').hidden && !$('#stop').hidden;
      await T.until(() => S.chat && !S.busy, 'the replies to end');
      await T.sleep(300);
      return { idle, waiting, offered, sent: S.items.filter((x) => x.role === 'user').map((x) => x.text), replies: T.thread().split('echo: again').length - 1, left: !$('#queue').hidden, typed: $('#input').value };
    });
    const again = ['again 0', 'again 1', 'again 2'];
    deepEqual(r, { idle: true, waiting: again, offered: true, sent: ['#slow 10', ...again], replies: 3, left: false, typed: 'draft' });
  },

  async 'A waiting message survives a reload and a Stop'({ page }) {
    await page.run(async () => {
      T.submit('#slow 80');
      await T.until(() => /w1/.test(T.thread()), 'the reply to start');
      for (const t of ['first', 'second', 'third']) T.submit(t);
      await T.until(() => document.querySelectorAll('.queued').length === 3, 'the waiting messages');
    });
    await page.load(await page.run(() => location.hash));
    const r = await page.run(async () => {
      await T.until(() => S.canQueue && document.querySelectorAll('.queued').length === 3, 'the waiting messages after the reload');
      const early = !!T.button('#queue', 'Send now');
      $('#stop').click();
      await T.until(() => !S.busy && T.button('#queue', 'Send now'), 'Send now');
      $('#queue [title=Remove]').click();
      await T.until(() => document.querySelectorAll('.queued').length === 2, 'the first to go');
      $('#queue [title=Edit]').click();
      await T.until(() => $('#input').value, 'the text');
      const typed = $('#input').value;
      T.button('#queue', 'Send now').click();
      await T.until(() => /echo: third/.test(T.thread()) && !S.busy, 'the answer');
      await T.sleep(200);
      return { early, typed, kept: $('#input').value, left: !$('#queue').hidden, sent: S.items.filter((x) => x.role === 'user').map((x) => x.text) };
    });
    deepEqual(r, { early: false, typed: 'second', kept: 'second', left: false, sent: ['#slow 80', 'third'] });
  },

  async 'A message that could not be added comes back'({ page }) {
    const r = await page.run(async () => {
      T.submit('#slow 15');
      await T.until(() => S.canQueue, 'the reply to start');
      T.rules.push([/queue$/, { status: 409 }]);
      S.attachments = [{ name: 'n.txt', text: 'hello' }];
      T.submit('look');
      await T.until(() => $('#input').value, 'the text to come back');
      return { typed: $('#input').value, attachments: S.attachments.length, waiting: S.queue.length };
    });
    deepEqual(r, { typed: 'look', attachments: 1, waiting: 0 });
  },

  async 'Compact from the chat menu'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('one'));
      await send('two');
      $('#chat-menu').click();
      const entry = [...document.querySelectorAll('#menu-root button')].find((b) => /Compact/.test(b.innerText));
      const label = entry.innerText;
      entry.click();
      await T.until(() => T.button('.modal', 'Compact'), 'the question');
      T.button('.modal', 'Compact').click();
      await T.until(() => !S.busy && S.items.length === 1, 'the summary');
      return { label, text: T.thread(), usage: $('#usage').title };
    });
    match(r.label, /Context: [\d.]+k? of 180\.0k tokens/);
    match(r.text, /summarised/);
    match(r.usage, /^Context: /);
  },

  async 'The context size of a model can be set'({ page, api }) {
    const r = await page.run(async () => {
      const set = async (v) => {
        const i = $('[aria-label="Context size of mock/m2"]');
        i.value = v;
        i.dispatchEvent(new Event('change'));
        // Each of them is rewritten once it is saved or refused.
        await (v ? T.until(() => i.value !== v, 'the answer to ' + v) : T.sleep(500));
        return i.value;
      };
      await T.until(() => S.models.length, 'the model list');
      openSettings('models');
      await T.until(() => $('[aria-label="Context size of mock/m2"]'), 'the models');
      const normal = $('[aria-label="Context size of mock/m2"]').placeholder;
      return { normal, sizes: [await set('8,192'), await set('32K'), await set('lots'), await set('5'), await set('')] };
    });
    deepEqual(r, { normal: '180k', sizes: ['8192', '32k', '32k', '32k', ''] });
    deepEqual((await api.call('/api/settings')).value.context_windows, {});
  },

  async 'A quick double send makes one chat'({ page }) {
    const r = await page.run(async () => {
      T.rules.push([/POST \/api\/chats$/, { delay: 400 }]);
      const before = (await api('/api/chats')).length;
      T.submit('one');
      T.submit('two');
      await T.sleep(1500);
      return { made: (await api('/api/chats')).length - before, typed: $('#input').value };
    });
    deepEqual(r, { made: 1, typed: 'two' });
  },

  async 'Opening another chat while a message is sent'({ page }) {
    const r = await page.run(async () => {
      const b = await T.chat('BBB');
      T.rules.push([/POST \/api\/chats$/, { delay: 600 }]);
      T.submit('background message');
      await T.sleep(100);
      location.hash = '#/c/' + b;
      await T.sleep(1600);
      const list = await api('/api/chats');
      return { stayed: S.chat?.id === b, busy: S.busy, sent: list.some((c) => c.title.startsWith('background')) };
    });
    deepEqual(r, { stayed: true, busy: false, sent: true });
  },

  async 'Leaving the chat does not stop a message on its way'({ page }) {
    const r = await page.run(async () => {
      const a = await T.chat('AAA'), b = await T.chat('BBB');
      await T.open(a);
      T.rules.push([/send$/, { delay: 400 }]);
      T.submit('from A');
      await T.sleep(100);
      await T.open(b);
      await T.sleep(900);
      const arrived = (await api('/api/chats/' + a)).items.some((x) => x.text === 'from A');
      T.rules = [[/send$/, { delay: 400, status: 500 }]];
      T.submit('refused');
      await T.sleep(100);
      await T.open(a);
      await T.sleep(600);
      return { arrived, busy: S.busy, typed: $('#input').value };
    });
    deepEqual(r, { arrived: true, busy: false, typed: 'refused' });
  },

  async 'A failed send keeps the text and attachments'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('x'));
      S.attachments = [{ name: 'n.txt', text: 'hello' }];
      renderAttachments();
      T.rules.push([/send$/, { status: 409 }]);
      T.submit('look');
      await T.sleep(700);
      return { attachments: S.attachments.length, typed: $('#input').value };
    });
    deepEqual(r, { attachments: 1, typed: 'look' });
  },

  async 'A failed send keeps what was typed since, too'({ page }) {
    const typed = await page.run(async () => {
      await T.open(await T.chat('x'));
      T.rules.push([/send$/, { delay: 300, status: 500 }]);
      T.submit('first');
      await T.sleep(100);
      $('#input').value = 'second';
      await T.sleep(700);
      return $('#input').value;
    });
    equal(typed, 'first\n\nsecond');
  },

  async 'PDF and Word files are attached as text'({ page }) {
    const r = await page.run(async (files) => {
      const file = ([name, data]) => new File([Uint8Array.from(atob(data), (c) => c.charCodeAt(0))], name);
      T.rules.push([/extract-text$/, { delay: 400 }]);
      const adding = addFiles(files.map(file));
      const chips = () => [...document.querySelectorAll('#attachments .att')].map((e) => e.textContent + (e.classList.contains('reading') ? '…' : ''));
      const before = chips();
      T.submit('sum up');
      const early = { sent: S.busy, typed: $('#input').value, off: $('#send').disabled };
      await adding;
      const toast = $('#toast').textContent;
      const after = chips();
      $('#composer').requestSubmit();
      await T.until(() => S.chat && !S.busy && S.items.length === 2, 'the reply');
      return { before, early, after, toast, off: $('#send').disabled, sent: S.items[0].text };
    }, [['a.pdf', b64(pdf([pageOf('Hello PDF')]))], ['b.docx', b64(docx('Plan', 'Step'))], ['c.pdf', b64(lockedPdf())]]);
    deepEqual(r.before, ['a.pdf…', 'b.docx…', 'c.pdf…']);
    deepEqual(r.early, { sent: false, typed: 'sum up', off: true });
    deepEqual(r.after, ['a.pdf', 'b.docx']);
    match(r.toast, /^c\.pdf: .*password/);
    equal(r.sent, 'Attached file `a.pdf`:\n\n```\nHello PDF\n```\n\nAttached file `b.docx`:\n\n```\n# Plan\n\nStep\n```\n\nsum up');
  },

  async 'A document can be removed while it is read'({ page }) {
    const r = await page.run(async () => {
      T.rules.push([/extract-text$/, { delay: 300 }]);
      $('#toast').textContent = '';
      const adding = addFiles([new File(['x'], 'a.pdf')]);
      $('#attachments button').click();
      await adding;
      return { left: S.attachments.length, toast: $('#toast').textContent };
    });
    deepEqual(r, { left: 0, toast: '' });
  },

  async 'Send waits for pictures that are still scaled'({ page }) {
    const r = await page.run(async () => {
      const c = document.createElement('canvas');
      c.width = 3000;
      c.height = 2000;
      c.getContext('2d').fillRect(0, 0, 9, 9);
      const png = await new Promise((done) => c.toBlob(done));
      const adding = addFiles([1, 2, 3].map((n) => new File([png], n + '.png', { type: 'image/png' })));
      const early = [...document.querySelectorAll('#attachments .att')].map((e) => e.className);
      T.submit('what is this?');
      const held = { busy: S.busy, typed: $('#input').value };
      await adding;
      $('#composer').requestSubmit();
      await T.until(() => S.chat && !S.busy && S.items.length === 2, 'the reply');
      return { early, held, sent: S.items[0].images.length, left: S.attachments.length };
    });
    deepEqual(r, { early: Array(3).fill('att reading'), held: { busy: false, typed: 'what is this?' }, sent: 3, left: 0 });
  },

  async 'A text file in the old Windows encoding keeps its letters'({ page }) {
    const texts = await page.run(async () => {
      const file = (bytes, name) => new File([Uint8Array.from(bytes)], name);
      await addFiles([file([...'Größe;Köln'].map((c) => c.charCodeAt(0)), 'excel.csv'), file(new TextEncoder().encode('Größe \uFFFD'), 'utf8.txt')]);
      return S.attachments.map((a) => a.text);
    });
    deepEqual(texts, ['Größe;Köln', 'Größe \uFFFD']);
  },

  async 'PDF and Word files as project knowledge'({ page, mock }) {
    const r = await page.run(async (data) => {
      const p = await api('/api/projects', { method: 'POST', body: { name: 'Docs' } });
      location.hash = '#/p/' + p.id;
      await T.until(() => S.project && S.project.project.id === p.id, 'the project');
      const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
      await uploadKnowledge([new File([bytes], 'plan.docx'), new File(['nothing'], 'bad.pdf')]);
      const c = await T.chat('what is the plan 4711', { project: p.id });
      return { names: [...document.querySelectorAll('.kf-name')].map((e) => e.textContent), toast: $('#toast').textContent, text: await api(`/api/projects/${p.id}/files/plan.docx`), c };
    }, b64(docx('Plan', 'Step one')));
    deepEqual([r.names, r.text], [['plan.docx'], '# Plan\n\nStep one']);
    match(r.toast, /^bad\.pdf: .*not a PDF/);
    match(mock.systems.get('what is the plan 4711'), /<document name="plan\.docx">\n# Plan\n\nStep one\n<\/document>/);
  },

  // ---- Approvals

  async 'The approval card shows the whole command'({ page }) {
    const card = await page.run(async () => {
      const turn = send('#tool Bash ' + JSON.stringify({ command: 'echo safe\nSet-Content evil.txt x' }));
      await T.until(() => $('.perm'), 'the approval card');
      const text = $('.perm').innerText;
      T.button('.perm', 'Deny').click();
      await turn;
      return text;
    });
    match(card, /echo safe/);
    match(card, /Set-Content evil\.txt x/);
  },

  async 'An approval that fails to arrive can be given again'({ page }) {
    const result = await page.run(async () => {
      const turn = send('#tool Bash ' + JSON.stringify({ command: 'echo GOT_THROUGH' }));
      await T.until(() => $('.perm'), 'the approval card');
      T.rules.push([/approvals/, { status: 500 }]);
      T.button('.perm', 'Allow').click();
      await T.sleep(400);
      T.rules.length = 0;
      const again = T.button('.perm', 'Allow');
      if (!again) { $('#stop').click(); await turn; return 'the card was closed'; }
      again.click();
      await turn;
      return T.thread();
    });
    match(result, /TOOLSAID[\s\S]*GOT_THROUGH/);
  },

  async 'A plan is carried out with one click'({ page, api }) {
    const r = await page.run(async () => {
      const shown = () => [...document.querySelectorAll('.plan-go .btn')].map((b) => b.innerText);
      await setField('permission_mode', 'plan');
      const label = $('#perm-label').textContent;
      await send('#md First I would change a.txt.');
      await T.until(() => shown().length, 'the buttons');
      const buttons = shown();
      // Another mode takes them away, and they come back with this one.
      await setField('permission_mode', 'ask');
      await T.until(() => !shown().length, 'the buttons to go');
      await setField('permission_mode', 'plan');
      await T.until(() => shown().length, 'the buttons again');
      // What was stopped is no plan.
      const turn = send('#slow 60');
      await T.until(() => /w2/.test(T.thread()), 'the reply');
      $('#stop').click();
      await turn;
      const stopped = shown();
      await send('#md First I would change b.txt.');
      await T.until(() => shown().length, 'the buttons of the next plan');
      T.button('.plan-go', buttons[1]).click();
      await T.until(() => /echo: Carry out the plan\./.test(T.thread()) && !S.busy, 'the work');
      await T.sleep(100);
      return { label, buttons, stopped, left: shown(), id: S.chat.id, mode: $('#perm-label').textContent };
    });
    deepEqual([r.label, r.buttons, r.stopped, r.left, r.mode], ['Plan first', ['Carry out the plan', 'Carry it out, auto-accept edits'], [], [], 'Auto-accept edits']);
    equal((await api.call('/api/chats/' + r.id)).value.meta.permission_mode, 'accept-edits');
  },

  async '"Never ask" does not carry over to new chats'({ page }) {
    await page.run(() => setField('permission_mode', 'bypass'));
    await page.load();
    equal(await page.run(() => S.draft.permission_mode), 'ask');
  },

  // ---- Branch

  async 'Branch from here opens a new chat up to that message'({ page }) {
    const r = await page.run(async () => {
      await send('one');
      await send('two');
      const first = S.chat.id;
      const buttons = () => [...document.querySelectorAll('#thread [title="Branch from here"]')];
      const count = buttons().length;
      buttons()[1].click();
      buttons()[1].click(); // a double click makes one copy
      await T.until(() => S.chat.id !== first, 'the branch to open');
      await T.sleep(300);
      const branch = { title: S.chat.title, texts: S.items.map((i) => i.role), address: location.hash === '#/c/' + S.chat.id, listed: S.chats.filter((c) => c.title === 'one (branch)').length };
      await send('three');
      const after = T.thread();
      const turn = send('#slow 8');
      await T.until(() => /w1/.test(T.thread()), 'the reply to start');
      const running = buttons().length;
      await turn;
      await T.open(first);
      return { count, branch, after, running, original: T.thread() };
    });
    deepEqual(r.branch, { title: 'one (branch)', texts: ['user', 'assistant'], address: true, listed: 1 });
    deepEqual([r.count, r.running], [4, 0]);
    match(r.after, /echo: one[\s\S]*echo: three/);
    match(r.original, /echo: one[\s\S]*echo: two/);
    ok(!/three/.test(r.original), 'the original changed');
  },

  async 'Duplicate copies the chat with its pictures, but not "Never ask"'({ page }) {
    const r = await page.run(async () => {
      const pixel = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
      S.draft.permission_mode = 'bypass';
      await send('look', null, [pixel]);
      await generateImage('a dot #imgslow');
      const first = S.chat.id;
      $('#chat-menu').click();
      T.button('#menu-root', 'Duplicate').click();
      await T.until(() => S.chat.id !== first, 'the copy to open');
      const told = $('#toast').textContent;
      await api('/api/chats/' + first, { method: 'DELETE' });
      await T.open(S.chat.id);
      const made = JSON.stringify(S.items).match(/\/api\/images\/[\w.-]+/)[0];
      return { told, title: S.chat.title, mode: S.chat.permission_mode, attached: $('.msg-images img').src === pixel, made: (await fetch(made)).status };
    });
    deepEqual([r.title, r.mode, r.attached, r.made], ['look (copy)', 'ask', true, 200]);
    match(r.told, /Chat duplicated.*Ask before changes/);
  },

  // ---- Revert

  async 'Revert and Undo revert from the page'({ page, ws }) {
    const file = path.join(ws, 'made', 'page.txt');
    const open = await page.run(async () => {
      S.draft.permission_mode = 'bypass';
      await send('#tool Write {"file_path":"made/page.txt","content":"hello"}');
      await T.until(() => $('.changes'), 'the list of changed files');
      const row = $('.changes').innerText;
      T.button('.changes', 'Revert').click();
      await T.until(() => $('.rv-file'), 'the dialog');
      return { row, dialog: $('.rv-list').innerText };
    });
    match(open.row, /Changed 1 file[\s\S]*made\/page\.txt/);
    match(open.dialog, /made\/page\.txt[\s\S]*deleted/);
    equal(fs.existsSync(file), true, 'nothing happens before the click');

    const reverted = await page.run(async () => {
      T.button('.modal', 'Revert').click();
      await T.until(() => /Reverted/.test($('.changes').innerText), 'the revert');
      return { dialogs: document.querySelectorAll('.modal').length, revertLeft: !!T.button('.changes', 'Revert') };
    });
    deepEqual(reverted, { dialogs: 0, revertLeft: false });
    equal(fs.existsSync(path.dirname(file)), false, 'the file and the folder made for it are gone');

    // The state is the server's, not the page's.
    await page.load(await page.run(() => location.hash));
    await page.run(async () => {
      await T.until(() => T.button('.changes', 'Undo revert'), 'Undo revert after a reload');
      T.button('.changes', 'Undo revert').click();
      await T.until(() => $('.rv-file'), 'the dialog');
      T.button('.modal', 'Bring back').click();
      await T.until(() => /Changed/.test($('.changes').innerText), 'the changes to come back');
    });
    equal(fs.readFileSync(file, 'utf8'), 'hello');
  },

  async 'A file with the work of another chat in it is marked, and Revert leaves it alone'({ page, api, ws }) {
    const cwd = path.join(path.dirname(ws), 'projects', 'both');
    fs.mkdirSync(cwd, { recursive: true });
    const [a, b] = await Promise.all([1, 2].map(() => api.chat({ cwd, permission_mode: 'bypass' })));
    const edit = (old_string, new_string) => [['Read', { file_path: 'both.txt' }], ['Edit', { file_path: 'both.txt', old_string, new_string }]];
    const turn = api.turn(a, steps([['Write', { file_path: 'both.txt', content: 'one\n' }], ['Bash', { command: put('began.txt') + '; ' + once('go.txt', put('own.txt')) }], ...edit('one', 'one, two')], 'Done.'));
    await there(path.join(cwd, 'began.txt'));
    await api.turn(b, steps([...edit('one\n', 'one\nof b\n'), ['Write', { file_path: 'go.txt', content: '' }]], 'Done.'));
    await turn;
    const r = await page.run(async (id) => {
      await T.open(id);
      await T.until(() => $('.ch-shared'), 'the mark');
      const mark = [$('.ch-shared').innerText.trim(), $('.ch-shared').title];
      T.button('.changes', 'Revert').click();
      await T.until(() => $('.rv-file'), 'the dialog');
      const dialog = [...document.querySelectorAll('.rv-file')].map((f) => [f.querySelector('.rv-path').textContent, f.classList.contains('skipped'), f.querySelector('.rv-what').textContent]);
      T.button('.modal', 'Revert').click();
      await T.until(() => /Reverted/.test($('.changes').innerText), 'the revert');
      return { mark, dialog, after: $('.changes').innerText, told: $('#toast').textContent };
    }, a);
    deepEqual(r.mark, ['1 shared', 'Another chat may have changed this too, so Revert leaves it alone:\nboth.txt']);
    deepEqual(r.dialog[0], ['both.txt', true, 'another chat may have changed it too, left as it is']);
    deepEqual(r.dialog.slice(1).map(([name, skipped]) => [name, skipped]), [['began.txt', false], ['own.txt', false]]);
    match(r.after, /Reverted 2 of 3 files/);
    match(r.told, /Reverted 2 files, left 1 as it is/);
    deepEqual(fs.readdirSync(cwd).sort(), ['both.txt', 'go.txt']);
    equal(fs.readFileSync(path.join(cwd, 'both.txt'), 'utf8'), 'one, two\nof b\n');
  },

  async 'Prove it from the page'({ page, ws }) {
    const cwd = path.join(ws, 'proof-page');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'calc.mjs'), 'export const add = (a, b) => a - b;\n');
    const test = "import test from 'node:test';\nimport assert from 'node:assert';\nimport { add } from './calc.mjs';\ntest('adds', () => {\n  assert.equal(add(2, 3), 5);\n});\n";
    const steps = [['Read', { file_path: 'calc.mjs' }], ['Edit', { file_path: 'calc.mjs', old_string: 'a - b', new_string: 'a + b' }], ['Write', { file_path: 'calc.test.mjs', content: test }]];
    const r = await page.run(async (cwd, prompt) => {
      await T.open(await T.chat(prompt, { cwd, permission_mode: 'bypass' }));
      await T.until(() => $('.proof'), 'the proof');
      const before = $('.proof').innerText;
      T.button('.proof', 'Prove it').click();
      await T.until(() => $('.modal input'), 'the dialog');
      $('.modal input').value = 'node --test';
      T.button('.modal', 'Run').click();
      await T.until(() => /Running the tests/.test($('.proof').innerText), 'the run');
      const stop = !$('#stop').hidden;
      await T.until(() => !S.busy && T.button('.proof', 'Prove again'), 'the verdict', 20000);
      const card = $('.proof');
      return { before, stop, tone: card.className, after: card.innerText };
    }, cwd, `#steps ${JSON.stringify(steps)} #then Fixed, and all tests pass.`);
    match(r.before, /Not proven: no tests were run[\s\S]*The reply says “Fixed, and all tests pass\.”, but no test was run/);
    deepEqual([r.stop, r.tone], [true, 'proof ok']);
    match(r.after, /Proven: the tests fail without this change and pass with it/);
    ok(!/The reply says/.test(r.after), 'the words are true by now');
  },

  // The real picker would open on the screen of whoever runs the tests: the answers are made up.
  async 'The working folder is chosen in the system\'s folder picker'({ page, ws }) {
    const a = path.join(ws, 'pick-a'), b = path.join(ws, 'pick-b');
    for (const d of [a, b]) fs.mkdirSync(d);
    const r = await page.run(async (a, b) => {
      const real = window.fetch, asked = [];
      let answer;
      window.fetch = (url, o) => {
        if (url !== '/api/pick-folder') return real(url, o);
        asked.push(JSON.parse(o.body).start);
        return Promise.resolve(answer).then((v) => new Response('  ' + JSON.stringify(v), { headers: { 'content-type': 'application/json' } }));
      };
      S.info.folder_picker = true;
      const before = workspaceCwd();
      answer = { path: null };
      $('#cwd-btn').click(); await T.sleep(80);
      const cancelled = workspaceCwd() === before && !$('#modal-root h2');
      answer = { path: a };
      $('.ws-main').click();
      [...document.querySelectorAll('.folder-menu button')].at(-1).click();
      await T.until(() => workspaceCwd() === a, 'the folder of the new chat');
      // In a chat the choice is saved with it.
      const id = await T.chat('hi', { cwd: a });
      await T.open(id);
      answer = { path: b };
      $('#panel [data-k="folder"]').click();
      await T.until(() => S.chat.cwd === b, 'the folder of the chat');
      await main.saved();
      const saved = (await api('/api/chats/' + id)).meta.cwd === b;
      // A choice that comes after the chat was left changes nothing.
      let done;
      answer = new Promise((r) => { done = r; });
      $('#cwd-btn').click();
      newChat();
      const other = workspaceCwd();
      done({ path: a }); await T.sleep(120);
      const late = workspaceCwd() === other && (await api('/api/chats/' + id)).meta.cwd === b;
      answer = { error: 'the folder picker did not open: x' };
      $('#cwd-btn').click();
      await T.until(() => /did not open/.test(document.body.innerText), 'the message');
      // Forms keep their field and get a button.
      editMcp(null, () => {});
      answer = { path: a };
      T.button('.modal', 'Browse…').click();
      await T.until(() => [...document.querySelectorAll('.modal input')].some((i) => i.value === a), 'the field');
      window.fetch = real;
      return { cancelled, saved, late, first: asked[0] === before, inChat: asked[2] };
    }, a, b);
    deepEqual(r, { cancelled: true, saved: true, late: true, first: true, inChat: a });
  },

  async 'The side panel shows the folder, the context and what changed'({ page, ws }) {
    const cwd = path.join(ws, 'panel');
    fs.mkdirSync(path.join(cwd, '.git'), { recursive: true });
    fs.writeFileSync(path.join(cwd, '.git', 'HEAD'), 'ref: refs/heads/topic\n');
    fs.writeFileSync(path.join(cwd, 'old.txt'), 'one\ntwo\n');
    const steps = [['Read', { file_path: 'old.txt' }], ['Edit', { file_path: 'old.txt', old_string: 'two', new_string: 'TWO' }], ['Write', { file_path: 'sub/made.txt', content: 'x\ny\n' }]];
    const r = await page.run(async (cwd, prompt) => {
      const text = () => $('#panel').innerText;
      const row = (k) => $(`#panel [data-k="${k}"]`);
      const start = { open: !$('#panel').hidden, changes: !!row('changes') };
      await T.open(await T.chat(prompt, { cwd, permission_mode: 'bypass' }));
      await T.until(() => row('changes') && row('branch'), 'the changes');
      const full = text();
      row('context').click();
      const context = text();
      row('changes').click();
      await T.until(() => $('.review-modal .df-file'), 'the review');
      const diff = [...document.querySelectorAll('.df-file')].map((d) => d.innerText);
      $('.modal [aria-label="Close"]').click();
      row('out:sub/made.txt').click();
      const output = $('.modal pre').innerText;
      $('.modal [aria-label="Close"]').click();
      // Instructions
      row('instructions').click();
      await T.until(() => $('.modal textarea'), 'the dialog');
      $('.modal textarea').value = 'Be brief.';
      T.button('.modal', 'Save').click();
      await T.until(() => /NOESYS\.md/.test(row('instructions').innerText), 'the new file');
      // Revert takes the changes out again.
      T.button('.changes', 'Revert').click();
      await T.until(() => $('.rv-file'), 'the dialog');
      T.button('.modal', 'Revert').click();
      await T.until(() => !row('changes'), 'the changes to go');
      // Plain chats have no folder.
      await setField('mode', 'chat');
      const chat = [row('folder'), row('instructions'), row('connectors'), row('memory')].map(Boolean);
      $('#panel-btn').click();
      return { start, full, context, diff, output, chat, hidden: $('#panel').hidden, saved: localStorage.getItem('noesys.panel') };
    }, cwd, `#steps ${JSON.stringify(steps)} #then Done.`);
    deepEqual(r.start, { open: true, changes: false });
    match(r.full, /Environment\s+Local\s+panel · [\s\S]*topic\s+Instructions\s+Add\s+Memory\s+Agents\s+3 on\s+Context\s+\d+%\s+Connectors\s+None\s+Outputs\s+made\.txt\s+Changes\s+\+3 −1\s+2 files/);
    match(r.context, /In use\s+[\d.]+k? of [\d.]+k tokens/);
    match(r.diff[0], /old\.txt[\s\S]*\+1 −1[\s\S]*-two\s+\+TWO/);
    equal(r.output, 'x\ny');
    equal(fs.readFileSync(path.join(cwd, 'NOESYS.md'), 'utf8'), 'Be brief.');
    deepEqual(r.chat, [false, false, false, true]);
    deepEqual([r.hidden, r.saved], [true, '0']);
    await page.load();
    equal(await page.run(() => $('#panel').hidden), true, 'it stays closed');
  },

  async 'Review: keep, undo, take back and commit'({ page, ws }) {
    const cwd = path.join(ws, 'review-page');
    fs.mkdirSync(cwd);
    const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8', windowsHide: true }).trim();
    const lines = (a, b) => [a, ...'0123456789', b, ''].join('\n');
    fs.writeFileSync(path.join(cwd, 'a.txt'), lines('one', 'two'));
    git('init', '-q', '-b', 'topic');
    for (const [k, v] of [['user.name', 'T'], ['user.email', 't@example.test'], ['commit.gpgsign', 'false'], ['core.autocrlf', 'false']]) git('config', k, v);
    git('add', '.');
    git('commit', '-qm', 'first');
    const edit = (a, b) => ['Edit', { file_path: 'a.txt', old_string: a, new_string: b }];
    const steps = [['Read', { file_path: 'a.txt' }], edit('one', '<b>ONE</b>'), edit('two', 'TWO'), ['Write', { file_path: 'new.txt', content: 'n\n' }], ['Write', { file_path: 'out.txt', content: 'o\n' }]];
    const r = await page.run(async (cwd, prompt) => {
      const r = {}, box = () => $('.review-modal');
      const file = (name) => [...box().querySelectorAll('.df-file')].find((d) => d.querySelector('.df-path').textContent === name);
      const button = (at, label) => [...at.querySelectorAll('button')].find((b) => b.textContent === label);
      const parts = (name) => file(name).querySelectorAll('.rw-part');
      await T.open(await T.chat(prompt, { cwd, permission_mode: 'bypass' }));
      T.button('.changes', 'Review').click();
      await T.until(() => box().querySelector('.df-file'), 'the files');
      r.start = [box().querySelectorAll('.df-file').length, parts('a.txt').length, box().querySelectorAll('.df-lines b').length, box().querySelector('.rw-where').textContent];
      r.lines = [...file('a.txt').querySelectorAll('.rw-bar span')].map((s) => s.textContent);
      button(parts('a.txt')[0], 'Keep').click();
      await T.until(() => parts('a.txt').length === 1, 'the part to go');
      r.focus = [document.activeElement.dataset.act, box().contains(document.activeElement)];
      button(file('a.txt'), 'Undo').click();
      await T.until(() => /Undone/.test(file('a.txt').innerText), 'the mark');
      button(file('a.txt'), 'Take back').click();
      await T.until(() => parts('a.txt').length === 1, 'the part again');
      button(file('a.txt'), 'Undo').click();
      await T.until(() => /Undone/.test(file('a.txt').innerText), 'the mark again');
      T.button('.rw-top', 'Keep all').click();
      await T.until(() => !box().querySelector('.rw-part'), 'nothing to look at');
      r.kept = box().querySelector('.rw-sum').textContent;
      const go = () => box().querySelector('.rw-go .btn');
      r.empty = [go().textContent, go().disabled];
      file('out.txt').querySelector('.rw-pick').click();
      const msg = box().querySelector('.rw-msg');
      msg.value = 'Shout'; msg.dispatchEvent(new Event('input'));
      r.ready = [go().textContent, go().disabled];
      go().click();
      await T.until(() => box().querySelectorAll('.df-file').length === 1, 'the commit');
      r.left = [file('out.txt').querySelector('.rw-pick').checked, msg.value];
      box().querySelector('[aria-label="Close"]').click();
      r.closed = REVIEW;
      return r;
    }, cwd, `#steps ${JSON.stringify(steps)} #then Done.`);
    deepEqual(r, {
      start: [3, 2, 0, 'On topic'], lines: ['Line 1', 'Line 12'], focus: ['undo', true], kept: 'Everything is looked at and ready to commit.',
      empty: ['Commit 3 files', true], ready: ['Commit 2 files', false], left: [false, ''], closed: null,
    });
    deepEqual([git('log', '-1', '--format=%s'), git('show', '--format=', '--name-only'), git('status', '--porcelain')], ['Shout', 'a.txt\nnew.txt', '?? out.txt']);
    equal(fs.readFileSync(path.join(cwd, 'a.txt'), 'utf8'), lines('<b>ONE</b>', 'two'));
  },

  async 'Background commands are in the side panel, with their output and a Stop'({ page, ws }) {
    const cwd = path.join(ws, 'panel-commands');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'watch.mjs'), "console.log('watching <b>all</b>'); setInterval(() => console.log('tick'), 300);\n");
    const r = await page.run(async (cwd, prompt) => {
      const part = () => [...document.querySelectorAll('#panel .pl-part')].map((p) => p.innerText.trim()).find((t) => /^Background commands/.test(t));
      const row = (k) => $(`#panel [data-k="${k}"]`);
      const start = part();
      Object.assign(S.draft, { cwd, permission_mode: 'bypass', mode: 'agent' });
      await send(prompt);
      await T.until(() => row('stop:1'), 'the command');
      const listed = part();
      row('cmd:1').click();
      const out = () => $('.cmd-out').textContent;
      await T.until(() => /tick/.test(out()), 'its output');
      const first = out(), dialog = $('.modal').innerText;
      await T.until(() => out().length > first.length, 'more of it');
      T.button('.modal', 'Stop').click();
      await T.until(() => /Stopped/.test($('.modal').innerText), 'the end');
      const stop = T.button('.modal', 'Stop').hidden;
      $('.modal [aria-label="Close"]').click();
      const ended = part();
      // Another chat has commands of its own.
      await T.open(await T.chat('hello'));
      await T.until(() => !part(), 'the other chat');
      return { start, listed, first, dialog, stop, ended };
    }, cwd, `#steps ${JSON.stringify([['Bash', { command: 'node watch.mjs', background: true }]])} #then It watches.`);
    equal(r.start, undefined);
    match(r.listed, /^Background commands\s+node watch\.mjs\s+Stop$/);
    match(r.first, /^watching <b>all<\/b>\ntick/);
    match(r.dialog, /node watch\.mjs[\s\S]*Running for less than a minute/);
    equal(r.stop, true);
    match(r.ended, /^Background commands\s+node watch\.mjs\s+stopped$/);
  },

  async 'What Noesys tells the model shows in the reply, also after a reload'({ page }) {
    const read = () => [...document.querySelectorAll('#thread .notice')].map((e) => e.innerText);
    const why = 'the last reply only said what comes next; asked the model to go on';
    const id = await page.run(async () => {
      Object.assign(S.draft, { permission_mode: 'bypass', mode: 'agent' });
      await send('#md Let me look at the files.');
      return S.chat.id;
    });
    deepEqual(await page.run(read), [why], 'once, although it came live and with the saved chat');
    await page.load('#/c/' + id);
    await page.run((id) => T.open(id), id);
    deepEqual([await page.run(read), await page.run(() => document.querySelectorAll('.msg.user').length)], [[why], 1]);
  },

  async 'Agents in the side panel: choose, change, and what happens when one has nothing left'({ page, mock }) {
    mock.refusing.set('page-coder', LIMIT).set('page-main', NO_CREDIT);
    const r = await page.run(async (task) => {
      const r = {};
      const part = (k) => $(`#panel [data-k="${k}"]`);
      const line = (name) => part('agent:' + name).innerText.trim();
      const dot = (name) => part('agent:' + name).querySelector('.mcp-status').className.split(' ')[1] || '';
      const pick = async (id) => { T.button('.modal', 'Add a model').click(); const q = $('.model-menu input'); q.value = id; q.oninput(); $(`.model-menu [data-id="${id}"]`).click(); await T.sleep(30); };
      await T.until(() => part('agents'), 'the agents');
      part('agents').click();
      r.start = [line('explorer'), line('builder')];
      // Give one its models: that turns it on.
      part('agent:builder').click();
      r.none = $('.modal .model-list').innerText;
      await pick('mock/page-coder');
      await pick('mock/m2');
      T.button('.modal', 'Save').click();
      await T.until(() => /page-coder/.test(line('builder')), 'its model');
      r.builder = [line('builder'), dot('builder')];
      // One of the user's own.
      part('new-agent').click();
      $('.modal [aria-label="Name"]').value = 'Doc Writer';
      $('.modal [aria-label="What it is for"]').value = 'Writes the manual';
      T.button('.modal', 'Save').click();
      await T.until(() => part('agent:doc-writer'), 'the new agent');
      // Backup models, and a main model without credit.
      part('backups').click();
      await pick('mock/m2');
      T.button('.modal', 'Save').click();
      await T.until(() => /1 model/.test(part('backups').innerText), 'the backup');
      await setField('model', 'mock/page-main');
      await setField('permission_mode', 'bypass');
      await send(task);
      await T.until(() => !S.busy && dot('builder') === 'wait' && $('.pl-note'), 'the reply');
      r.reply = [...document.querySelectorAll('.msg.assistant .notice, .msg.assistant .md')].map((e) => e.innerText);
      r.tool = $('.msg.assistant .tool .arg').innerText;
      r.after = [line('builder'), $('.pl-note').innerText.replace(/\d+ min/, 'N min')];
      part('agent:builder').click();
      r.why = $('.modal .st-help').innerText.replace(/\d+ min/, 'N min');
      $('.modal [aria-label="Close"]').click();
      // Choose who answers; it stays with this chat only.
      part('role').click();
      await T.until(() => $('.role-menu'), 'the menu');
      [...document.querySelectorAll('.role-menu button')].find((b) => b.innerText.startsWith('reviewer')).click();
      await T.until(() => S.chat.agent === 'reviewer' && /not for/.test(line('builder')), 'the reviewer');
      r.role = [part('role').innerText, $('#role-label').innerText, $('#role-btn').hidden, line('builder')];
      return { ...r, id: S.chat.id };
    }, '#tool Agent ' + JSON.stringify({ agent: 'builder', description: 'build it', prompt: 'please PAGE' }));
    deepEqual(r.start, ['explorer · m1', 'builder · off']);
    match(r.none, /None of its own, so it uses the Task Model \(mock\/m1\)/);
    deepEqual(r.builder, ['builder · page-coder', 'ready']);
    match(r.reply[0], /TOOLSAID echo: please PAGE/);
    deepEqual(r.reply.slice(1), ['mock/page-main is out of credit (Insufficient Balance) - falling back to mock/m2', 'builder: mock/page-coder is at its limit (Rate limit reached for this model) - falling back to mock/m2'], 'it still says why when the reply is over');
    equal(r.tool, 'builder: build it');
    deepEqual(r.after, ['builder · m2', 'page-main is out of credit, next try in N min. m2 goes on. Try again now']);
    equal(r.why, 'is at its limit, next try in N min Try again now');
    deepEqual(r.role, ['Answers this chat\nreviewer ▾', 'reviewer', false, 'builder · not for reviewer']);
    await page.load('#/c/' + r.id);
    const later = await page.run(async () => {
      const part = (k) => $(`#panel [data-k="${k}"]`);
      await T.until(() => part('agents'), 'the agents');
      if (!part('agent:doc-writer')) part('agents').click();
      await T.until(() => part('agent:doc-writer') && !$('#role-btn').hidden, 'the chat again');
      const again = $('#role-label').innerText;
      newChat();
      const fresh = $('#role-btn').hidden;
      part('agent:doc-writer').click();
      T.button('.modal', 'Delete').click();
      [...document.querySelectorAll('.modal .danger')].at(-1).click();
      await T.until(() => !part('agent:doc-writer'), 'it to go');
      for (const name of ['builder', 'reviewer']) await api('/api/agents/' + name, { method: 'DELETE' });
      await api('/api/settings', { method: 'PUT', body: { backup_models: [] } });
      return { again, fresh };
    });
    deepEqual(later, { again: 'reviewer', fresh: true });
  },

  async 'Climb from the page'({ page, ws }) {
    const cwd = path.join(ws, 'climb-page');
    fs.mkdirSync(cwd);
    fs.writeFileSync(path.join(cwd, 'calc.mjs'), 'export const add = (a, b) => a - b;\n');
    fs.writeFileSync(path.join(cwd, 'package.json'), '{"scripts":{"test":"node --test"}}');
    fs.writeFileSync(path.join(cwd, 'calc.test.mjs'), "import test from 'node:test';\nimport assert from 'node:assert';\nimport { add } from './calc.mjs';\ntest('adds', () => {\n  assert.equal(add(2, 3), 5);\n});\n");
    const fix = (to) => `#steps ${JSON.stringify([['Read', { file_path: 'calc.mjs' }], ['Edit', { file_path: 'calc.mjs', old_string: 'a - b', new_string: to }]])} #then ${to}`;
    const r = await page.run(async (cwd, prompt) => {
      const settings = (climb) => api('/api/settings', { method: 'PUT', body: { climb } });
      // Set it up.
      await settings([]);
      await T.until(() => S.models.length > 1, 'the model list');
      S.models = S.models.filter((m) => m.kind !== 'climb');
      modelPicker($('#model-btn'));
      await T.until(() => $('.model-menu'), 'the model menu');
      [...document.querySelectorAll('.model-menu .mi')].find((b) => /Set up Climb/.test(b.innerText)).click();
      await T.until(() => $('.climb-add input'), 'the settings');
      for (const m of ['mock/m2', 'mock/m1']) {
        const n = document.querySelectorAll('.climb-row').length;
        $('.climb-add input').value = m;
        T.button('.climb-add', 'Add').click();
        await T.until(() => document.querySelectorAll('.climb-row').length === n + 1, m);
      }
      document.querySelectorAll('.climb-row')[1].querySelector('[title="Move up"]').click();
      await T.until(() => /m1/.test($('.climb-row').innerText), 'm1 to move up');
      const rows = [...document.querySelectorAll('.climb-row')].map((x) => x.innerText.replace(/\s+/g, ' ').trim());
      await T.until(() => S.models.some((m) => m.kind === 'climb'), 'Climb in the model list');
      $('.modal .close, .modal [title="Close"], .modal [aria-label="Close"]').click();

      Object.assign(S.draft, { model: 'climb', cwd, permission_mode: 'bypass', mode: 'agent' });
      const turn = send(prompt);
      await T.until(() => $('.climb') && /Checking the work of m1/.test($('.climb').innerText), 'the check', 20000);
      await T.until(() => $('.climb') && /Moved up to m2[\s\S]*m1: npm test failed/.test($('.climb').innerText), 'the move', 20000);
      const live = T.thread();
      await turn;
      return { rows, live, cards: document.querySelectorAll('.climb').length, card: $('.climb').innerText, thread: T.thread(), label: $('#model-label').textContent };
    }, cwd, '#by ' + JSON.stringify({ m1: fix('a * b'), m2: fix('a + b') }));
    deepEqual(r.rows.map((x) => x.slice(0, 9)), ['1 mock/m1', '2 mock/m2']);
    equal(r.cards, 1);
    match(r.card, /^Moved up to m2, tests pass\s+\$0\.00066\s+m1: npm test failed, so its changes were undone$/);
    match(r.thread, /Tests pass/);
    equal(r.label, 'Climb');
    ok(!/mock\/m/.test(r.thread), 'the reply starts without a model name');
  },

  async 'A reply that changes no files offers no Revert'({ page }) {
    const r = await page.run(async () => {
      S.draft.permission_mode = 'bypass';
      await send('#tool LS {}');
      await T.sleep(200);
      return { tool: !!$('.tool'), changes: !!$('.changes') };
    });
    deepEqual(r, { tool: true, changes: false });
  },

  // ---- Images

  async 'Regenerate is not offered for a failed image'({ page }) {
    const r = await page.run(async () => {
      const id = await T.chat('keep me');
      await T.open(id);
      await generateImage('a cat');
      await T.sleep(300);
      return { offered: !!$('[title=Regenerate]'), error: !!$('.error-box') };
    });
    deepEqual(r, { offered: false, error: true });
  },

  async 'A picture stays when making it again fails'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('x'));
      await generateImage('#imgslow a cat');
      T.rules.push([/image$/, { status: 502 }]);
      $('[title=Regenerate]').click();
      await T.until(() => $('.error-box') && !S.busy, 'the error');
      await T.sleep(200);
      return { picture: !!$('.gen-img'), offered: !!$('[title=Regenerate]') };
    });
    deepEqual(r, { picture: true, offered: true });
  },

  async 'A running image does not block other chats'({ page }) {
    const r = await page.run(async () => {
      const b = await T.chat('BBB');
      await T.open(await T.chat('x'));
      const image = generateImage('#imgslow');
      await T.sleep(300);
      newChat();
      const locked = S.busy;
      await T.open(b);
      const turn = send('#slow 50');
      await image;
      const streaming = !!S.streamItem && S.busy;
      $('#stop').click();
      await turn;
      return { locked, streaming };
    });
    deepEqual(r, { locked: false, streaming: true });
  },

  async 'An image finishes after a reload'({ page }) {
    const id = await page.run(async () => {
      const id = await T.chat('x');
      await T.open(id);
      generateImage('#imgslow');
      await T.sleep(300);
      return id;
    });
    await page.load('#/c/' + id);
    const shown = await page.run(async () => {
      await T.until(() => S.busy, 'the chat to show it is busy', 1500);
      await T.until(() => !S.busy, 'the image to finish');
      await T.sleep(300);
      return !!$('.gen-img');
    });
    equal(shown, true);
  },

  async 'Stop ends a picture, also after a reload'({ page }) {
    const r = await page.run(async () => {
      await T.open(await T.chat('x'));
      const made = generateImage('#imgslow a cat', null, '#imgslow a cat');
      await T.until(() => !$('#stop').hidden, 'the Stop button', 1500);
      await T.sleep(100);
      $('#stop').click();
      await made;
      const shown = [$('.error-box').innerText.trim(), !!$('.gen-img'), S.busy, $('#input').value];
      generateImage('#imgslow a dog');
      await T.sleep(300);
      return { shown, id: S.chat.id };
    });
    deepEqual(r.shown, ['Stopped.', false, false, '#imgslow a cat']);
    await page.load('#/c/' + r.id);
    const after = await page.run(async () => {
      await T.until(() => S.busy && !$('#stop').hidden, 'the Stop button after a reload', 1500);
      $('#stop').click();
      await T.until(() => !S.busy, 'the end');
      await T.sleep(300);
      return { picture: !!$('.gen-img'), items: S.items.length };
    });
    deepEqual(after, { picture: false, items: 2 }); // the chat with its first message
  },

  // ---- Settings and stored state

  async 'Every settings tab has content'({ page }) {
    const r = await page.run(async () => {
      openSettings();
      const keys = [...document.querySelectorAll('.st-tabs button')].map((b) => b.dataset.k);
      const empty = [];
      for (const k of keys) {
        $(`.st-tabs [data-k=${k}]`).click();
        try { await T.until(() => $('.st-body').innerText.trim().length >= 30, k, 2000); } catch { empty.push(k); }
      }
      return { tabs: keys.length, empty };
    });
    ok(r.tabs >= 5, `${r.tabs} tabs`);
    deepEqual(r.empty, []);
  },

  async 'Web search is set up, tested and turned on in the settings'({ page, api, mock }) {
    for (const provider of ['searxng', 'tavily']) await api.call('/api/web-search', 'PUT', { provider, enabled: false, remove_key: true, base_url: provider === 'tavily' ? mock.url : '' });
    const r = await page.run(async (url) => {
      const type = (e, v) => { e.value = v; e.dispatchEvent(new Event('input')); };
      const f = (name) => $(`.st-pane [data-f=${name}]`);
      const status = () => $('#ws-status').innerText;
      const open = async () => { openSettings('search'); await T.until(() => $('#ws-status'), 'the tab'); };
      const choose = (v) => { const s = $('.st-pane select'); s.value = v; s.dispatchEvent(new Event('change')); };
      const test = async () => { T.button('.st-pane', 'Test').click(); await T.until(() => status() && status() !== 'Searching…', 'the test'); return status(); };
      const seen = {};
      await open();
      choose('tavily');
      seen.noKey = await test();
      type(f('key'), 'page-SECRET');
      seen.cleared = status();
      choose('searxng');
      type(f('url'), url);
      seen.own = await test();
      choose('tavily');
      seen.kept = f('key').value;
      seen.key = await test();
      $('.st-pane .switch').click();
      T.button('.st-pane', 'Save').click();
      await T.until(() => !$('.settings'), 'the settings to close');
      await open();
      seen.after = [$('.st-pane .switch').classList.contains('on'), $('.st-pane select').value, f('key').value, f('key').placeholder, document.body.innerHTML.includes('page-SECRET')];
      T.button('.st-pane', 'Remove').click();
      await T.until(() => $('#ws-status') && status(), 'what is missing');
      seen.removed = [status(), !!T.button('.st-pane', 'Remove')];
      return seen;
    }, mock.url);
    await api.call('/api/web-search', 'PUT', { provider: 'tavily', enabled: false });
    match(r.noKey, /needs an API key/);
    match(r.own, /It works: 3 results/);
    match(r.key, /It works: 3 results/);
    deepEqual([r.cleared, r.kept], ['', 'page-SECRET']);
    deepEqual(r.after, [true, 'tavily', '', '•••••••• (unchanged)', false]);
    match(r.removed[0], /needs an API key/);
    equal(r.removed[1], false);
  },

  async 'Spending from the page'({ page, api, home }) {
    const line = (day, model, input_tokens, usd) => JSON.stringify({ at: `2020-02-${day}T12:00:00.000+00:00`, model, chat: 'c_old', input_tokens, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, usd });
    fs.mkdirSync(path.join(home, 'usage'), { recursive: true });
    fs.writeFileSync(path.join(home, 'usage', '2020-02.jsonl'), [line('03', 'far/big', 5000, null), line('03', 'mock/m2', 10, 3), line('29', 'mock/m1', 10, 1.5), line('29', 'mock/m1', 0, null)].join('\n') + '\n');
    await api.call('/api/connections/far', 'PUT', { kind: 'openai', base_url: 'https://example.invalid/v1', models: [] });
    try {
      const r = await page.run(async () => {
        const text = () => $('.st-pane').innerText;
        await T.open(await T.chat('hello'));
        openSettings('spending');
        await T.until(() => $('.sp-total'), 'the tab');
        const now = $('.sp-total').innerText;
        const month = $('.st-pane select');
        month.value = '2020-02';
        month.dispatchEvent(new Event('change'));
        await T.until(() => /4\.50/.test(text()), 'the old month');
        const old = { total: $('.sp-total').innerText, missing: [...document.querySelectorAll('.sp-missing')].map((e) => e.innerText), days: document.querySelectorAll('.sp-day').length,
          bars: [...document.querySelectorAll('.sp-day')].filter((d) => d.firstChild).map((d) => [d.title.replace(/^.*?: /, ''), d.firstChild.style.height]),
          models: [...document.querySelectorAll('.sp-model .top')].map((e) => e.innerText.replace(/\s+/g, ' ')) };
        T.button('.sp-model', 'Set price').click();
        await T.until(() => $('.small-modal input'), 'the price dialog');
        $('.small-modal input').value = '0.5 / 2';
        $('.small-modal form').requestSubmit();
        await T.until(() => !T.button('.sp-model', 'Set price'), 'the price');
        const price = (await api('/api/spending?month=2020-02')).priced.includes('far/big');

        const set = async (value, stop) => {
          const el = $('.st-input.usd');
          el.value = value;
          el.dispatchEvent(new Event('change'));
          await T.until(() => $('.st-input.usd') !== el, 'the limit ' + value);
          if (stop === undefined) return;
          const what = $('[aria-label="When the limit is reached"]');
          what.value = stop;
          what.dispatchEvent(new Event('change'));
          await T.until(() => $('#budget').classList.contains('stop') === (stop === 'stop') && what !== $('[aria-label="When the limit is reached"]'), stop);
        };
        await set('$0.00001', 'stop');
        const stopped = $('#budget').innerText;
        $('.settings-modal [aria-label=Close]').click();
        T.submit('keep this');
        await T.until(() => $('.error-box') && !S.busy, 'the refusal');
        const refused = { error: $('.error-box').innerText, input: $('#input').value };
        $('#budget').click();
        await T.until(() => $('.st-input.usd'), 'the tab again');
        await set('');
        await T.until(() => $('#budget').hidden, 'the line to go');
        return { now, old, price, stopped, refused };
      });
      match(r.now, /^about \$0\.0/);
      deepEqual(r.old, { total: 'about $4.50', days: 29,
        missing: ['1 call had no known price, so the real total is higher.', "1 call ended without a token count (stopped or cut off, or the provider doesn't report it), so its cost is not known."],
        bars: [['$3.00, 2 calls', '100%'], ['$1.50, 2 calls', '50%']],
        models: ['mock/m2 $3.00', 'mock/m1 $1.50', 'far/big Set price unknown'] });
      equal(r.price, true);
      match(r.stopped, /limit reached: about \$0\.0\d+ of \$0\.00001\. New messages are refused/);
      match(r.refused.error, /limit is reached/);
      equal(r.refused.input, 'keep this');
    } finally {
      await api.call('/api/spending/limit', 'PUT', { dollars: null });
      await api.call('/api/settings', 'PUT', { prices: { 'far/big': null } });
      await api.call('/api/connections/far', 'DELETE');
    }
  },

  async 'A slow settings tab does not mix into another'({ page }) {
    const text = await page.run(async () => {
      T.rules.push([/GET \/api\/connections$/, { delay: 400 }]);
      openSettings('connections');
      await T.sleep(60);
      $('.st-tabs [data-k=about]').click();
      await T.sleep(800);
      return $('.st-body').innerText;
    });
    match(text, /Keyboard/);
    ok(!/OpenAI API/.test(text), 'the Connections tab is shown too');
  },

  async 'Forms: adding a connection does not replace another'({ page, api }) {
    await api.call('/api/connections/openai', 'PUT', { kind: 'openai', base_url: 'https://example.invalid/v1', api_key: 'sk-page-old', models: [] });
    try {
      const r = await page.run(async () => {
        openSettings('connections');
        await T.until(() => $('.conn-list'), 'the tab');
        $('.st-pane [aria-label="Add Connection"]').click();
        const box = () => $('#modal-root').lastElementChild;
        const preset = box().querySelector('select');
        const inputs = () => [...box().querySelectorAll('input.st-input')];
        const pick = (v) => { preset.value = v; preset.dispatchEvent(new Event('change')); };
        const name = () => inputs().find((i) => i.placeholder === 'e.g. groq').value;
        pick('OpenAI'); pick('Groq');
        const followed = name();
        pick('OpenAI');
        T.button('#modal-root .modal-back:last-child', 'Save').click();
        await T.sleep(500);
        const openai = (await api('/api/connections')).find((c) => c.name === 'openai');
        // A model ID typed but not added with + is saved too.
        pick('Groq');
        inputs().find((i) => i.placeholder === 'Add a model ID').value = 'typed-model';
        T.button('#modal-root .modal-back:last-child', 'Save').click();
        await T.sleep(600);
        const groq = (await api('/api/connections')).find((c) => c.name === 'groq');
        return { followed, url: openai.base_url, models: groq && groq.models };
      });
      deepEqual(r, { followed: 'groq', url: 'https://example.invalid/v1', models: ['typed-model'] });
    } finally {
      await api.call('/api/connections/openai', 'DELETE');
      await api.call('/api/connections/groq', 'DELETE').catch(() => {});
    }
  },

  async 'Forms: the Claude skills switch works on the first click'({ page, api }) {
    await api.call('/api/skills/settings', 'PUT', { include_claude: true });
    const r = await page.run(async () => {
      openSettings('skills');
      await T.until(() => !/Loading/.test($('.skill-list').innerText), 'the skills');
      const sw = $('.st-pane .switch');
      const was = sw.getAttribute('aria-checked');
      sw.click();
      await T.sleep(500);
      return [was, sw.getAttribute('aria-checked'), (await api('/api/skills')).include_claude];
    });
    await api.call('/api/skills/settings', 'PUT', { include_claude: true });
    deepEqual(r, ['true', 'false', false]);
  },

  async 'Forms: Models Save sends only what was changed'({ page }) {
    const sent = await page.run(async () => {
      const bodies = [];
      const f = window.fetch;
      window.fetch = (url, o = {}) => { if (o.method === 'PUT' && url === '/api/settings') bodies.push(JSON.parse(o.body)); return f(url, o); };
      openSettings('models');
      await T.until(() => T.button('.st-pane', 'Save'), 'the tab');
      T.button('.st-pane', 'Save').click();
      await T.until(() => !$('.settings'), 'it to close');
      openSettings('models');
      await T.until(() => T.button('.st-pane', 'Save'), 'the tab again');
      [...document.querySelectorAll('.st-pane .field input')][1].value = 'mock/m2';
      T.button('.st-pane', 'Save').click();
      await T.until(() => !$('.settings'), 'it to close');
      return bodies;
    });
    deepEqual(sent, [{ fast_model: 'mock/m2' }]);
  },

  async 'Forms: typing goes on while a Climb price is saved'({ page, api }) {
    const r = await page.run(async () => {
      openSettings('models');
      await T.until(() => $('.climb-row'), 'the tab');
      const [input, output] = $('.climb-row').querySelectorAll('input.price');
      input.focus();
      input.value = '3';
      input.dispatchEvent(new Event('change'));
      output.focus();
      await T.until(() => !output.isConnected, 'the redraw');
      return document.activeElement.getAttribute('aria-label');
    });
    await api.call('/api/settings', 'PUT', { prices: { 'mock/m1': { input: 1, output: 2 } } });
    equal(r, 'output price of mock/m1');
  },

  async 'Forms: numbers with a comma'({ page, api }) {
    const r = await page.run(async () => {
      const sizes = ['1,5m', '32,000', '1,5k', '128k'].map(parseTokens);
      openSettings('spending');
      await T.until(() => $('.st-input.usd'), 'the tab');
      const el = $('.st-input.usd');
      el.value = '1,000';
      el.dispatchEvent(new Event('change'));
      await T.until(() => $('.st-input.usd') !== el, 'the limit');
      return { sizes, limit: (await api('/api/spending/limit')).dollars };
    });
    await api.call('/api/spending/limit', 'PUT', { dollars: null });
    deepEqual(r, { sizes: [1500000, 32000, 1500, 128000], limit: 1000 });
  },

  async 'Forms: MCP edit keeps multi-line values, Add keeps the other server'({ page, api }) {
    const env = { KEY: 'line one\nline two' };
    await api.call('/api/mcp/servers/pagec', 'PUT', { config: { command: 'x', args: ['a b'], env, disabled: true } });
    try {
      await page.run(async () => {
        openSettings('mcp');
        await T.until(() => $('.mcp-card'), 'the server');
        $('[aria-label="Edit pagec"]').click();
        $('#modal-root .modal-back:last-child form').requestSubmit();
        await T.until(() => $('#modal-root').children.length === 1, 'the save');
        T.button('.st-pane', 'Add server').click();
        const form = $('#modal-root .modal-back:last-child form');
        form.querySelector('input').value = 'pagec';
        form.querySelectorAll('input')[1].value = 'other';
        form.requestSubmit();
        await T.sleep(500);
      });
      const s = (await api.call('/api/mcp', 'GET')).value.servers.find((x) => x.name === 'pagec');
      deepEqual([s.config.command, s.config.env], ['x', env]);
    } finally {
      await api.call('/api/mcp/servers/pagec', 'DELETE');
    }
  },

  async 'A long project description wraps'({ page, api }) {
    const description = 'https://example.invalid/' + 'a'.repeat(300);
    const p = (await api.call('/api/projects', 'POST', { name: 'Wrap', description })).value;
    try {
      const over = await page.run(async (id) => {
        location.hash = '#/p/' + id;
        await T.until(() => $('.ph-desc'), 'the project');
        return $('.ph-desc').scrollWidth - $('.ph-desc').clientWidth;
      }, p.id);
      ok(over <= 1, over + ' px too wide');
    } finally {
      await api.call('/api/projects/' + p.id, 'DELETE');
    }
  },

  async 'MCP arguments survive the edit form'({ page }) {
    const args = ['npx', 'C:\\my dir\\', 'a"b', "it's", '', '--x=a b', 'a "b" c\'d'];
    deepEqual(await page.run((a) => splitArgs(joinArgs(a)), args), args);
  },

  async '"Set as default" is used for new chats'({ page }) {
    await page.run(async () => {
      await setField('model', 'mock/m1');
      await T.open(await T.chat('x', { model: 'mock/m2' }));
      $('#set-default').click();
      await T.until(() => S.info.default_model === 'mock/m2', 'the new default');
    });
    const sameTab = await page.run(() => { newChat(); return S.draft.model; });
    await page.load();
    deepEqual([sameTab, await page.run(() => S.draft.model)], ['mock/m2', 'mock/m2']);
  },

  async 'What the browser saved when the app was called Lumen is still used'({ page }) {
    await page.run(() => {
      localStorage.clear();
      localStorage.setItem('lumen.panel', '0');
      localStorage.setItem('lumen.draft', JSON.stringify({ mode: 'chat' }));
      localStorage.setItem('lumen.planner', JSON.stringify({ filter: { status: ['doing'] }, showDone: true }));
    });
    await page.load();
    const r = await page.run(() => ({ panel: $('#panel').hidden, mode: S.draft.mode, status: PL.filter.status, done: PL.showDone, old: Object.keys(localStorage).filter((k) => k.startsWith('lumen.')) }));
    await page.load('#/', { clear: true });
    deepEqual(r, { panel: true, mode: 'chat', status: ['doing'], done: true, old: [] });
  },

  async 'A damaged saved draft does not blank the page'({ page }) {
    await page.run(() => localStorage.setItem('noesys.draft', '{bad'));
    await page.load();
    equal(await page.run(() => !!$('.hero')), true);
  },

  async 'Code: every folder is a project, and its chats are below it'({ page, ws }) {
    const [a, b] = ['fold-a', 'fold-b'].map((n) => path.join(ws, n));
    for (const d of [a, b]) fs.mkdirSync(d);
    const r = await page.run(async (a, b) => {
      const r = {}, open = [];
      const group = (name) => [...document.querySelectorAll('.folder')].find((f) => f.querySelector('.folder-name .t').textContent === name);
      const listed = (name) => [...(group(name)?.querySelectorAll('.chat-item .t') || [])].map((e) => e.textContent);
      const named = async (cwd, title) => { const id = await T.chat('', { cwd }); await api('/api/chats/' + id, { method: 'PATCH', body: { title } }); return id; };
      const one = await named(a, 'a1');
      await named(b, 'b1');
      await loadChats();
      r.start = [listed('fold-a'), listed('fold-b')];
      // A new chat stays in the folder of the open one, and the + of a folder starts one there.
      await T.open(one);
      r.here = [group('fold-a').classList.contains('here'), group('fold-b').classList.contains('here'), $('#crumb').hidden];
      $('#new-chat').click();
      r.next = [workspaceCwd() === a, !S.chat];
      await send('hello');
      await T.until(() => listed('fold-a').length === 2, 'the second chat');
      r.same = S.chat.project === S.chats.find((c) => c.id === one).project;
      group('fold-b').querySelector('[aria-label="New chat in fold-b"]').click();
      r.plus = [workspaceCwd() === b, !S.chat, savedDraft().cwd === b];
      // The card switches too, and leaves the open chat where it is.
      await T.open(one);
      $('.ws-main').click();
      [...document.querySelectorAll('.folder-menu button')].find((x) => x.innerText.startsWith('fold-b')).click();
      r.card = [workspaceCwd() === b, !S.chat, listed('fold-a').length];
      // Another folder for the chat itself: it goes to that project.
      await T.open(one);
      await setField('cwd', b);
      r.moved = [listed('fold-a').length, listed('fold-b').sort()];
      // Long lists are short, and a folder can be closed.
      for (let i = 0; i < 7; i++) await named(b, 'more' + i);
      newChat();
      await loadChats();
      const n = () => listed('fold-b').length;
      r.long = [n(), group('fold-b').querySelector('.folder-rest').textContent];
      group('fold-b').querySelector('.folder-rest').click();
      r.long.push(n());
      group('fold-b').querySelector('.folder-name').click();
      r.long.push(n(), group('fold-b').querySelector('.folder-n').textContent);
      return r;
    }, a, b);
    deepEqual(r, { start: [['a1'], ['b1']], here: [true, false, true], next: [true, true], same: true, plus: [true, true, true], card: [true, true, 2],
      moved: [1, ['a1', 'b1']], long: [5, 'Show 4 more', 9, 0, '9'] });
  },

  async 'A deleted project is in the trash, and can be restored from there'({ page, ws }) {
    const cwd = path.join(ws, 'binned');
    fs.mkdirSync(cwd);
    const r = await page.run(async (cwd) => {
      const r = {}, id = await T.chat('', { cwd });
      await loadChats();
      const p = S.projects.find((x) => x.name === 'binned');
      const press = async (text) => { const wait = deleteProject(p); await T.until(() => $('#modal-root h2'), 'the question'); T.button('#modal-root', text).click(); await wait; };
      await press('Move to trash');
      await T.until(() => S.view === 'projects' && !S.chats.some((c) => c.id === id), 'it to go');
      T.button('.page-tools', 'Trash').click();
      const row = () => [...document.querySelectorAll('.pn-row')].find((x) => x.textContent.includes('binned'));
      await T.until(row, 'the trash');
      r.row = /1 chat · Deleted/.test(row().textContent);
      T.button('.pn-row', 'Restore').click();
      await T.until(() => !row() && S.chats.some((c) => c.id === id), 'it to come back');
      T.button('.page-head', 'Back to projects').click();
      await T.until(() => [...document.querySelectorAll('.pc-name')].some((x) => x.textContent === 'binned'), 'the projects');
      return r;
    }, cwd);
    deepEqual(r, { row: true });
  },

  async 'A question shows as buttons, and the answer stays in the chat'({ page }) {
    const r = await page.run(async () => {
      const r = {}, ask = (q) => send('#tool AskUser ' + JSON.stringify(q));
      const opts = () => [...document.querySelectorAll('.ask-opt')];
      await T.open(await T.chat(''));
      ask({ question: 'Which <b>one</b>?', options: [{ label: 'First', description: 'the usual' }, { label: 'Second' }] });
      await T.until(() => opts().length === 2, 'the question');
      r.card = [$('.ask .q').textContent, opts()[0].innerText.split('\n')];
      opts()[1].click();
      await T.until(() => $('.asked b') && !$('.ask'), 'the answer');
      r.said = [$('.asked').innerText.split('\n')];
      await T.until(() => !S.busy, 'the end');
      ask({ question: 'Several?', options: ['A', 'B', 'C'], multiple: true });
      await T.until(() => opts().length === 3, 'the second question');
      opts()[0].click(); await T.sleep(80); opts()[2].click(); await T.sleep(80);
      r.on = opts().map((o) => o.getAttribute('aria-pressed')).join();
      const own = $('.ask input'); own.value = 'and D'; own.dispatchEvent(new Event('input'));
      T.button('.ask', 'Answer').click();
      await T.until(() => !S.busy, 'the end');
      // The same after the chat is loaded again.
      const id = S.chat.id;
      newChat(); await T.open(id);
      r.after = [...document.querySelectorAll('.asked b')].map((b) => b.textContent);
      return r;
    });
    deepEqual(r, { card: ['Which <b>one</b>?', ['First', 'the usual']], said: [['Which <b>one</b>?', 'Second']], on: 'true,false,true', after: ['Second', 'A, C, and D'] });
  },

  async 'Planner: what repeats is on each of its days, and a task goes to its next date'({ page, api }) {
    await emptyPlanner(api);
    const add = async (v) => (await api.call('/api/planner/items', 'POST', v)).value;
    await add({ kind: 'event', title: 'Yoga', when: '2030-04-29T18:00', end: '2030-04-29T19:00', repeat: 'weekly' });
    await add({ kind: 'event', title: 'Pay', when: '2030-01-31', repeat: 'monthly' });
    await page.load('#/planner/calendar', { clear: true });
    const r = await page.run(async () => {
      const r = {}, days = (title) => [...document.querySelectorAll('.pn-bar2')].filter((b) => b.textContent.includes(title)).map((b) => b.dataset.key.slice(-10));
      await T.until(() => PL.items, 'the items');
      PL.month = '2030-05'; drawPlanner();
      r.yoga = days('Yoga'); r.pay = days('Pay');
      r.still = $('.pn-bar2').draggable;
      // Leave one day out, and put it back.
      [...document.querySelectorAll('.pn-bar2')].find((b) => b.dataset.key.endsWith('2030-05-13')).click();
      $('#pn-detail [data-key=skip]').click();
      await T.until(() => days('Yoga').length === r.yoga.length - 1, 'the day to go');
      r.skipped = days('Yoga').includes('2030-05-13');
      $('.pn-skips [data-key^=unskip]').click();
      await T.until(() => days('Yoga').length === r.yoga.length, 'the day to come back');
      // Until a day, in the panel.
      await plSet(PL.items.find((i) => i.title === 'Yoga'), { until: '2030-05-20' });
      r.until = days('Yoga').at(-1);
      // A new task that repeats, from the panel.
      plClose(); location.hash = '#/planner/list';
      await T.until(() => PL.tab === 'list', 'the list');
      plNew({ title: 'Rent', when: plToday() });
      $('#pn-detail [data-key="d.repeat.new"]').click();
      T.button('.pn-pop', 'Every day').click();
      T.button('.pn-dadd', 'Add').click();
      await T.until(() => $('.pn-table .pn-check'), 'the task');
      $('.pn-table .pn-check').click();
      const rent = () => PL.items.find((i) => i.title === 'Rent');
      await T.until(() => rent().when === plAfter(plToday(), 1), 'the next date');
      r.rent = [rent().status, rent().repeat];
      // The page and the server count the same days.
      const list = { daily: '2030-01-01', weekdays: '2030-01-04', biweekly: '2030-01-07', monthly: '2030-01-31', yearly: '2028-02-29' };
      r.same = [];
      for (const [repeat, when] of Object.entries(list)) {
        const i = await api('/api/planner/items', { method: 'POST', body: { title: repeat, when, repeat } }); // a task: done, it goes to the next
        const next = [];
        for (let n = 1; n < 5; n++) next.push((await api('/api/planner/items/' + i.id, { method: 'PATCH', body: { status: 'done' } })).when);
        r.same.push(JSON.stringify(next) === JSON.stringify([1, 2, 3, 4].map((n) => plNth(repeat, when, n))) || [repeat, next]);
      }
      return r;
    });
    await emptyPlanner(api);
    deepEqual(r, { yoga: ['2030-04-29', '2030-05-06', '2030-05-13', '2030-05-20', '2030-05-27'], pay: ['2030-04-30', '2030-05-31'], still: false, skipped: false, until: '2030-05-20', rent: ['todo', 'daily'], same: [true, true, true, true, true] });
  },

  async 'Chat and Code have their own chats, start pages and models'({ page }) {
    const r = await page.run(async () => {
      const r = {};
      const listed = () => [...document.querySelectorAll('.chat-item .t')].map((e) => e.textContent).filter((t) => /^side/.test(t));
      const go = async (side, done) => { $(`#sides [data-side=${side}]`).click(); await T.until(done, 'the side ' + side); };
      const on = () => [...document.querySelectorAll('#sides .on[aria-pressed=true]')].map((b) => b.dataset.side).join();
      const make = async (title, mode) => (await api('/api/chats', { method: 'POST', body: { mode } }).then((c) => api('/api/chats/' + c.id, { method: 'PATCH', body: { title } }))).id;
      const talk = await make('side talk', 'chat'), work = await make('side work', 'agent');
      await loadChats();
      r.start = [on(), listed(), $('#new-label').textContent, !!$('#ws-card').offsetParent];
      await setField('model', 'mock/m2');
      await go('chat', () => S.side === 'chat');
      r.chat = [on(), listed(), $('#new-label').textContent, !!$('#ws-card').offsetParent, !!$('#cwd-btn').offsetParent, S.draft.mode, S.draft.model, $('.hero-title').textContent === greeting()];
      r.greet = [3, 9, 15, 20].map(greeting).map((g) => g.split(',')[0]);

      // Each side comes back to the chat that was open on it, also from another page.
      await T.open(talk);
      await go('agent', () => !S.chat);
      r.model = [S.draft.mode, S.draft.model];
      await T.open(work);
      await go('chat', () => S.chat && S.chat.id === talk);
      location.hash = '#/planner';
      await T.until(() => S.view === 'planner', 'the planner');
      await go('agent', () => S.view === 'chat' && S.chat && S.chat.id === work);
      $('#new-chat').click();
      await go('chat', () => S.chat && S.chat.id === talk);
      await go('agent', () => !S.chat && S.view === 'chat');

      // A link to a chat of the other side goes there, and what is searched for is found on both.
      await T.open(talk);
      r.link = [on(), listed()];
      const q = $('#search');
      q.value = 'side'; q.dispatchEvent(new Event('input'));
      await T.until(() => listed().length === 2, 'both');
      r.search = [listed(), [...document.querySelectorAll('.group-label')].at(-1).textContent];
      q.value = ''; q.dispatchEvent(new Event('input'));
      await T.until(() => listed().length === 1, 'the list');

      // The menu of a chat gives it to the other side, open or not.
      const move = async (id, label) => { chatMenu($('#sides'), S.chats.find((c) => c.id === id)); [...document.querySelectorAll('#menu-root button')].find((b) => b.innerText.startsWith(label)).click(); await T.until(() => !S.chats.some((c) => c.id === id && sideOf(c) === (/Code/.test(label) ? 'chat' : 'agent')), label); await T.sleep(100); };
      await move(talk, 'Move to Code');
      r.moved = [on(), listed().sort(), S.chat.mode];
      await move(work, 'Move to Chat');
      r.other = [on(), listed(), S.chat.id === talk];
      await go('chat', () => !S.chat);
      return r;
    });
    await page.load();
    r.again = await page.run(() => [S.side, S.draft.mode, document.querySelector('#sides .on').dataset.side]);
    await page.load('#/', { clear: true });
    deepEqual(r, {
      start: ['agent', ['side work'], 'New Code Chat', true],
      chat: ['chat', ['side talk'], 'New Chat', false, false, 'chat', 'mock/m1', true],
      greet: ['Hello', 'Good morning', 'Good afternoon', 'Good evening'],
      model: ['agent', 'mock/m2'],
      link: ['chat', ['side talk']], search: [['side talk', 'side work'], 'In Code'],
      moved: ['agent', ['side talk', 'side work'], 'agent'], other: ['agent', ['side talk'], true],
      again: ['chat', 'chat', 'chat'],
    });
  },

  async 'A project page starts chats of the side one is on, and lists both'({ page, api, ws }) {
    const p = (await api.call('/api/projects', 'POST', { name: 'Both sides' })).value;
    const q = (await api.call('/api/projects', 'POST', { name: 'Talk only' })).value;
    await api.call('/api/projects/' + q.id, 'PATCH', { mode: 'chat' });
    for (const mode of ['agent', 'chat', 'chat']) await api.call('/api/chats', 'POST', { mode, project: p.id, cwd: ws });
    const r = await page.run(async (p, q) => {
      const heads = () => [...document.querySelectorAll('.proj-chats .sugg-head')].map((e) => e.textContent);
      const open = async (id) => { location.hash = '#/p/' + id; await T.until(() => S.project && S.project.project.id === id && S.view === 'project', 'the project'); };
      const r = {};
      await open(p);
      r.code = [heads(), document.querySelectorAll('.pchat').length, S.draft.mode];
      $('#sides [data-side=chat]').click();
      r.chat = [S.view, heads(), S.draft.mode, S.draft.project === p, !!$('#cwd-btn').offsetParent];
      $('#sides [data-side=agent]').click();
      await open(q); // its own setting counts
      r.own = [S.side, S.draft.mode];
      return r;
    }, p.id, q.id);
    await page.load('#/', { clear: true });
    deepEqual(r, {
      code: [['1 code chat in this project', '2 chats in this project'], 3, 'agent'],
      chat: ['project', ['2 chats in this project', '1 code chat in this project'], 'chat', true, false],
      own: ['chat', 'chat'],
    });
  },

  async 'Quick moves between Chat and Code end in the last one'({ page }) {
    const r = await page.run(async () => {
      const id = await T.chat('x');
      await T.open(id);
      T.rules.push([/PATCH/, { delay: 250 }]);
      moveToSide(S.chat, 'chat');
      await T.sleep(30);
      moveToSide(S.chat, 'agent');
      await T.sleep(1100);
      return { shown: $('#sides .on').dataset.side, saved: (await api('/api/chats/' + id)).meta.mode };
    });
    deepEqual(r, { shown: 'agent', saved: 'agent' });
  },

  async 'Only one sign-in dialog at a time'({ page }) {
    const dialogs = await page.run(async () => {
      T.rules.push([/GET/, { status: 401 }]);
      for (let i = 0; i < 4; i++) api('/api/info').catch(() => {});
      await T.sleep(400);
      return document.querySelectorAll('#modal-root .modal').length;
    });
    equal(dialogs, 1);
  },

  // ---- Controls

  async 'Sidebar, composer and header buttons work'({ page }) {
    const r = await page.run(async () => {
      const r = {};
      const click = async (q) => { $(q).click(); await T.sleep(120); };
      const modal = () => { const t = $('#modal-root h2')?.innerText; $('#modal-root').innerHTML = ''; return t; };
      const menu = () => { const t = $('#menu-root').innerText.split('\n')[0]; closeMenu(); return t; };
      S.info.folder_picker = false; // as from another computer: the path is typed
      await click('.ws-main'); r.workspace = $('.folder-menu').innerText.trim().split('\n').at(-1); await click('.folder-menu button:last-child'); r.openFolder = modal();
      await click('.ws-switch'); r.switchWorkspace = !!$('.folder-menu'); closeMenu();
      await click('#cwd-btn'); r.folder = modal();
      await click('#user-btn'); await click('.user-menu button'); r.settings = modal();
      await click('#perm-btn'); r.permission = menu();
      await click('#plus'); r.plus = menu();
      await click('#user-btn'); r.user = menu();
      await click('#model-btn'); r.model = !!$('.model-menu'); closeMenu();
      await click('#collapse'); r.collapsed = document.body.classList.contains('sb-closed');
      await click('#expand'); r.expanded = !document.body.classList.contains('sb-closed');
      await T.open(await T.chat('buttons'));
      await loadChats();
      await click('#chat-menu'); r.chatMenu = menu();
      await click('.chat-item.active .pin-btn');
      await T.until(() => S.chat.pinned, 'the chat to be pinned');
      await click('#new-chat'); r.newChat = !S.chat;
      await click('#nav-projects'); await T.until(() => S.view === 'projects', 'the projects page');
      return r;
    });
    deepEqual(r, {
      workspace: 'Open another folder…', openFolder: 'Open a folder', switchWorkspace: true, folder: 'Working folder', settings: 'Settings',
      permission: 'When should the agent ask?', plus: 'Upload files', user: 'Settings', model: true,
      collapsed: true, expanded: true, chatMenu: 'Rename', newChat: true,
    });
  },

  async 'The theme in the account menu goes through all three'({ page }) {
    const themes = await page.run(async () => {
      const seen = [];
      for (let i = 0; i < 3; i++) { $('#user-btn').click(); [...document.querySelectorAll('.user-menu button')].find((b) => b.innerText.startsWith('Theme')).click(); await T.sleep(120); seen.push(document.documentElement.dataset.theme); }
      return seen;
    });
    deepEqual(themes, ['oled', 'light', 'dark']);
  },

  async 'Keyboard shortcuts'({ page }) {
    const r = await page.run(async () => {
      const r = {};
      const key = (k, o = {}) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, ctrlKey: true, bubbles: true, cancelable: true, ...o }));
      const closed = () => document.body.classList.contains('sb-closed');
      await T.open(await T.chat('x'));
      key('n'); r.newChat = !S.chat;
      key('k'); r.focus = document.activeElement.id;
      key('P', { shiftKey: true }); await T.sleep(300); r.projects = S.view;
      key('O', { shiftKey: true }); r.newChatToo = S.view;
      const before = closed();
      key('S', { shiftKey: true }); r.sidebar = closed() !== before;
      openSettings(); key('Escape', { ctrlKey: false }); r.escape = !$('.modal');
      document.dispatchEvent(new Event('keydown', { bubbles: true })); // autofill sends these
      return r;
    });
    deepEqual(r, { newChat: true, focus: 'search', projects: 'projects', newChatToo: 'chat', sidebar: true, escape: true });
  },

  async 'Search shows current and real matches'({ page }) {
    const r = await page.run(async () => {
      await T.chat('zebra text');
      await T.chat('something else');
      const type = (v) => { $('#search').value = v; $('#search').dispatchEvent(new Event('input')); };
      type('zebra');
      await T.until(() => S.chats.length > 0 && S.chats.every((c) => /zebra/.test(c.title)), 'the matches');
      // An older, slower answer must not replace a newer one.
      T.rules.push([/q=zeb$/, { delay: 600 }]);
      S.search = 'zeb'; loadChats();
      await T.sleep(50);
      S.search = ''; await loadChats();
      await T.sleep(800);
      return { current: S.chats.length === (await api('/api/chats')).length, fileWords: (await api('/api/chats?q=messages')).length };
    });
    deepEqual(r, { current: true, fileWords: 0 });
  },

  async 'An archived chat offers Unarchive'({ page }) {
    const menu = await page.run(async () => {
      const id = await T.chat('old');
      await api('/api/chats/' + id, { method: 'PATCH', body: { archived: true } });
      await T.open(id);
      $('#chat-menu').click();
      return $('#menu-root').innerText;
    });
    match(menu, /Unarchive/);
  },

  async 'Copy works twice in a row and without a clipboard'({ page }) {
    const stuck = await page.run(async () => {
      const b = document.createElement('button');
      b.innerHTML = ICON.copy;
      const before = b.innerHTML;
      document.body.append(b);
      Object.defineProperty(navigator, 'clipboard', { value: { writeText: async () => {} }, configurable: true });
      copyText('x', b);
      await T.sleep(50);
      copyText('x', b);
      await T.sleep(1500);
      const stuck = b.innerHTML !== before;
      Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
      copyText('x', null);
      return stuck;
    });
    equal(stuck, false);
  },

  async 'At 125% scale everything stays in the window'({ page }) {
    const r = await page.run(async () => {
      const box = (q) => $(q).getBoundingClientRect();
      S.ui.ui_scale = 1.25;
      applyUi();
      await T.sleep(200);
      $('#model-btn').click();
      await T.sleep(300);
      const menuOffset = Math.round(Math.abs(box('#menu-root > *').left - box('#model-btn').left));
      closeMenu();
      const app = box('#app').bottom <= innerHeight + 1;
      openSettings();
      await T.sleep(300);
      return { menuOffset, app, settings: box('.modal').bottom <= innerHeight };
    });
    ok(r.menuOffset <= 2, `the menu is ${r.menuOffset} px off`);
    deepEqual([r.app, r.settings], [true, true]);
  },

  async 'Quit Noesys, where the page is all there is to see of it'({ page, base }) {
    const r = await page.run(async () => {
      const entry = () => { closeMenu(); $('#user-btn').click(); return T.button('.user-menu', 'Quit Noesys'); };
      const quit = async () => {
        entry().click();
        await T.until(() => T.button('.modal', 'Quit'), 'the question');
        T.button('.modal', 'Quit').click();
      };
      const usually = !!entry(); // this one was started with `noesys serve`
      S.info.can_quit = true;
      await quit();
      await T.until(() => /opened as an app/.test($('#toast').textContent), 'the refusal');
      const stays = !!$('#input');
      T.rules.push([/POST \/api\/quit/, { status: 200 }]);
      await quit();
      return { usually, stays };
    });
    deepEqual(r, { usually: false, stays: true });
    // Another page then, with nothing of the app in it.
    const now = () => page.run(() => [typeof S, location.href, document.body.innerText.trim()]).catch(() => []);
    let shown;
    for (let i = 0; i < 40 && !/has quit/.test(shown); i++) { await new Promise((r) => setTimeout(r, 100)); shown = (await now()).join(' '); }
    match(shown, new RegExp(`^undefined blob:${base}/\\S+ Noesys has quit\\s+You can close this tab\\.$`));
  },
};
