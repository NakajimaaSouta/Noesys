// What the workspace says when a session is done, failed or waits for the user: a notice in the
// corner, a sound, and a notification of the system when the page is in the background. It never
// takes the focus, and there is nothing about a session that somebody is looking at.

const wkNotices = new Map(); // key → its element, the oldest first

/// Show a notice: { kind: 'done' | 'error' | 'waiting' | 'info', session, title, text, action: [label, run] }.
/// A session has one at a time. What is done goes away by itself; what needs somebody stays.
function wkTell({ kind, session = null, title, text = '', action = null }) {
  const key = session ? session.chat : 'info';
  wkHush(key);
  const el = h('div', { class: 'wk-notice ' + kind });
  const close = () => { if (wkNotices.get(key) === el) wkHush(key); };
  const mark = session ? wkBadge({ ...session, status: kind === 'info' ? 'idle' : kind }) : h('span', { class: 'wk-notice-i', 'aria-hidden': 'true', html: ICON.info });
  const words = [h('b', {}, title), text ? h('span', {}, text) : null].filter(Boolean);
  el.append(
    ...(action ? [mark, h('div', { class: 'wk-notice-t' }, ...words, h('button', { type: 'button', class: 'link-btn', onclick: () => { close(); action[1](); } }, action[0]))]
      : [h('button', { type: 'button', class: 'wk-notice-go', title: 'Open the session', onclick: () => { close(); wkGoTo(session.chat); } }, mark, h('span', { class: 'wk-notice-t' }, ...words))]),
    h('button', { type: 'button', class: 'icon-btn sm', html: ICON.x, 'aria-label': 'Close the notice', title: 'Close', onclick: close }));
  wkNotices.set(key, el);
  wkNoticeBox().append(el);
  // Not more than fit: what is only done goes first.
  if (wkNotices.size > 3) wkHush(([...wkNotices].find(([, x]) => !x.matches('.error, .waiting')) || [...wkNotices][0])[0]);
  if (kind === 'error' || kind === 'waiting') return;
  // It stays as long as the pointer or the keyboard is on it.
  let timer;
  const wait = (ms) => { clearTimeout(timer); timer = setTimeout(() => (el.matches(':hover, :focus-within') ? wait(1500) : close()), ms); };
  wait(action ? 10000 : 7000);
}

/// Take the notice about a session away.
function wkHush(key) {
  const el = wkNotices.get(key);
  if (!el) return;
  wkNotices.delete(key);
  if (wkCalm.matches || !el.isConnected) { el.remove(); return; }
  el.inert = true;
  el.classList.add('gone');
  setTimeout(() => el.remove(), 160);
}

/// What a notice says of a session's state is no longer so.
function wkOutdated(chat) {
  const el = wkNotices.get(chat);
  if (el && !el.matches('.info')) wkHush(chat);
}

function wkNoticeBox() {
  let box = $('#wk-notices');
  if (!box) document.body.append((box = h('div', { id: 'wk-notices', role: 'status', 'aria-live': 'polite', 'aria-atomic': 'false' })));
  return box;
}

/// Open a session, from anywhere in the app.
function wkGoTo(chat) {
  if (WK.open) wkActivate(chat); else location.hash = `#/w/${WK.id}/${chat}`;
}

// --- who is told what

/// The session on the screen: the one in the active window, or the chat that is open on its own.
const wkShown = () => (WK.open ? wkNow.active : S.view === 'chat' && S.chat ? S.chat.id : null);

/// Whether somebody looks at a session: it is on the screen, and this page has the focus.
const wkWatched = (chat) => wkShown() === chat && !document.hidden && document.hasFocus();

/// The chat that is open on its own was answered. True when the workspace says so itself, because
/// the chat is one of its sessions.
function wkAnswered(chat) {
  if (!wkSession(chat)) return false;
  if (WK.online) return true;
  // Nobody hears here how it ended, so tell the server at least that it was read.
  if (wkWatched(chat)) setTimeout(() => { if (wkSession(chat)) wkApi('sessions/' + chat, 'PATCH', { seen: true }).catch(() => {}); }, 1000);
  return false;
}

/// A reply is over. The server says so once for each.
function wkFinished({ chat, turn, outcome }) {
  const s = wkSession(chat);
  if (!s) return;
  clearTimeout(wkFinished.timer);
  wkFinished.timer = setTimeout(loadChats, 400); // the sidebar sorts by the last message
  if (outcome.kind === 'stopped') return; // the user did that
  const kind = outcome.kind === 'error' ? 'error' : outcome.kind === 'plan' ? 'waiting' : 'done';
  wkAnnounce(s, kind, turn, outcome.kind === 'plan' ? 'The plan is ready.' : wkPlain(outcome.text));
}

