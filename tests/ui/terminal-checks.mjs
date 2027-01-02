// Checks of the user's terminals in the page (src/webui/terminal/), with real shells. Functions given
// to `page.run` see the page's globals (`TE`, `teText`, ...) and the helpers `T` of browser.mjs.
import assert from 'node:assert/strict';

const { equal, ok, match, doesNotMatch } = assert;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const WIN = process.platform === 'win32';

/// Press a key as the keyboard does. `modifiers`: 2 is Ctrl, 8 is Shift.
async function press(page, key, number, modifiers = 0, code = key) {
  const e = { key, code, windowsVirtualKeyCode: number, modifiers };
  await page.cdp('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...e });
  await page.cdp('Input.dispatchKeyEvent', { type: 'keyUp', ...e });
}
const backtick = (page, modifiers = 2) => press(page, '`', 192, modifiers, 'Backquote');
/// Type a command, and run it.
async function enter(page, text) {
  await page.cdp('Input.insertText', { text });
  await press(page, 'Enter', 13);
}

/// Close what is left of the check before, and choose a shell that starts quickly.
const reset = (page) => page.run(async (shell) => {
  for (const t of (await api('/api/terminal')).list) await api('/api/terminal/' + t.id, { method: 'DELETE' });
  TE.shell = shell;
  await T.until(() => !TE.open, 'the panel to close');
}, WIN ? 'cmd' : 'sh');
const ready = (page) => page.run(() => T.until(() => TE.screen && /[>$#]$/.test(teText(50).trim()), 'the prompt of the shell', 12000));
const shows = (page, text) => page.run((text) => T.until(() => teText(50).includes('\n' + text), `"${text}" in the terminal`, 10000), text);

export const terminalChecks = {
  async 'A terminal runs what is typed, and goes on when the page is loaded again'({ page, ws }) {
    await reset(page);
    await page.click(() => document.querySelector('#terminal-btn'));
    await ready(page);
    // What it prints isn't what was typed: so it was the shell.
    await enter(page, WIN ? 'echo one-%OS:~0,0%two & cd' : 'echo one-$((1+1))two; pwd');
    await shows(page, WIN ? 'one-two' : 'one-2two');
    await sleep(200);
    const text = await page.run(() => teText(50)), plain = (s) => s.replaceAll('\\', '/').toLowerCase();
    ok(plain(text).includes('\n' + plain(ws)), 'it runs in the folder of the chat:\n' + text);

    await page.load('#/');
    await ready(page);
    equal(await page.run(() => teText(50)), text, 'the same is there after the reload');
    ok(await page.run(() => document.activeElement !== TE.input), 'the keyboard stays with the message box');

    await page.click(() => document.querySelector('.te-x'));
    await page.run(() => T.until(() => !TE.open && !TE.list.length, 'the panel to close with its last terminal'));
  },

  async 'The assistant sees a terminal only when the user allows it'({ page }) {
    await reset(page);
    await page.run(async () => { await T.open(await T.chat('', { permission_mode: 'ask' })); });
    await backtick(page);
    await ready(page);
    await enter(page, WIN ? 'echo se%OS:~0,0%cret' : 'echo se""cret');
    await shows(page, 'secret');
    const turn = (answer) => page.run(async (answer) => {
      const turn = send('#tool TerminalRead {}');
      await T.until(() => T.button('.perm', answer), 'the question');
      const asked = $('.perm').innerText;
      T.button('.perm', answer).click();
      await turn;
      await T.sleep(200);
      return { asked, got: S.items.at(-1).parts.filter((p) => p.type === 'tool').map((p) => p.result ?? JSON.stringify(p)).join() };
    }, answer);
    const no = await turn('Deny');
    match(no.asked, /last 200 lines of terminal \d+/);
    match(no.asked, /passwords/);
    doesNotMatch(no.got, /\bsecret\b/);
    match((await turn('Allow')).got, /\bsecret\b/);
    await reset(page);
  },

  async 'In a terminal Esc and Ctrl+C belong to the shell, and Ctrl+` leads in and out'({ page }) {
    await reset(page);
    await page.run(() => $('#input').focus());
    await backtick(page);
    await ready(page);
    await enter(page, WIN ? 'ping -t 127.0.0.1' : 'sleep 1000'); // doesn't end by itself
    await sleep(700);
    await page.run(() => { window.escaped = 0; document.addEventListener('keydown', (e) => { if (e.key === 'Escape') window.escaped++; }); });
    await press(page, 'Escape', 27);
    equal(await page.run(() => window.escaped), 0, 'Esc would stop the reply of the assistant');
    await press(page, 'c', 67, 2, 'KeyC');
    await sleep(WIN ? 900 : 300);
    await enter(page, WIN ? 'echo fr%OS:~0,0%ee' : 'echo fr""ee');
    await shows(page, 'free');

    await backtick(page);
    ok(await page.run(() => !TE.open && document.activeElement.id === 'input'), 'out of it, to the message box');
    await backtick(page);
    await page.run(() => T.until(() => TE.open && teText(50).includes('free') && document.activeElement === TE.input, 'the terminal as it was'));
    await backtick(page, 2 + 8);
    await page.run(() => T.until(() => document.querySelectorAll('.te-tab').length === 2, 'one more', 8000));
    await reset(page);
  },

  async 'On a page without a message box the terminal closes, and the page stays'({ page }) {
    await reset(page);
    await page.run(async () => { location.hash = '#/planner'; await T.until(() => S.view === 'planner', 'the planner'); });
    await backtick(page);
    await ready(page);
    await backtick(page);
    await page.run(() => T.until(() => !TE.open, 'the panel to close'));
    const at = () => page.run(() => `${S.view} ${location.hash} ${document.activeElement.id}`);
    equal(await at(), 'planner #/planner terminal-btn', 'there is no message box on this page');
    // The last shell ends, with the keyboard in it. One that ends sooner keeps its tab, with the code.
    await backtick(page);
    await ready(page);
    await sleep(2100);
    await enter(page, 'exit');
    await page.run(() => T.until(() => !TE.open && !TE.list.length, 'the panel to close with its last terminal'));
    equal(await at(), 'planner #/planner terminal-btn');
  },

  async 'A terminal copies a broken line whole, and a click opens an address'({ page }) {
    await reset(page);
    await page.click(() => document.querySelector('#terminal-btn'));
    await ready(page);
    const url = 'http://127.0.0.1:9/' + 'long/'.repeat(50);
    await enter(page, `echo see ${url}, please`);
    await shows(page, `see ${url}, please`);
    const copied = await page.run(() => {
      const rows = teRows(), from = rows.findIndex((el) => el.textContent.startsWith('see ')), to = rows.findIndex((el, i) => i > from && el.textContent.includes('please'));
      getSelection().setBaseAndExtent(rows[from], 0, rows[to], rows[to].childNodes.length);
      const clipboardData = new DataTransfer();
      TE.view.dispatchEvent(new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true }));
      getSelection().removeAllRanges();
      return { lines: to - from + 1, text: clipboardData.getData('text/plain') };
    });
    ok(copied.lines > 1, 'the panel is narrower than the line');
    equal(copied.text, `see ${url}, please`);

    // In the second line of the address.
    const [x, y] = await page.run(() => {
      window.open = (to) => { window.opened = to; };
      const r = teRows().findLast((el) => el.textContent.startsWith('see ')).nextSibling.getBoundingClientRect();
      return [r.left + 50, r.top + 8];
    });
    for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) await page.cdp('Input.dispatchMouseEvent', { type, x, y, button: type === 'mouseMoved' ? 'none' : 'left', clickCount: 1 });
    await sleep(100);
    equal(await page.run(() => window.opened), url);
    await reset(page);
  },
};
