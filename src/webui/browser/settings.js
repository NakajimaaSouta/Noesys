// Settings → Browser, and the dialog that deletes what the browser has kept.

const brSave = async (patch) => {
  const ok = await saveUi({ browser: { ...BR_USUAL, ...S.ui.browser, ...patch } });
  if (ok) brSay('settings');
  return ok;
};

async function browserTab(el) {
  const sw = (k, label, help) => row(label, toggle(!!brSet(k), (on) => brSave({ [k]: on })), help);
  const engine = h('div', { class: 'br-engine' });
  el.append(
    section('Browsing',
      row('Search engine', engine, 'For what is typed into the address field and is no address.'),
      row('Links in chats open', selectEl(brSet('links'), [['here', 'In this browser'], ['outside', 'In your own browser']], (v) => brSave({ links: v })), 'With Shift, a link always opens in your own browser.'),
      sw('restore', 'Open the tabs of the last time again'),
      sw('strict', 'Strict tracking prevention', 'Blocks more of what follows you from site to site. A few pages may not work with it.'),
      sw('passwords', 'Offer to save passwords', 'They are kept by WebView2, encrypted, in this Windows account.')),
    hr(),
    section('Assistant',
      sw('agent', 'The assistant can use the browser', 'It opens pages in tabs of its own, which you can watch. It asks before it opens or does something, as the approvals of the chat say.'),
      sw('show', 'Show the browser when it does'),
      sw('share', 'Its tabs use your sign-ins', 'Then it can do on a site what you can do there, also when a page talks it into something. Without this it has cookies of its own, and can still ask for the tab you have open. Takes effect in new tabs.')),
    hr(),
    section('Data',
      row('History, cookies and cache', h('button', { class: 'btn', onclick: brClearDialog }, 'Delete data…'), 'Everything stays on this computer, in ~/.noesys.')));
  if (!BR.known.engines.length) await brLoad();
  const named = BR.known.engines.some((e) => e.id === brSet('engine'));
  const own = h('input', { class: 'st-input', placeholder: 'https://example.com/?q=%s', value: named ? '' : brSet('engine'), 'aria-label': 'Address of the search engine, with %s for the words', hidden: named });
  own.onchange = () => {
    const url = own.value.trim();
    if (!/^https?:\/\/\S+%s/.test(url)) { toast('The address needs %s where the words go', true); return; }
    brSave({ engine: url });
  };
  engine.append(selectEl(named ? brSet('engine') : 'own', [...BR.known.engines.map((e) => [e.id, e.name]), ['own', 'Another one…']], (v) => {
    own.hidden = v !== 'own';
    if (v === 'own') own.focus(); else brSave({ engine: v });
  }), own);
}

const BR_SINCE = [['3600', 'The last hour'], ['86400', 'The last day'], ['604800', 'The last week'], ['0', 'All of it']];

function brClearDialog() {
  let since = '3600';
  const parts = { history: true, sites: true };
  const box = (k, label, help) => h('label', { class: 'br-check' }, h('input', { type: 'checkbox', checked: parts[k], onchange: (e) => { parts[k] = e.target.checked; } }), h('span', {}, label, h('span', { class: 'st-help' }, help)));
  const go = h('button', { class: 'btn danger', onclick: async () => {
    const from = +since ? Date.now() - since * 1000 : 0;
    go.disabled = true;
    try {
      if (parts.history) await api('/api/browser/history', { method: 'DELETE', body: { since: from } });
      if (parts.sites) await brGet('clear', { since: from }, 90);
      m.close();
      toast('Deleted');
      BR.sheetId = ''; // what is shown may list it
      brLoad();
      brDraw();
    } catch (e) { toast(`Not everything could be deleted: ${e.message}`, true); }
    go.disabled = false;
  } }, 'Delete');
  const m = modal('Delete browsing data', h('div', {},
    row('From', selectEl(since, BR_SINCE, (v) => { since = v; })),
    box('history', 'History', 'The pages you visited. Bookmarks stay.'),
    box('sites', 'Cookies, other data of sites, and the cache', 'You will be signed out of sites, and so will the assistant.'),
    h('div', { class: 'br-btns' }, h('button', { class: 'btn', onclick: () => m.close() }, 'Cancel'), go)), { small: true });
}
