// A page as text, for a model that can't see it, with a number for everything that can be
// clicked or filled in: "[Sign in](7 button)". It runs in a world of its own next to the
// page's scripts: they can't see or change it, and it can't see their variables.
if (!globalThis.noesys) globalThis.noesys = (() => {
  const BREAK = Symbol('a new line');
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'head', 'link', 'meta', 'base', 'title', 'datalist', 'param', 'source', 'track', 'map']);
  const KINDS = {
    button: 'button', link: '', checkbox: 'checkbox', radio: 'radio', switch: 'switch', tab: 'tab', menuitem: 'menu item', menuitemcheckbox: 'checkbox',
    menuitemradio: 'radio', option: 'option', combobox: 'list', listbox: null, textbox: 'text field', searchbox: 'text field', slider: 'slider', spinbutton: 'number field', treeitem: 'item',
  };
  const INPUTS = { checkbox: 'checkbox', radio: 'radio', submit: 'button', button: 'button', reset: 'button', image: 'button', file: 'file field', password: 'password field', range: 'slider', number: 'number field', color: 'color field', date: 'date field', time: 'time field', 'datetime-local': 'date and time field', month: 'month field', week: 'week field' };
  const CONTROLS = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable=""],[contenteditable=true],[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],[role=combobox],[role=textbox]';
  const MOST_NODES = 80000, MOST_TEXT = 600000;

  /// The elements by their number, and the other way round.
  const elements = new Map(), numbers = new WeakMap();
  let next = 1;

  const tidy = (s) => String(s ?? '').replace(/[\uE000-\uF8FF\u200B-\u200D\uFEFF]/g, '').replace(/\s+/g, ' ').trim();
  const clip = (s, n) => (s.length > n ? s.slice(0, n - 1).trimEnd() + '…' : s);
  const style = (el) => el.ownerDocument.defaultView.getComputedStyle(el);
  const byId = (el, attr) => (el.getAttribute(attr) || '').split(/\s+/).filter(Boolean).map((id) => el.getRootNode().getElementById?.(id)).filter(Boolean);

  function number(el) {
    let n = numbers.get(el);
    if (!n) {
      n = next++;
      numbers.set(el, n);
      elements.set(n, new WeakRef(el));
    }
    return n;
  }

  /// Is it there for somebody who looks at the page?
  function shown(el, css) {
    if (el.getAttribute('aria-hidden') === 'true' || el.inert) return false;
    return !el.checkVisibility || el.checkVisibility() || css.display === 'contents';
  }

  /// What can be done with it: its kind, or null when it only says something.
  function kindOf(el, css, above) {
    const tag = el.localName, role = (el.getAttribute('role') || '').trim().split(/\s+/)[0];
    if (tag === 'input') return el.type === 'hidden' ? null : INPUTS[el.type] || 'text field';
    if (tag === 'select') return 'list';
    if (tag === 'textarea') return 'text field';
    if (role in KINDS) return KINDS[role];
    if (tag === 'a' && el.hasAttribute('href')) return '';
    if (tag === 'button' || tag === 'summary') return 'button';
    if (el.isContentEditable && !el.parentElement?.isContentEditable) return 'text field';
    if (tag === 'label' || tag === 'html' || tag === 'body') return null;
    // Many pages make buttons of anything. The hand of the mouse gives them away.
    const made = el.hasAttribute('onclick') || css.cursor === 'pointer' && above !== 'pointer' || el.tabIndex >= 0 && el.hasAttribute('tabindex') && !role;
    return made && !el.querySelector(CONTROLS) && el.textContent.length < 300 ? 'button' : null;
  }

  /// What a label says, without what stands in a field inside it.
  const labelText = (node) => (node.nodeType === 3 ? node.data : node.nodeType !== 1 || SKIP.has(node.localName) || node.matches('select,textarea,button,[contenteditable]') ? ' ' : [...node.childNodes].map(labelText).join(''));

  function nameOf(el) {
    const label = tidy(byId(el, 'aria-labelledby').map((x) => x.textContent).join(' ')) || tidy(el.getAttribute('aria-label'));
    if (label) return label;
    const labels = el.labels ? tidy([...el.labels].map(labelText).join(' ')) : '';
    return labels || tidy(el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt'))
      || tidy(el.querySelector?.('svg title')?.textContent) || tidy(el.querySelector?.('img[alt]')?.alt);
  }

  /// A name for what has none: better than nothing to go by.
  function fallback(el) {
    if (el.localName === 'a') {
      try { const u = new URL(el.href); return clip(decodeURIComponent(u.pathname.split('/').filter(Boolean).pop() || u.host), 40); } catch { /* not an address */ }
    }
    return tidy(el.name || el.id) || '?';
  }

  const secret = (el) => el.type === 'password' || /cc-|password|one-time-code/.test(el.autocomplete || '');
  const said = (v) => `"${clip(tidy(v), 200)}"`;

  /// What state it is in: "on", "disabled", the text in it.
  function stateOf(el, kind) {
    const out = [], is = (attr) => el.getAttribute('aria-' + attr);
    if (kind === 'checkbox' || kind === 'radio' || kind === 'switch') out.push((el.checked ?? is('checked') === 'true') ? 'on' : 'off');
    else if (el.localName === 'select') {
      const options = [...el.options], chosen = options.filter((o) => o.selected).map((o) => tidy(o.label));
      out.push(said(chosen.join(', ')) + (options.length <= 12 ? ' of ' + options.map((o) => tidy(o.label)).join(' | ') : ` of ${options.length}`));
    } else if (/field|slider/.test(kind)) {
      if (el.type === 'file') out.push(el.files.length ? `${el.files.length} chosen` : 'empty');
      else {
        const value = el.value ?? (el.isContentEditable ? el.innerText : is('valuenow')) ?? '';
        out.push(secret(el) ? (value ? 'filled' : 'empty') : tidy(value) ? said(value) : 'empty');
      }
    }
    if (is('expanded') != null || el.localName === 'summary') out.push((is('expanded') === 'true' || el.parentElement?.open) ? 'open' : 'closed');
    if (is('selected') === 'true' || is('pressed') === 'true' || is('current') && is('current') !== 'false') out.push('chosen');
    if (el.disabled || is('disabled') === 'true') out.push('disabled');
    return out.length ? ', ' + out.join(', ') : '';
  }

  /// Walks through the page. `numbered`: with the numbers; without, the links are only text.
  function write(root, numbered) {
    let nodes = 0, length = 0, full = false;
    const controls = [];

    const children = (node, out, at) => {
      const kids = node.localName === 'slot' && node.assignedNodes().length ? node.assignedNodes() : (node.shadowRoot || node).childNodes;
      for (const kid of kids) walk(kid, out, at);
    };

    function control(el, kind, css, out, at) {
      const field = /field|slider|list/.test(kind) || el.localName === 'input';
      const inner = [], before = controls.length;
      const n = number(el);
      controls.push([n, kind || 'link', '']);
      if (!field) children(el, inner, { ...at, cursor: css.cursor, inside: true });
      const lines = assemble(inner), nested = controls.length > before + 1;
      let text = field ? '' : nested ? '' : lines[0]?.replace(/^(#+|-) /, '') || '';
      if (text.length < 3) text = (el.localName === 'input' && /submit|button|reset/.test(el.type) ? el.value : '') || nameOf(el) || text;
      const name = clip(text || fallback(el), 120);
      controls[before][2] = name;
      const block = css.display !== 'inline' && css.display !== 'contents' && (nested || lines.length > 1);
      if (block) out.push(BREAK);
      out.push(numbered ? `[${name}](${n}${kind ? ' ' + kind : ''}${stateOf(el, kind)})` : field ? '' : name);
      const rest = nested ? lines : lines.slice(1);
      if (rest.length) out.push(BREAK, ...rest.flatMap((l) => [l, BREAK]));
      else if (block) out.push(BREAK);
    }

    function walk(node, out, at) {
      if (full) return;
      if (++nodes > MOST_NODES || length > MOST_TEXT) { full = true; return; }
      if (node.nodeType === 3) {
        if (at.hidden) return;
        const text = at.pre ? node.data : node.data.replace(/\s+/g, ' ');
        length += text.length;
        if (text) out.push(text.replace(/[\uE000-\uF8FF\u200B-\u200D\uFEFF]/g, ''));
        return;
      }
      if (node.nodeType !== 1) { if (node.nodeType === 11 || node.nodeType === 9) children(node, out, at); return; }
      const el = node, tag = el.localName;
      if (SKIP.has(tag)) return;
      if (tag === 'br') { out.push(at.pre ? '\n' : BREAK); return; }
      const css = style(el);
      if (!shown(el, css)) return;
      const here = { ...at, cursor: css.cursor, hidden: css.visibility !== 'visible' };
      const kind = at.hidden && here.hidden ? null : kindOf(el, css, at.cursor);

      if (tag === 'label' && el.control && numbered) {
        const box = el.control, seen = box.checkVisibility?.() && box.offsetWidth > 1 && box.offsetHeight > 1 && style(box).opacity !== '0';
        const others = [...el.querySelectorAll(CONTROLS)].some((x) => x !== box);
        // The label is said with its field. When that can't be seen, the label stands for it.
        if (!others && seen) { if (el.contains(box)) { out.push(' '); walk(box, out, here); out.push(' '); } return; }
        if (!others && /checkbox|radio/.test(box.type)) {
          const n = number(el), name = clip(tidy(labelText(el)) || nameOf(box) || fallback(box), 120);
          controls.push([n, box.type, name]);
          out.push(' ', `[${name}](${n} ${box.type}${stateOf(box, box.type)})`, ' ');
          return;
        }
      }
      if (kind != null && !(tag === 'input' && el.offsetWidth <= 1 && el.labels?.length)) {
        const flat = css.display === 'inline' || css.display === 'inline-block' || css.display === 'inline-flex';
        out.push(flat ? ' ' : BREAK);
        control(el, kind, css, out, here);
        out.push(flat ? ' ' : BREAK);
        return;
      }
      if (tag === 'img' || tag === 'svg' || el.getAttribute('role') === 'img') {
        const name = nameOf(el);
        if (name) out.push(at.inside ? name : ` (picture: ${clip(name, 100)}) `);
        return;
      }
      if (tag === 'canvas' || tag === 'video' || tag === 'audio' || tag === 'embed' || tag === 'object') {
        out.push(BREAK, `(${tag}${nameOf(el) ? ': ' + nameOf(el) : ''})`, BREAK);
        return;
      }
      if (tag === 'iframe' || tag === 'frame') {
        let doc = null;
        try { doc = el.contentDocument; } catch { /* another site's */ }
        if (doc?.body) { out.push(BREAK); walk(doc.body, out, { ...here, cursor: '' }); out.push(BREAK); }
        else if (el.offsetWidth > 40 && el.offsetHeight > 40) out.push(BREAK, `(a frame with another page: ${clip(el.src, 200)})`, BREAK);
        return;
      }
      if (tag === 'pre') {
        const text = el.innerText.replace(/\s+$/, '');
        length += text.length;
        if (text) out.push(BREAK, { code: text }, BREAK);
        return;
      }
      if (/^h[1-6]$/.test(tag) || el.getAttribute('role') === 'heading') {
        const inner = [];
        children(el, inner, here);
        const text = assemble(inner).join(' ');
        if (text) out.push(BREAK, '#'.repeat(+(tag[1] || el.getAttribute('aria-level') || 2)) + ' ' + text, BREAK);
        return;
      }
      if (tag === 'li') {
        out.push({ start: '  '.repeat(Math.max(0, (at.depth || 1) - 1)) + '- ' });
        children(el, out, here);
        out.push({ start: '' });
        return;
      }
      const row = tag === 'tr' || el.getAttribute('role') === 'row';
      if (row || /flex|grid/.test(css.display) && !css.flexDirection.startsWith('column')) {
        // What stands side by side is one line, if it is short.
        const inner = [];
        for (const kid of (el.shadowRoot || el).childNodes) { walk(kid, inner, here); inner.push(BREAK); }
        const parts = assemble(inner), all = parts.join(row ? ' | ' : '  ');
        const one = parts.length > 1 && (row ? all.length < 400 : all.length < 160 && parts.every((p) => p.length < 60)) && !inner.some((t) => t.code || t.start);
        out.push(BREAK, ...(one ? [all] : inner), BREAK);
        return;
      }
      if (tag === 'ul' || tag === 'ol') here.depth = (at.depth || 0) + 1;
      const part = tag === 'main' || el.getAttribute('role') === 'main' ? 'main' : tag === 'dialog' || el.getAttribute('aria-modal') === 'true' || el.getAttribute('role') === 'alertdialog' ? 'dialog' : '';
      const inline = css.display.startsWith('inline') || css.display === 'contents';
      if (!inline) out.push(BREAK);
      if (part) out.push({ part });
      children(el, out, here);
      if (part) out.push({ part: '' });
      if (!inline) out.push(BREAK);
    }

    const out = [];
    walk(root, out, { cursor: '' });
    return { out, controls, full };
  }

  /// The pieces as lines. `parts` gets the ranges of lines that are the main part or a dialog.
  function assemble(pieces, parts = {}) {
    const lines = [], open = [];
    let now = '', start = '';
    const end = () => {
      const text = now.replace(/[ \t\n]+/g, ' ').trim();
      if (text) { lines.push(start + text); start = ''; }
      now = '';
    };
    for (const p of pieces) {
      if (p === BREAK) end();
      else if (typeof p === 'string') now += p;
      else {
        end();
        if (p.code) lines.push('```', ...p.code.split('\n'), '```');
        else if (p.part) open.push([p.part, lines.length]);
        else if (p.part === '') { const [name, from] = open.pop(); if (lines.length > from) parts[name] = [from, lines.length]; }
        else start = p.start;
      }
    }
    end();
    return lines;
  }

  /// The element with this number, or why there is none.
  function get(n) {
    const el = elements.get(n)?.deref();
    if (!el || !el.isConnected) throw new Error(`there is no element ${n} on the page any more`);
    return el;
  }

  /// From an element's window to the whole page's.
  function offset(el) {
    let x = 0, y = 0;
    for (let w = el.ownerDocument.defaultView; w && w !== window && w.frameElement; w = w.parent) {
      const r = w.frameElement.getBoundingClientRect();
      x += r.left + w.frameElement.clientLeft;
      y += r.top + w.frameElement.clientTop;
    }
    return { x, y };
  }

  const frames = (n) => new Promise((done) => { const step = () => (n-- > 0 ? requestAnimationFrame(step) : done()); step(); setTimeout(done, 300); });

  function scroller() {
    for (let el = document.elementFromPoint(innerWidth / 2, innerHeight / 2); el; el = el.parentElement || el.getRootNode().host) {
      if (el !== document.body && el !== document.documentElement && el.scrollHeight > el.clientHeight + 8 && /auto|scroll/.test(style(el).overflowY)) return el;
    }
    return document.scrollingElement || document.documentElement;
  }

  const where = () => { const el = scroller(); return { top: Math.round(el.scrollTop), view: el.clientHeight, height: el.scrollHeight }; };

  /// Set a value the way the page's own scripts notice it, also those of React.
  function put(el, value) {
    const proto = el.localName === 'select' ? HTMLSelectElement : el.localName === 'textarea' ? HTMLTextAreaElement : HTMLInputElement;
    Object.getOwnPropertyDescriptor(proto.prototype, 'value').set.call(el, value);
    for (const name of ['input', 'change']) el.dispatchEvent(new Event(name, { bubbles: true }));
  }

  return {
    read({ first = 1, numbered = true } = {}) {
      next = Math.max(next, first);
      const type = document.contentType || '';
      const note = type === 'application/pdf' ? 'This is a PDF, which the browser shows but can\'t read out. WebFetch gives its text.' : type.startsWith('image/') ? 'This is a picture.' : '';
      const { out, controls, full } = document.body && !note ? write(document.body, numbered) : { out: [], controls: [], full: false };
      const parts = {};
      const lines = assemble(out, parts);
      return { title: document.title, url: location.href, lines: note ? [note] : lines, controls, next, full, main: parts.main, dialog: parts.dialog, at: where() };
    },
    view() {
      const v = visualViewport;
      return { width: v.width, height: v.height, left: v.pageLeft, top: v.pageTop, ratio: devicePixelRatio };
    },
    /// Where to click the element, after bringing it into view.
    async point({ n }) {
      const el = get(n), off = offset(el);
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      await frames(2);
      const rects = [...el.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
      if (!rects.length) throw new Error(`element ${n} can't be seen now`);
      const r = rects[0], doc = el.ownerDocument;
      const at = (fx, fy) => [r.left + r.width * fx, r.top + r.height * fy];
      let other = null;
      for (const [x, y] of [at(0.5, 0.5), at(0.2, 0.5), at(0.8, 0.5), at(0.5, 0.2), at(0.5, 0.8)]) {
        let hit = doc.elementFromPoint(x, y);
        while (hit?.shadowRoot) { const deeper = hit.shadowRoot.elementFromPoint(x, y); if (!deeper || deeper === hit) break; hit = deeper; }
        if (!hit) continue;
        const inside = (a, b) => { for (let p = b; p; p = p.parentNode || p.host) if (p === a) return true; return false; };
        if (inside(el, hit) || inside(hit, el) || el.labels && [...el.labels].some((l) => inside(l, hit))) {
          return { x: x + off.x, y: y + off.y, left: r.left + off.x, top: r.top + off.y, width: r.width, height: r.height };
        }
        other ||= hit;
      }
      if (!other) throw new Error(`element ${n} is outside the visible part of the page`);
      const what = tidy(other.innerText || nameOf(other)) || other.localName;
      throw new Error(`element ${n} is covered by something else: "${clip(what, 80)}"`);
    },
    /// Put the caret into a field. Says whether text can be typed there.
    async focus({ n, clear }) {
      const el = get(n);
      el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
      if (el.disabled || el.readOnly) throw new Error(`element ${n} can't be changed`);
      el.focus();
      const typed = el.localName === 'textarea' || el.localName === 'input' && !(el.type in INPUTS && !/password|number/.test(el.type));
      if (!typed && !el.isContentEditable) {
        // A list or a button that shows a text field when it has the focus.
        const now = el.getRootNode().activeElement;
        if (now && now !== el && (now.localName === 'input' || now.localName === 'textarea' || now.isContentEditable)) return { typed: true };
        return { typed: false, kind: el.localName === 'select' ? 'select' : el.type || el.localName };
      }
      if (clear) {
        if (el.select) el.select();
        else { const range = document.createRange(); range.selectNodeContents(el); const s = getSelection(); s.removeAllRanges(); s.addRange(range); }
      } else if (el.setSelectionRange && /text|search|url|tel|password|textarea/.test(el.type)) el.setSelectionRange(el.value.length, el.value.length);
      return { typed: true, filled: !!(el.value ?? el.textContent) };
    },
    /// For dates, colors and sliders, which nobody types.
    set({ n, value }) {
      const el = get(n);
      put(el, value);
      if (el.value !== value) throw new Error(`element ${n} doesn't take "${clip(value, 60)}"; now it is "${clip(el.value, 60)}"`);
      return {};
    },
    choose({ n, text }) {
      const el = get(n);
      if (el.localName !== 'select') throw new Error(`element ${n} is not a list of its own kind; click it, then click what opens`);
      const want = tidy(text).toLowerCase(), options = [...el.options].filter((o) => !o.disabled);
      const is = (f) => options.find((o) => f(tidy(o.label).toLowerCase(), o.value.toLowerCase()));
      const option = is((l, v) => l === want || v === want) || is((l) => l.startsWith(want)) || is((l) => l.includes(want));
      if (!option) throw new Error(`element ${n} has no "${clip(text, 60)}". It has: ${clip(options.map((o) => tidy(o.label)).join(' | '), 600)}`);
      el.focus();
      if (el.multiple) { option.selected = true; put(el, el.value); } else put(el, option.value);
      return { chosen: tidy(option.label) };
    },
    async scroll({ n, to }) {
      if (n) get(n).scrollIntoView({ block: 'center', behavior: 'instant' });
      else {
        const el = scroller(), step = el.clientHeight * 0.85;
        const top = { top: 0, bottom: el.scrollHeight, up: el.scrollTop - step, down: el.scrollTop + step }[to] ?? el.scrollTop + step;
        el.scrollTo({ top, behavior: 'instant' });
      }
      await frames(2);
      return where();
    },
    /// Wait until the page has not changed for `still` ms, at most `most`.
    quiet({ still = 250, most = 3000 } = {}) {
      return new Promise((done) => {
        let timer;
        const end = () => { seer.disconnect(); clearTimeout(timer); clearTimeout(limit); done(true); };
        const again = () => { clearTimeout(timer); timer = setTimeout(end, still); };
        const seer = new MutationObserver(again);
        const limit = setTimeout(end, most);
        seer.observe(document, { childList: true, subtree: true, characterData: true, attributes: true });
        again();
      });
    },
    /// Can it be read, although some of it is still on its way?
    ready: () => document.readyState !== 'loading',
    /// Where the links lead, by their number.
    links() {
      const out = {};
      for (const [n, ref] of elements) { const el = ref.deref(); if (el?.isConnected && el.localName === 'a') out[n] = el.href; }
      return out;
    },
    /// Would it ask before the user leaves, because something isn't saved? As in every browser, a
    /// page that nobody has used has nothing to say.
    unsaved() {
      const all = (w) => [w, ...[...w.document.querySelectorAll('iframe')].filter((f) => f.contentDocument).flatMap((f) => all(f.contentWindow))];
      const asks = (w) => {
        const e = w.document.createEvent('BeforeUnloadEvent');
        e.initEvent('beforeunload', false, true);
        w.dispatchEvent(e);
        return e.defaultPrevented || !!e.returnValue;
      };
      return navigator.userActivation.hasBeenActive && all(window).some(asks);
    },
    has({ text }) {
      const want = tidy(text).toLowerCase();
      return tidy(document.body?.innerText).toLowerCase().includes(want);
    },
  };
})();