function wkAnnounce(s, kind, key, text) {
  const { chat } = s, w = WK.wins.get(chat);
  if (wkWatched(chat)) {
    wkFirst(key); // no other tab makes a noise for what is being read here
    if (kind !== 'waiting') setTimeout(() => wkSeen(chat), 4000); // until then it says that it is done
    return;
  }
  const title = { done: `${s.name} is done`, error: `${s.name} failed`, waiting: `${s.name} waits for you` }[kind];
  if (!(WK.open && !document.hidden && w && w.seen)) wkTell({ kind, session: s, title, text });
  wkFlash(chat);
  // A page where somebody reads the reply says so first.
  setTimeout(async () => {
    if (!(await wkFirst(key))) return;
    wkSound(kind);
    notifyDone(title, text);
  }, 250);
}

/// Let the button of a session light up shortly.
function wkFlash(chat) {
  const it = wkItems.get(chat);
  if (!it) return;
  it.el.classList.remove('flash');
  void it.el.offsetWidth; // so that it starts again
  it.el.classList.add('flash');
  clearTimeout(it.flash);
  it.flash = setTimeout(() => it.el.classList.remove('flash'), 2500); // else it lights up each time the page is shown
}

/// What is on the screen counts as seen once somebody is there.
function wkLooked() {
  const chat = wkShown();
  if (!chat || !wkWatched(chat) || !wkSession(chat)) return;
  wkSeen(chat);
  wkHush(chat);
}

/// Whether this is the first page that hears of something: with several of them open, one
/// makes the sound. What only waits can happen again a moment later; a reply ends once.
async function wkFirst(key) {
  const once = !key.startsWith('wait ');
  const look = () => {
    let heard = [];
    try { heard = JSON.parse(localStorage.getItem('noesys.wk.heard')) || []; } catch { /* nothing yet */ }
    const now = Date.now(), old = heard.find(([k]) => k === key);
    if (old && (once || now - old[1] < 3000)) return false;
    try { localStorage.setItem('noesys.wk.heard', JSON.stringify([...heard.filter(([k]) => k !== key), [key, now]].slice(-60))); } catch { /* no room */ }
    return true;
  };
  return navigator.locks ? navigator.locks.request('noesys.wk.heard', look) : look();
}

// --- the sound: two soft notes, up when it is done, down when it failed, the same twice when it waits

/// Turn the sound off or on, in all tabs.
function wkMute(mute) {
  const saved = saveUi({ session_sound: !mute });
  try { localStorage.setItem('noesys.wk.mute', mute ? 'off' : 'on'); } catch { /* the others ask again when they are loaded */ }
  wkDrawTop();
  if (!mute) wkSound('done');
  return saved;
}

const WK_NOTES = { done: [659.3, 987.8], error: [440, 311.1], waiting: [587.3, 587.3] };
let wkAudio = null;

async function wkSound(kind) {
  const AC = window.AudioContext || window.webkitAudioContext;
  if (S.ui.session_sound === false || !AC || !WK_NOTES[kind]) return;
  try {
    wkAudio = wkAudio || new AC();
    // A browser lets a page be heard once somebody has clicked in it. Until then this is silent.
    if (wkAudio.state !== 'running') await Promise.race([wkAudio.resume(), new Promise((r) => setTimeout(r, 400))]);
    if (wkAudio.state !== 'running') return;
    const t0 = wkAudio.currentTime + .02;
    WK_NOTES[kind].forEach((hz, k) => {
      const t = t0 + k * .15, tone = wkAudio.createOscillator(), loud = wkAudio.createGain();
      tone.type = 'sine';
      tone.frequency.value = hz;
      loud.gain.setValueAtTime(0, t);
      loud.gain.linearRampToValueAtTime(.11, t + .012);
      loud.gain.exponentialRampToValueAtTime(.0004, t + .5);
      tone.connect(loud).connect(wkAudio.destination);
      tone.start(t);
      tone.stop(t + .52);
    });
    // Let the loudspeaker sleep when nothing plays.
    clearTimeout(wkSound.rest);
    wkSound.rest = setTimeout(() => wkAudio.suspend().catch(() => {}), 1500);
  } catch { /* no sound on this computer */ }
}
