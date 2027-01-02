//! The sessions of a project: up to six of its chats that are open side by side.
//!
//! A session is an ordinary chat with a seat here. The seat has its colour, what it is for
//! and how its last reply ended; the name, the model and the rest are the chat's own. They are
//! stored in ~/.noesys/webui/projects/<id>/sessions.json, next to project.json. What they
//! know of each other is on the board of the project, see activity.rs.
//!
//! A page gets everything about all of them through one stream, because a browser opens only
//! six connections to one address.
//!
//! # Locks
//!
//! Whoever needs several takes them in this order:
//!
//! 1. `OPENING`, then `AppState::chats`, then a chat's `agent` (all three across awaits)
//! 2. a chat's `file`
//! 3. `STORE`: held by everything that changes which sessions there are, or whether one of
//!    them is busy, and while sessions.json is read or written. Never across an await.
//! 4. a chat's `live`. Only `connect` holds those of several chats, and STORE lets only one
//!    of it run at a time.
//! 5. `ROOMS`: what is in memory. Never held while a file is read or written.
//! 6. a chat's `meta`, `queue` and `quiet`: nothing else is taken while one of them is held.
//!
//! An event of a reply needs only 4 and 5, so text goes on while a file is written. The
//! channels of the streams have no limit: sending never waits. Neither does the board, which
//! has a thread for its file.

use super::*;
pub use crate::activity::How;
use crate::activity::{self, shown, Before, Board, Doing, Entry, FileState, Other, Sight, Topic, What, Who};
use crate::journal::{self, Kind, Touch};
use crate::tools::ToolCtx;
use anyhow::Context;
use std::collections::{BTreeMap, HashMap};
use std::sync::MutexGuard;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub const LIMIT: usize = 6;

/// The page has the values.
const COLORS: [&str; 8] = ["indigo", "teal", "orange", "pink", "violet", "cyan", "lime", "slate"];

const MAX_LAYOUT: usize = 16 * 1024;

const CLOSED: &str = "Noesys was closed before it was done";

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/projects/:id/sessions", get(list).post(open))
        .route("/api/projects/:id/sessions/:chat", axum::routing::patch(change_one).delete(close))
        .route("/api/projects/:id/sessions-order", axum::routing::put(put_order))
        .route("/api/projects/:id/sessions-layout", axum::routing::put(put_layout))
        .route("/api/projects/:id/sessions-live", get(follow))
        .route("/api/projects/:id/sessions-notes", post(add_note))
        .route("/api/projects/:id/sessions-notes/:n", axum::routing::delete(remove_note))
}

// ---------------------------------------------------------------- what is saved

/// The end of a reply, as `answer` tells it.
pub struct End {
    pub how: How,
    /// The answer, or what went wrong.
    pub text: String,
    /// How many files it changed.
    pub files: usize,
}

impl End {
    /// The task that answered is gone: a panic, which is a bug of ours.
    pub fn unexpected() -> Self {
        End { how: How::Error, text: "The reply ended unexpectedly".into(), files: 0 }
    }

    /// `closing`: Noesys is ending. It stops the replies then, not the user.
    fn outcome(&self, turn: &str, closing: bool) -> Outcome {
        let (kind, text) = match self.how {
            How::Stopped if closing => (How::Error, CLOSED),
            how => (how, self.text.trim()),
        };
        Outcome { turn: turn.into(), kind, at: now_ms(), text: clip_chars(text, 200) }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Outcome {
    turn: String,
    kind: How,
    at: i64,
    text: String,
}

/// A reply that runs, and the Noesys that runs it: without that one nobody ends it.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Running {
    turn: String,
    since: i64,
    program: String,
}

/// What is saved of a session. It is changed only with STORE held.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Kept {
    chat: String,
    #[serde(default)]
    color: String,
    /// What it is for, in the user's words.
    #[serde(default)]
    focus: String,
    #[serde(default)]
    outcome: Option<Outcome>,
    /// Has the user seen the outcome?
    #[serde(default)]
    seen: bool,
    /// The last message it was given, and how many files the reply to it changed.
    #[serde(default)]
    task: String,
    #[serde(default)]
    files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running: Option<Running>,
}

impl Kept {
    fn new(chat: &str, color: String, focus: String) -> Self {
        Kept { chat: chat.into(), color, focus, outcome: None, seen: true, task: String::new(), files: 0, running: None }
    }

    /// The Noesys that ran the reply is gone.
    fn cut_off(&mut self, meta: &ChatMeta) {
        if let Some(r) = self.running.take() {
            // The chat was put back as it was then, see unfinished.rs.
            let at = meta.updated.max(r.since);
            self.outcome = Some(Outcome { turn: r.turn, kind: How::Error, at, text: CLOSED.into() });
            self.seen = false;
        }
    }
}

#[derive(Clone, Default, Serialize)]
struct Saved {
    sessions: Vec<Kept>,
    /// How the page arranges them. Only the page knows what is in it.
    layout: Value,
}

impl Saved {
    fn find(&mut self, chat: &str) -> Option<&mut Kept> {
        self.sessions.iter_mut().find(|k| k.chat == chat)
    }
}

type Store = MutexGuard<'static, ()>;

/// See the locks above.
fn store() -> Store {
    static STORE: Mutex<()> = Mutex::new(());
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

fn path(project: &str) -> PathBuf {
    projects::project_dir(project).join("sessions.json")
}

/// What makes no sense in the file is left out. An error when it can't be read now.
fn read(path: &std::path::Path) -> std::io::Result<Saved> {
    let v: Value = match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(e),
    };
    let sessions = v["sessions"].as_array().into_iter().flatten().filter_map(|s| serde_json::from_value(s.clone()).ok());
    Ok(Saved { sessions: sessions.collect(), layout: v["layout"].clone() })
}

/// The chat's own data. None when it is gone or damaged, an error when it can't be read now.
fn meta_of(chat: &str) -> std::io::Result<Option<ChatMeta>> {
    if let Some(meta) = chat_meta(chat) {
        return Ok(Some(meta));
    }
    match valid_id(chat).then(|| std::fs::read(chat_path(chat))) {
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        Some(Ok(_)) => Ok(chat_meta(chat)), // now it can be
        _ => Ok(None),
    }
}

fn write(_: &Store, project: &str, saved: &Saved) -> anyhow::Result<()> {
    // The folder of a deleted project must not come back with this file in it.
    anyhow::ensure!(projects::load(project).is_some(), "the project is gone");
    let path = path(project);
    keep_damaged(&path)?;
    config::write_file(&path, serde_json::to_vec(saved)?)?;
    let stamp = stamp(&path);
    if let Some(room) = rooms().get_mut(project) {
        room.stamp = stamp;
    }
    Ok(())
}

/// For what has happened already, whether it can be saved or not.
fn write_anyway(store: &Store, project: &str) {
    let Some(saved) = rooms().get(project).map(Room::saved) else { return };
    if let Err(e) = write(store, project, &saved) {
        eprintln!("note: could not save the sessions of a project: {e:#}");
    }
}

/// Have the sessions of a project in memory as they are in the file. Another Noesys may have
/// written it since, or a backup was put back.
fn load(store: &Store, project: &str) -> anyhow::Result<()> {
    let stamp = stamp(&path(project));
    let known = rooms().get(project).is_some_and(|r| r.stamp == stamp);
    if known { Ok(()) } else { load_now(store, project) }
}

/// The same, for a project whose workspace may never have been opened.
fn load_if_any(store: &Store, project: &str) {
    if path(project).try_exists().unwrap_or(true) {
        load(store, project).unwrap_or_else(|e| eprintln!("note: could not read the sessions of a project: {e:#}"));
    }
}

/// A virus scanner or a program that syncs can hold a file for a moment. What can't be read is
/// not gone: then everything stays as it is, here and on the disk, until it can be.
fn load_now(store: &Store, project: &str) -> anyhow::Result<()> {
    let mut pauses = [20, 80, 200].into_iter();
    loop {
        match read_all(store, project, stamp(&path(project))) {
            Err(e) => match pauses.next() {
                Some(ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
                None => return Err(e),
            },
            done => return done,
        }
    }
}

fn read_all(store: &Store, project: &str, stamp: Option<Stamp>) -> anyhow::Result<()> {
    let Saved { sessions, layout } = read(&path(project)).context("sessions.json can't be read")?;
    let gone = |chat: &str| !valid_id(chat) || !chat_path(chat).try_exists().unwrap_or(true);
    let metas = sessions.iter().map(|k| meta_of(&k.chat).with_context(|| format!("the chat {} can't be read", k.chat))).collect::<anyhow::Result<Vec<_>>>()?;
    let board = Board::load(path(project).with_file_name("activity.jsonl"), gone).context("activity.jsonl can't be read")?;
    let root = projects::load(project).and_then(|p| folder(&p.cwd));
    let listed = sessions.len();
    let mut cut_off = Vec::new();
    let runs_here = |chat: &str| rooms().get(project).and_then(|r| r.seat(chat)).is_some_and(|s| s.now.is_some());
    let mut found: Vec<(Kept, ChatMeta)> = Vec::new();
    for (mut kept, meta) in sessions.into_iter().zip(metas) {
        // It was deleted, archived or moved while nobody looked.
        let Some(meta) = meta.filter(|m| belongs(m, project)) else { continue };
        if found.len() == LIMIT || found.iter().any(|(k, _)| k.chat == kept.chat) {
            continue;
        }
        if let Some(program) = kept.running.as_ref().map(|r| r.program.clone()) {
            if !unfinished::runs(&program) {
                kept.cut_off(&meta);
                cut_off.push(who(&kept, &meta));
            } else if unfinished::program() == Some(program) && !runs_here(&kept.chat) {
                kept.running = None; // its end could not be saved
            }
        }
        found.push((kept, meta));
    }
    let left_out = found.len() < listed;
    {
        let mut rooms = rooms();
        let room = rooms.entry(project.to_string()).or_default();
        (room.stamp, room.root) = (stamp, root);
        room.board.becomes(board);
        for who in &cut_off {
            room.board.add(Some(who), What::Finished { outcome: How::Error, text: CLOSED.into() });
        }
        room.set(found, layout);
    }
    // Or it would be back as soon as the chat is taken out of the archive, for example. And
    // that a reply was cut off is told once.
    if left_out || !cut_off.is_empty() {
        write_anyway(store, project);
    }
    Ok(())
}

/// The folder of a project, if it has one.
fn folder(cwd: &str) -> Option<PathBuf> {
    (!cwd.trim().is_empty()).then(|| permissions::folder_path(std::path::Path::new(cwd)))
}

fn who(kept: &Kept, meta: &ChatMeta) -> Who {
    Who { chat: kept.chat.clone(), name: meta.title.clone(), color: kept.color.clone() }
}

/// Is this a chat that can be a session of the project?
fn belongs(meta: &ChatMeta, project: &str) -> bool {
    meta.project.as_deref() == Some(project) && !meta.archived
}

// ---------------------------------------------------------------- what is in memory

/// The sessions of each project that was looked at since the start, by its id.
fn rooms() -> MutexGuard<'static, BTreeMap<String, Room>> {
    static ROOMS: Mutex<BTreeMap<String, Room>> = Mutex::new(BTreeMap::new());
    ROOMS.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Room {
    seats: Vec<Seat>,
    layout: Value,
    /// The time and size of the file as it was last read or written here.
    stamp: Option<Stamp>,
    streams: Vec<Stream>,
    /// The sessions in the order that the pages have.
    shown: Vec<String>,
    board: Board,
    /// The folder of the project, as a real path.
    root: Option<PathBuf>,
    /// The files that sessions changed, as the pages have them.
    files: Vec<FileState>,
}

struct Seat {
    kept: Kept,
    /// The chat's own data, see `changed`.
    meta: ChatMeta,
    now: Option<Now>,
    /// The session as the pages have it.
    sent: Value,
}

/// What keeps a session busy.
struct Now {
    chat: Arc<ChatHandle>,
    /// None when it isn't a reply: the chat is compacted, for example.
    turn: Option<Arc<str>>,
    /// How many events the turn has so far.
    n: usize,
    since: i64,
    doing: String,
    task: String,
    /// The approvals that wait for the user: their ids, and what for.
    asks: Vec<(String, String)>,
    files: std::collections::BTreeSet<PathBuf>,
    /// The entry of the board with these files.
    entry: Option<i64>,
    /// What the reply works with: it knows which files the model has read.
    ctx: std::sync::Weak<ToolCtx>,
}

/// An open page.
struct Stream {
    tx: UnboundedSender<Frame>,
    /// Sessions that were closed in the middle of a reply: the turn, and how much of it the
    /// page has. If one is opened again it goes on there.
    left: HashMap<String, (Arc<str>, usize)>,
}

/// Put into words only when it goes out, outside of the locks.
#[derive(Clone)]
enum Frame {
    Turn { chat: Arc<str>, turn: Arc<str>, n: usize, ev: Arc<Value> },
    Other(Arc<Value>),
}

impl Frame {
    fn text(&self) -> String {
        #[derive(Serialize)]
        struct Turn<'a> {
            r#type: &'a str,
            chat: &'a str,
            turn: &'a str,
            n: usize,
            ev: &'a Value,
        }
        match self {
            Frame::Turn { chat, turn, n, ev } => serde_json::to_string(&Turn { r#type: "turn", chat, turn, n: *n, ev }).unwrap_or_default(),
            Frame::Other(v) => v.to_string(),
        }
    }
}

impl Now {
    /// What the chat is busy with, if it is. `live` is its turn, which the caller holds.
    fn of(chat: &Arc<ChatHandle>, live: Option<&LiveTurn>) -> Option<Now> {
        let (turn, since, doing) = match live {
            Some(l) => (Some(l.id.clone()), l.since, "Thinking"),
            None => {
                let (doing, since) = (*chat.quiet())?;
                (None, since, doing)
            }
        };
        let (doing, task) = (doing.to_string(), String::new());
        let mut now = Now { chat: chat.clone(), turn, n: 0, since, doing, task, asks: Vec::new(), files: Default::default(), entry: None, ctx: Default::default() };
        live.iter().flat_map(|l| &l.events).for_each(|ev| {
            now.take(ev);
        });
        Some(now)
    }

    /// Take in an event of the turn. True when it changes more than `doing`.
    fn take(&mut self, ev: &Value) -> bool {
        self.n += 1;
        let of = |key: &str| ev[key].as_str().unwrap_or("");
        let doing = match of("type") {
            "user" => {
                self.task = task(of("text"));
                self.doing = "Thinking".into();
                return true;
            }
            "permission" => {
                let cwd = self.chat.meta.lock().unwrap().cwd.clone();
                self.asks.push((of("id").into(), wants(of("tool"), of("summary"), &cwd)));
                return true;
            }
            "question" => {
                self.asks.push((of("id").into(), "Has a question".into()));
                return true;
            }
            "permission_resolved" => {
                self.asks.retain(|(id, _)| id != of("id"));
                return true;
            }
            "text" => "Writing",
            "thinking" | "tool_result" | "restart" | "climb" => "Thinking",
            "climb_check" => "Running the tests",
            "tool_call" => of("summary"),
            _ => return false,
        };
        // Compared first: most events are a few more letters of the same text.
        if self.doing != doing {
            self.doing = clip_chars(doing, 200);
        }
        false
    }
}

/// A message as the session's task.
fn task(text: &str) -> String {
    match text.trim() {
        "" => "Image".into(),
        t => clip_chars(t, 200),
    }
}

/// What a tool that needs approval is about to do. `summary` is the call in short, "Bash(ls)".
fn wants(tool: &str, summary: &str, cwd: &str) -> String {
    let of = summary.strip_prefix(tool).and_then(|s| s.strip_prefix('(')?.strip_suffix(')')).unwrap_or("");
    let of = of.split_whitespace().collect::<Vec<_>>().join(" ");
    let inside = (!cwd.is_empty()).then(|| of.strip_prefix(cwd)).flatten().and_then(|p| p.strip_prefix(['/', '\\']));
    let (verb, of) = match tool {
        "Bash" => ("run", of),
        "Write" | "Edit" => ("change", inside.map(str::to_string).unwrap_or(of)),
        "GenerateImage" => ("make the picture", inside.map(str::to_string).unwrap_or(of)),
        "WebFetch" | "BrowserOpen" => ("open", reqwest::Url::parse(&of).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()),
        "WebAudit" => ("test", reqwest::Url::parse(&of).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()),
        "WebSearch" => ("search the web for", of),
        "Read" | "Glob" | "Grep" | "LS" => ("look at", of),
        _ => ("", String::new()),
    };
    if !of.is_empty() {
        let words = format!("Wants to {verb} {of}");
        return if words.chars().count() > 80 { clip_chars(&words, 79) + "…" } else { words };
    }
    let what = match tool {
        "Bash" => "run a command",
        "Write" | "Edit" => "change a file",
        "GenerateImage" => "make a picture",
        "WebFetch" | "BrowserOpen" => "open a web page",
        "BrowserTab" => "see the page you have open",
        "TerminalRead" => "read your terminal",
        "BrowserAct" => "use a web page",
        "WebSearch" => "search the web",
        "PortScan" => "scan the ports of a computer",
        "WebAudit" => "test a website",
        "Read" | "Glob" | "Grep" | "LS" => "look at files outside its folder",
        // mcp__server__tool
        other => return format!("Wants to use {}", clip_chars(other.rsplit("__").next().unwrap_or(other), 60)),
    };
    format!("Wants to {what}")
}

impl Seat {
    fn who(&self) -> Who {
        who(&self.kept, &self.meta)
    }

    fn seen_by_others(&self) -> Other {
        let (k, now) = (&self.kept, self.now.as_ref().filter(|n| n.turn.is_some()));
        let state = match (now.map(|n| n.since).or(k.running.as_ref().map(|r| r.since)), &k.outcome) {
            (Some(since), _) => Doing::Works { since },
            (None, Some(o)) => Doing::Ended { how: o.kind, at: o.at },
            (None, None) => Doing::Rests,
        };
        Other { who: self.who(), focus: k.focus.clone(), task: now.map_or(&k.task, |n| &n.task).clone(), state, doing: now.map_or(String::new(), |n| n.doing.clone()) }
    }

    /// The Session of the API.
    fn view(&self) -> Value {
        let (k, m, now) = (&self.kept, &self.meta, self.now.as_ref());
        let news = k.outcome.as_ref().filter(|_| !k.seen);
        let first_line = |text: &str| clip_chars(text.lines().next().unwrap_or(""), 120);
        let (status, why) = match (now, news) {
            (Some(n), _) if !n.asks.is_empty() => ("waiting", n.asks[0].1.clone()),
            // A marker without `now`: another Noesys that uses the same folder runs it.
            (now, _) if now.is_some() || k.running.is_some() => ("running", String::new()),
            (_, Some(o)) => match o.kind {
                How::Done => ("done", String::new()),
                How::Error => ("error", first_line(&o.text)),
                How::Plan => ("waiting", "The plan is ready".into()),
                How::Stopped => ("idle", String::new()),
            },
            _ => ("idle", String::new()),
        };
        let since = now.map(|n| n.since).or(k.running.as_ref().map(|r| r.since));
        let replying = now.filter(|n| n.turn.is_some());
        json!({
            "chat": k.chat, "name": m.title, "color": k.color, "focus": k.focus,
            "mode": m.mode, "model": m.model, "agent": m.agent, "cwd": m.cwd, "permission_mode": m.permission_mode,
            "status": status, "why": why, "since": since,
            "doing": now.map_or("", |n| &n.doing),
            "task": replying.map_or(&k.task, |n| &n.task),
            "files": replying.map_or(k.files, |n| n.files.len()),
            "outcome": k.outcome, "seen": k.seen,
        })
    }
}

impl Room {
    fn seat(&self, chat: &str) -> Option<&Seat> {
        self.seats.iter().find(|s| s.kept.chat == chat)
    }

    fn saved(&self) -> Saved {
        Saved { sessions: self.seats.iter().map(|s| s.kept.clone()).collect(), layout: self.layout.clone() }
    }

    fn with_meta(&self) -> Vec<(Kept, ChatMeta)> {
        self.seats.iter().map(|s| (s.kept.clone(), s.meta.clone())).collect()
    }

    fn view(&self, p: &projects::Project) -> Value {
        json!({
            "project": {"id": p.id, "name": p.name, "cwd": p.cwd},
            "limit": LIMIT, "sessions": self.seats.iter().map(Seat::view).collect::<Vec<_>>(), "layout": self.layout,
            "activity": self.board.entries(), "files": self.files,
        })
    }

    /// These are the sessions now. Those that were here keep what they are doing.
    fn set(&mut self, sessions: Vec<(Kept, ChatMeta)>, layout: Value) {
        let mut before = std::mem::take(&mut self.seats);
        for (kept, meta) in sessions {
            let old = before.iter().position(|s| s.kept.chat == kept.chat).map(|i| before.swap_remove(i));
            let (now, sent) = old.map_or((None, Value::Null), |s| (s.now, s.sent));
            self.seats.push(Seat { kept, meta, now, sent });
        }
        for seat in before {
            self.board.add(Some(&seat.who()), What::Closed);
            if let Some(Now { turn: Some(turn), n, .. }) = seat.now {
                self.streams.iter_mut().for_each(|s| drop(s.left.insert(seat.kept.chat.clone(), (turn.clone(), n))));
            }
        }
        self.layout = layout;
        self.tell();
    }

    fn send(&mut self, frame: Frame) {
        self.streams.retain(|s| s.tx.send(frame.clone()).is_ok());
    }

    fn send_json(&mut self, frame: Value) {
        self.send(Frame::Other(Arc::new(frame)));
    }

    /// Tell the pages what is different now: all sessions when one was opened or closed or the
    /// order changed, else each one that changed. A new `doing` alone is no news, the page sees
    /// it in the events. Then what is new on the board.
    fn tell(&mut self) {
        let views: Vec<Value> = self.seats.iter().map(Seat::view).collect();
        let order: Vec<String> = self.seats.iter().map(|s| s.kept.chat.clone()).collect();
        let all = order != self.shown;
        let mut news = Vec::new();
        for (seat, view) in self.seats.iter_mut().zip(&views) {
            let mut now = view.clone();
            now["doing"] = Value::Null;
            if now != seat.sent {
                seat.sent = now;
                news.push(json!({"type": "session", "session": view}));
            }
        }
        if all {
            self.shown = order;
            news = vec![json!({"type": "sessions", "sessions": views})];
        }
        news.extend(self.board.news().into_iter().map(|entry| json!({"type": "activity", "entry": entry})));
        let open: Vec<Who> = self.seats.iter().map(Seat::who).collect();
        let running: Vec<i64> = self.seats.iter().filter_map(|s| s.now.as_ref()?.entry).collect();
        let files = self.board.files(&open, &running);
        if files != self.files {
            news.push(json!({"type": "files", "files": files}));
            self.files = files;
        }
        news.into_iter().for_each(|frame| self.send_json(frame));
    }
}

impl Stream {
    /// Send the events so far of a running turn that this page doesn't have yet.
    fn catch_up(&mut self, live: &LiveTurn) {
        let from = match self.left.remove(&*live.chat) {
            Some((turn, n)) if turn == live.id => n,
            _ => 0,
        };
        for (n, ev) in live.events.iter().enumerate().skip(from) {
            let _ = self.tx.send(Frame::Turn { chat: live.chat.clone(), turn: live.id.clone(), n, ev: ev.clone() });
        }
    }
}

fn seat_of<'a>(rooms: &'a mut BTreeMap<String, Room>, chat: &str) -> Option<(&'a mut Room, usize)> {
    rooms.values_mut().find_map(|r| r.seats.iter().position(|s| s.kept.chat == chat).map(|i| (r, i)))
}

// ---------------------------------------------------------------- what happens in the chats

/// An event of a chat's running reply. Its `live` is held, so events come one after the other.
pub fn event(live: &LiveTurn, n: usize, ev: &Arc<Value>) {
    let mut rooms = rooms();
    let Some((room, i)) = seat_of(&mut rooms, &live.chat) else { return };
    room.send(Frame::Turn { chat: live.chat.clone(), turn: live.id.clone(), n, ev: ev.clone() });
    let seat = &mut room.seats[i];
    let Some(now) = &mut seat.now else { return };
    if now.take(ev) {
        if ev["type"] == "user" {
            let task = now.task.clone();
            room.board.add(Some(&seat.who()), What::Started { task });
        }
        room.tell();
    }
}

/// A session has changed these files with its reply, or the user took a change of it back.
pub fn files_changed(chat: &str, files: &[(PathBuf, Kind)]) {
    // A tool doesn't write over what it hasn't seen (see `writes`), but a command may.
    let ctx = seat_of(&mut rooms(), chat).and_then(|(room, i)| room.seats[i].now.as_ref()?.ctx.upgrade());
    let unseen = |path: &std::path::Path| match &ctx {
        Some(ctx) => journal::by_others_at(ctx, path).into_iter().filter(|t| t.unseen).map(|t| t.chat).collect(),
        None => Vec::new(),
    };
    let unseen: Vec<Vec<String>> = files.iter().map(|(path, _)| unseen(path)).collect();
    let mut rooms = rooms();
    let Some((room, i)) = seat_of(&mut rooms, chat) else { return };
    let is_here = |c: &String| room.seat(c).is_some();
    let changes: Vec<_> =
        files.iter().zip(&unseen).map(|((path, kind), by)| (shown(room.root.as_deref(), path), *kind, by.iter().any(is_here))).collect();
    let seat = &mut room.seats[i];
    let who = seat.who();
    match seat.now.as_mut().filter(|now| now.turn.is_some()) {
        Some(now) => {
            now.files.extend(files.iter().map(|(path, _)| path.clone()));
            now.entry = Some(room.board.changed(&who, now.entry, &changes));
        }
        None => drop(room.board.changed(&who, None, &changes)),
    }
    room.tell();
}

pub fn is_session(chat: &str) -> bool {
    seat_of(&mut rooms(), chat).is_some()
}

/// What this session can know of the others. None when it is none, or when nothing came after
/// the number `after`; else only what did.
pub fn sight(chat: &str, after: Option<i64>) -> Option<Sight> {
    let rooms = rooms();
    let (project, room, me) = rooms.iter().find_map(|(id, room)| Some((id.clone(), room, room.seat(chat)?)))?;
    let last = room.board.last();
    if after.is_some_and(|n| n >= last) {
        return None;
    }
    let new = |e: &&Entry| match (&e.what, after) {
        (_, None) => true,
        (What::Files { files, .. }, Some(n)) => files.iter().any(|f| f.at > n),
        (what, Some(n)) => matches!(what, What::Note { .. } | What::Conflict { .. }) && e.id > n,
    };
    let entries = room.board.entries().iter().filter(new).cloned().collect();
    let others = room.seats.iter().filter(|s| s.kept.chat != chat).map(Seat::seen_by_others).collect();
    Some(Sight { project, me: me.who(), focus: me.kept.focus.clone(), root: room.root.clone(), others, entries, last })
}

/// The session was told this about the others.
pub fn was_told(chat: &str, text: &str) {
    let mut rooms = rooms();
    let Some((room, i)) = seat_of(&mut rooms, chat) else { return };
    let who = room.seats[i].who();
    room.board.told(&who, text);
    room.tell();
}

/// A note of a session for the others, or one of them. False when it is no session.
pub fn leaves_note(chat: &str, topic: Topic, text: &str, to: Option<Who>) -> bool {
    let mut rooms = rooms();
    let Some((room, i)) = seat_of(&mut rooms, chat) else { return false };
    let who = room.seats[i].who();
    room.board.add(Some(&who), note(topic, text, to));
    room.tell();
    true
}

/// What a chat answered last, as it was saved. Nothing that it wrote on the way there.
pub fn last_answer(chat: &str) -> Option<String> {
    let file = read_chat(chat)?;
    let answers = file.messages.iter().rev().filter(|m| m.role == Role::Assistant && m.tool_uses().is_empty());
    answers.map(Message::text).find(|t| !t.trim().is_empty() && t != crate::agent::COMPACTED)
}

/// The reply that a session begins works with this.
pub fn works_with(chat: &ChatHandle, ctx: &Arc<ToolCtx>) {
    if let Some((room, i)) = seat_of(&mut rooms(), &chat.id) {
        if let Some(now) = &mut room.seats[i].now {
            now.ctx = Arc::downgrade(ctx);
        }
    }
}

/// A session is about to write `path`, a real path, which `others` have changed, the newest
/// first. Not when it hasn't seen that.
pub fn writes(chat: &str, path: &std::path::Path, others: &[Touch]) -> Before {
    // Chats that are no sessions change files too. Their names are in files.
    let title = |t: &Touch| chat_meta(&t.chat).map_or_else(|| "a chat that was deleted".into(), |m| m.title);
    let unseen = others.iter().find(|t| t.unseen).map(|t| (t, title(t)));
    let mut rooms = rooms();
    let Some((room, i)) = seat_of(&mut rooms, chat) else { return Before::Go };
    let me = room.seats[i].who();
    let path = shown(room.root.as_deref(), path);
    let answer = if let Some((t, title)) = unseen {
        let with = room.seat(&t.chat).map_or(Who { chat: t.chat.clone(), name: title, color: String::new() }, Seat::who);
        let (did, at) = (if t.kind == Kind::Deleted { "deleted" } else { "changed" }, activity::clock(t.at));
        let text = format!("wanted to change {path}, but hadn't read it since {} {did} it at {at}", with.name);
        room.board.conflict(&me, &path, &with, true, text);
        Before::Stop(format!(
            "not written: {} {did} {} at {at}, and you haven't read it since. Read it again before you change it, and keep what was done there.",
            activity::quoted(&with.name, 60), activity::path_name(&path)
        ))
    } else {
        let works_on_it = |s: &&Seat| s.now.as_ref().and_then(|n| n.entry).is_some_and(|entry| room.board.has_file(entry, &path));
        let Some((t, with)) = others.iter().find_map(|t| room.seat(&t.chat).filter(works_on_it).map(|s| (t, s.who()))) else { return Before::Go };
        let at = activity::clock(t.at);
        let text = format!("changes {path} as well, which {} is working on", with.name);
        if !room.board.conflict(&me, &path, &with, false, text) {
            return Before::Go;
        }
        Before::Warn(format!(
            "Another session, {}, is at work and changed {} at {at}. It may change it again: keep to your part of it, and what was done there.",
            activity::quoted(&with.name, 60), activity::path_name(&path)
        ))
    };
    room.tell();
    answer
}

/// The moment when a chat starts to be busy, or stops. Until it is over no session is opened
/// or closed and no page connects, so none of them can miss it.
pub struct Shift {
    store: Store,
    /// The project in which the chat is a session.
    project: Option<String>,
}

pub fn shift(chat: &ChatHandle) -> Shift {
    let store = store();
    let of = chat.meta.lock().unwrap().project.clone();
    let project = of.filter(|p| {
        load_if_any(&store, p); // it may be the first time since the start
        rooms().get(p).is_some_and(|r| r.seat(&chat.id).is_some())
    });
    Shift { store, project }
}

impl Shift {
    /// The chat is busy from now on: with the turn `live`, or with something quiet. The caller
    /// holds its `live`.
    pub fn busy(&self, chat: &Arc<ChatHandle>, live: Option<&LiveTurn>) {
        let program = live.and_then(|_| self.project.as_ref()).and_then(|_| unfinished::program());
        let mut rooms = rooms();
        let Some((room, i)) = seat_of(&mut rooms, &chat.id) else { return };
        let seat = &mut room.seats[i];
        seat.now = Now::of(chat, live);
        if let Some(live) = live {
            let kept = &mut seat.kept;
            (kept.outcome, kept.seen, kept.files) = (None, true, 0);
            kept.running = program.map(|program| Running { turn: live.id.to_string(), since: live.since, program });
        }
        // The first event is the user's message, and tells the pages.
        if live.is_none() {
            room.tell();
        }
    }

    /// Save that the reply runs, with the message that it answers.
    pub fn save(&self, chat: &ChatHandle) {
        let Some(project) = &self.project else { return };
        if let Some((room, i)) = seat_of(&mut rooms(), &chat.id) {
            let seat = &mut room.seats[i];
            if let Some(now) = &seat.now {
                seat.kept.task = now.task.clone();
            }
        }
        write_anyway(&self.store, project);
    }

    /// The reply has ended. This is saved before anybody hears of it (see `idle`).
    pub fn ended(&self, chat: &ChatHandle, turn: &str, end: End) {
        let Some(project) = &self.project else { return };
        let outcome = end.outcome(turn, CLOSING.load(Ordering::SeqCst));
        if let Some((room, i)) = seat_of(&mut rooms(), &chat.id) {
            let seat = &mut room.seats[i];
            let kept = &mut seat.kept;
            kept.seen = outcome.kind == How::Stopped;
            kept.outcome = Some(outcome);
            kept.files = end.files;
            kept.running = None;
            if let Some(now) = &seat.now {
                kept.task = now.task.clone();
            }
        }
        write_anyway(&self.store, project);
    }

    /// The chat is free again. The caller holds its `live`.
    pub fn idle(&self, chat: &ChatHandle) {
        let mut rooms = rooms();
        let Some((room, i)) = seat_of(&mut rooms, &chat.id) else { return };
        let seat = &mut room.seats[i];
        let Some(now) = seat.now.take() else { return };
        let outcome = seat.kept.outcome.clone().filter(|_| now.turn.is_some());
        if let Some(Outcome { kind, text, .. }) = outcome.clone() {
            room.board.add(Some(&seat.who()), What::Finished { outcome: kind, text });
        }
        room.send_json(json!({"type": "idle", "chat": chat.id}));
        room.tell();
        if let (Some(turn), Some(outcome)) = (now.turn, outcome) {
            room.send_json(json!({"type": "finished", "chat": chat.id, "turn": &*turn, "outcome": outcome}));
        }
    }
}

/// Set when Noesys ends: the replies are stopped then, but not by the user.
static CLOSING: AtomicBool = AtomicBool::new(false);

pub fn closing() {
    CLOSING.store(true, Ordering::SeqCst);
}

/// The chat was renamed, archived, moved from the project `was_in`, or got another model.
pub fn changed(chat: &ChatHandle, was_in: Option<&str>) {
    let project = || chat.meta.lock().unwrap().project.clone();
    let Some(project) = was_in.map(str::to_string).or_else(project) else { return };
    let store = store();
    load_if_any(&store, &project);
    let meta = chat.meta.lock().unwrap().clone();
    if !belongs(&meta, &project) {
        return leave(&store, &project, &chat.id);
    }
    if let Some((room, i)) = seat_of(&mut rooms(), &chat.id) {
        room.seats[i].meta = meta;
        room.tell();
    }
}

/// Is the chat a session of its project?
pub fn seated(chat: &str, project: &str) -> bool {
    let store = store();
    load_if_any(&store, project);
    let seated = seat_of(&mut rooms(), chat).is_some();
    seated
}

/// The chat was deleted, which belonged to this project. What the board says of it goes too.
pub fn deleted(chat: &str, project: Option<&str>) {
    let store = store();
    if let Some(project) = project {
        load_if_any(&store, project);
    }
    let known: Vec<String> = rooms().keys().cloned().collect();
    for project in known {
        leave(&store, &project, chat);
        if let Some(room) = rooms().get_mut(&project) {
            room.board.forget(chat);
            room.tell();
        }
    }
}

/// The user gave the chat something to do that isn't a message.
pub fn given(chat: &ChatHandle, what: &str) {
    let shift = shift(chat);
    let Some(project) = &shift.project else { return };
    if let Some((room, i)) = seat_of(&mut rooms(), &chat.id) {
        let seat = &mut room.seats[i];
        seat.kept.task = task(what);
        room.board.add(Some(&seat.who()), What::Started { task: task(what) });
        room.tell();
    }
    write_anyway(&shift.store, project);
}

/// Take a chat out of the workspace, whether that can be saved or not. The chat stays as it is.
fn leave(store: &Store, project: &str, chat: &str) {
    {
        let mut rooms = rooms();
        let Some(room) = rooms.get_mut(project) else { return };
        let mut saved = room.with_meta();
        let before = saved.len();
        saved.retain(|(k, _)| k.chat != chat);
        if saved.len() == before {
            return;
        }
        let layout = room.layout.clone();
        room.set(saved, layout);
    }
    write_anyway(store, project);
}

/// Many chats have changed at once, or the files of whole projects: go by what is on the disk.
pub fn recheck() {
    let store = store();
    let known: Vec<String> = rooms().keys().cloned().collect();
    let here = projects::names().into_iter().map(|(id, _)| id).filter(|id| path(id).exists() && !known.contains(id));
    for project in known.iter().cloned().chain(here) {
        match projects::load(&project) {
            Some(p) if p.archived => gone(&project),
            Some(_) => {}
            None => {
                gone(&project);
                rooms().remove(&project);
                continue;
            }
        }
        if let Err(e) = load_now(&store, &project) {
            eprintln!("note: could not read the sessions of a project: {e:#}");
            // With the next look at it, then.
            if let Some(room) = rooms().get_mut(&project) {
                room.stamp = None;
            }
        }
    }
}

/// The project was archived. Its sessions are back when it leaves the archive.
pub fn archived(project: &str) {
    let _store = store(); // or a page that connects right now would miss it
    gone(project);
}

/// End the streams of a project. Replies that run go on.
fn gone(project: &str) {
    if let Some(room) = rooms().get_mut(project) {
        room.send_json(json!({"type": "gone"}));
        room.streams.clear();
    }
}

/// The project has another folder now.
pub fn moved(project: &str, was: &str, is: &str) {
    let (from, to) = (folder(was), folder(is));
    let store = store();
    load_if_any(&store, project);
    if let Some(room) = rooms().get_mut(project) {
        room.board.moved(from.as_deref(), to.as_deref());
        room.root = to;
        room.tell();
    }
}

/// Delete the folder of a project with `delete`, while nothing is written into it.
pub fn delete_project(project: &str, delete: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    let _store = store();
    activity::still(delete)?;
    gone(project);
    rooms().remove(project);
    Ok(())
}

// ---------------------------------------------------------------- handlers

fn project(id: &str) -> Result<projects::Project, Response> {
    let p = projects::load_or_404(id)?;
    if p.archived {
        return Err(err(StatusCode::CONFLICT, "this project is archived; take it out of the archive to open its sessions"));
    }
    Ok(p)
}

/// The sessions of a project that is there, for whoever needs to look at them or change them.
fn enter(id: &str) -> Result<(Store, projects::Project), Response> {
    let store = store();
    let p = project(id)?;
    load(&store, id).map_err(|e| err(StatusCode::SERVICE_UNAVAILABLE, format!("the sessions can't be opened right now: {e:#}")))?;
    Ok((store, p))
}

/// Change what is saved. The file comes first: what can't be saved isn't shown either.
fn change(store: &Store, project: &str, f: impl FnOnce(&mut Saved)) -> Result<(), Response> {
    let Some((mut saved, metas)) = rooms().get(project).map(|r| (r.saved(), r.with_meta())) else { return Err(not_here()) };
    f(&mut saved);
    write(store, project, &saved).map_err(not_saved)?;
    let meta = |k: &Kept| metas.iter().find(|(old, _)| old.chat == k.chat).map(|(_, m)| m.clone());
    let sessions = saved.sessions.into_iter().filter_map(|k| meta(&k).map(|m| (k, m))).collect();
    if let Some(room) = rooms().get_mut(project) {
        room.set(sessions, saved.layout);
    }
    Ok(())
}

fn not_saved(e: anyhow::Error) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not save the sessions: {e:#}"))
}

fn not_here() -> Response {
    err(StatusCode::NOT_FOUND, "this chat is not open as a session")
}

async fn list(UrlPath(id): UrlPath<String>) -> Response {
    let (_store, p) = tri!(enter(&id));
    let view = rooms().get(&id).map(|r| r.view(&p));
    Json(view).into_response()
}

fn answer_with(project: &str, chat: &str) -> Response {
    let rooms = rooms();
    match rooms.get(project).and_then(|r| r.seat(chat)) {
        Some(seat) => Json(json!({"session": seat.view()})).into_response(),
        None => not_here(),
    }
}

#[derive(Deserialize)]
struct OpenBody {
    title: Option<String>,
    color: Option<String>,
    focus: Option<String>,
    /// Open this chat of the project instead of a new one.
    chat: Option<String>,
    // As for any new chat.
    model: Option<String>,
    agent: Option<String>,
    mode: Option<String>,
    cwd: Option<String>,
    permission_mode: Option<String>,
}

fn checked_color(color: Option<String>) -> Result<Option<String>, Response> {
    match color.filter(|c| !c.is_empty()) {
        Some(c) if !COLORS.contains(&c.as_str()) => Err(err(StatusCode::BAD_REQUEST, format!("color must be one of {}", COLORS.join(", ")))),
        color => Ok(color),
    }
}

fn free_color(used: &[Kept]) -> String {
    COLORS.iter().find(|c| !used.iter().any(|k| k.color == **c)).unwrap_or(&COLORS[0]).to_string()
}

/// A name for a session that was given none.
fn free_name(names: &[String]) -> String {
    if names.is_empty() {
        return "Main".into();
    }
    let free = |n: &String| !names.iter().any(|other| other.eq_ignore_ascii_case(n));
    (2..).map(|n| format!("Session {n}")).find(free).unwrap_or_default()
}

fn full() -> Response {
    err(StatusCode::CONFLICT, format!("This project has its {LIMIT} sessions. Close one to open another: its chat stays in the project."))
}

async fn open(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<OpenBody>) -> Response {
    // One after the other: two at once could both find the last place, and the same name.
    static OPENING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = OPENING.lock().await;
    let names: Vec<String> = {
        let _here = tri!(enter(&id));
        rooms().get(&id).map(|r| r.seats.iter().map(|s| s.meta.title.clone()).collect()).unwrap_or_default()
    };
    let color = tri!(checked_color(b.color));
    let focus = clip_chars(b.focus.as_deref().unwrap_or("").trim(), MAX_FOCUS);
    // The first message would replace this one.
    let title = b.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t != NEW_TITLE);
    if names.len() >= LIMIT {
        return full();
    }
    let chat = match b.chat.filter(|c| !c.is_empty()) {
        Some(chat) => {
            let h = tri!(get_chat(&st, &chat).await);
            tri!(seat(&id, &h, color, focus));
            if title.is_some() {
                tri!(rename(&st, &chat, title).await);
            }
            chat
        }
        None => {
            let like = CreateBody { model: b.model, agent: b.agent, mode: b.mode, cwd: b.cwd, permission_mode: b.permission_mode, project: Some(id.clone()) };
            let h = tri!(new_chat(&st, like, title.unwrap_or_else(|| free_name(&names))).await);
            if let Err(e) = seat(&id, &h, color, focus) {
                remove_chat(&st, &h.id).await;
                return e;
            }
            h.id.clone()
        }
    };
    answer_with(&id, &chat)
}

const MAX_FOCUS: usize = 200;

/// Give a chat its place. Every page gets the events so far of a reply that runs already.
fn seat(id: &str, h: &Arc<ChatHandle>, color: Option<String>, focus: String) -> Result<(), Response> {
    let program = unfinished::program();
    let (store, _) = enter(id)?;
    let meta = h.meta.lock().unwrap().clone();
    if h.is_deleted() {
        return Err(err(StatusCode::NOT_FOUND, "chat not found"));
    }
    if meta.project.as_deref() != Some(id) {
        return Err(err(StatusCode::BAD_REQUEST, "this chat does not belong to the project"));
    }
    if meta.archived {
        return Err(err(StatusCode::CONFLICT, "this chat is archived; take it out of the archive first"));
    }
    let Some(mut saved) = rooms().get(id).map(Room::saved) else { return Err(not_here()) };
    if saved.sessions.iter().any(|k| k.chat == h.id) {
        return Err(err(StatusCode::CONFLICT, "this chat is open as a session already"));
    }
    if saved.sessions.len() >= LIMIT {
        return Err(full());
    }
    let mut kept = Kept::new(&h.id, color.unwrap_or_else(|| free_color(&saved.sessions)), focus);
    // No reply begins or ends before this is done, see `Shift`.
    kept.task = last_message(h);
    kept.running = h.live().as_ref().zip(program).map(|(l, program)| Running { turn: l.id.to_string(), since: l.since, program });
    saved.sessions.push(kept.clone());
    write(&store, id, &saved).map_err(not_saved)?;
    // Its next event waits until every page has the ones before.
    let live = h.live();
    let mut rooms = rooms();
    let Some(room) = rooms.get_mut(id) else { return Err(not_here()) };
    let seat = Seat { kept, meta, now: Now::of(h, live.as_ref()), sent: Value::Null };
    room.board.add(Some(&seat.who()), What::Opened);
    room.seats.push(seat);
    room.tell();
    if let Some(live) = live.as_ref() {
        room.streams.iter_mut().for_each(|s| s.catch_up(live));
    }
    Ok(())
}

/// The last thing the user wrote in a chat, as its task. It never waits for the agent.
fn last_message(h: &ChatHandle) -> String {
    let last = |messages: &[Message]| {
        let said = transcript(messages, Vec::new(), &[]).into_iter().rev();
        said.into_iter().find_map(|i| if let Item::User { text, .. } = i { Some(task(&text)) } else { None })
    };
    let found = match h.agent.try_lock() {
        Ok(agent) => last(&agent.messages),
        Err(_) => read_chat(&h.id).and_then(|f| last(&f.messages)),
    };
    found.unwrap_or_default()
}

/// As the chat's own page does it.
async fn rename(st: &Shared, chat: &str, title: Option<String>) -> Result<(), Response> {
    let r = patch_chat(State(st.clone()), UrlPath(chat.to_string()), Json(PatchBody { title, ..Default::default() })).await;
    if r.status().is_success() { Ok(()) } else { Err(r) }
}

fn is_open(id: &str, chat: &str) -> Result<(), Response> {
    let _here = enter(id)?;
    let open = rooms().get(id).is_some_and(|r| r.seat(chat).is_some());
    if open { Ok(()) } else { Err(not_here()) }
}

#[derive(Deserialize)]
struct ChangeBody {
    title: Option<String>,
    color: Option<String>,
    focus: Option<String>,
    seen: Option<bool>,
}

async fn change_one(State(st): State<Shared>, UrlPath((id, chat)): UrlPath<(String, String)>, Json(b): Json<ChangeBody>) -> Response {
    tri!(is_open(&id, &chat));
    let color = tri!(checked_color(b.color));
    if b.title.is_some() {
        tri!(rename(&st, &chat, b.title).await);
    }
    if color.is_some() || b.focus.is_some() || b.seen.is_some() {
        let (store, _) = tri!(enter(&id));
        tri!(change(&store, &id, |saved| {
            let Some(kept) = saved.find(&chat) else { return };
            if let Some(c) = color {
                kept.color = c;
            }
            if let Some(f) = b.focus {
                kept.focus = clip_chars(f.trim(), MAX_FOCUS);
            }
            if let Some(seen) = b.seen {
                kept.seen = seen;
            }
        }));
    }
    answer_with(&id, &chat)
}

/// Close a session. Its chat stays, and a reply that runs goes on. Only a chat that never
/// got a message goes with it.
async fn close(State(st): State<Shared>, UrlPath((id, chat)): UrlPath<(String, String)>) -> Response {
    tri!(is_open(&id, &chat));
    if let Ok(h) = get_chat(&st, &chat).await {
        // Taken like for a reply, so that none begins in a chat that is about to go.
        if !h.busy.swap(true, Ordering::SeqCst) {
            let _turn = TurnGuard::new(h.clone());
            let waiting = !h.queue().items.is_empty();
            if !waiting && h.agent.lock().await.messages.is_empty() {
                remove_chat(&st, &chat).await;
                return Json(json!({"kept": false})).into_response();
            }
        }
    }
    let (store, _) = tri!(enter(&id));
    tri!(change(&store, &id, |saved| saved.sessions.retain(|k| k.chat != chat)));
    Json(json!({"kept": true})).into_response()
}

#[derive(Deserialize)]
struct OrderBody {
    order: Vec<String>,
}

async fn put_order(UrlPath(id): UrlPath<String>, Json(b): Json<OrderBody>) -> Response {
    let (store, _) = tri!(enter(&id));
    // A session that isn't named was opened a moment ago in another window: it stays at the end.
    let place = |k: &Kept| b.order.iter().position(|c| *c == k.chat).unwrap_or(usize::MAX);
    tri!(change(&store, &id, |saved| saved.sessions.sort_by_key(place)));
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct LayoutBody {
    layout: Value,
}

async fn put_layout(UrlPath(id): UrlPath<String>, Json(b): Json<LayoutBody>) -> Response {
    if b.layout.to_string().len() > MAX_LAYOUT {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "the layout is too large");
    }
    let (store, _) = tri!(enter(&id));
    tri!(change(&store, &id, |saved| saved.layout = b.layout));
    StatusCode::NO_CONTENT.into_response()
}

/// Also what the page takes at once.
const MAX_NOTE: usize = 2000;

#[derive(Deserialize)]
struct NoteBody {
    text: String,
    topic: Option<String>,
    /// Only for this session.
    to: Option<String>,
}

/// A note of the user, for all sessions or one.
async fn add_note(UrlPath(id): UrlPath<String>, Json(b): Json<NoteBody>) -> Response {
    let topic = match b.topic.filter(|t| !t.is_empty()).map(|t| Topic::named(&t)) {
        None => Topic::default(),
        Some(Some(topic)) => topic,
        Some(None) => return err(StatusCode::BAD_REQUEST, "topic must be decision, finding, warning or info"),
    };
    let text = b.text.trim();
    if text.is_empty() {
        return err(StatusCode::BAD_REQUEST, "the note is empty");
    }
    if text.chars().count() > MAX_NOTE {
        return err(StatusCode::PAYLOAD_TOO_LARGE, format!("a note can have {MAX_NOTE} characters"));
    }
    let _here = tri!(enter(&id));
    let mut rooms = rooms();
    let Some(room) = rooms.get_mut(&id) else { return not_here() };
    let to = match b.to.filter(|c| !c.is_empty()) {
        Some(chat) => match room.seat(&chat) {
            Some(seat) => Some(seat.who()),
            None => return not_here(),
        },
        None => None,
    };
    let entry: Entry = room.board.add(None, note(topic, text, to));
    room.tell();
    Json(json!({"entry": entry})).into_response()
}

fn note(topic: Topic, text: &str, to: Option<Who>) -> What {
    let (to, to_name) = to.map(|w| (w.chat, w.name)).unzip();
    What::Note { topic, text: text.into(), to, to_name }
}

async fn remove_note(UrlPath((id, n)): UrlPath<(String, i64)>) -> Response {
    let _here = tri!(enter(&id));
    let mut rooms = rooms();
    let Some(room) = rooms.get_mut(&id) else { return not_here() };
    if !room.board.take_back(n) {
        return err(StatusCode::NOT_FOUND, "this note is not there any more");
    }
    room.tell();
    StatusCode::NO_CONTENT.into_response()
}

/// Everything about all sessions of a project, for one page.
async fn follow(UrlPath(id): UrlPath<String>) -> Response {
    let rx = tri!(connect(&id));
    let stream = UnboundedReceiverStream::new(rx).map(|f| Ok::<_, Infallible>(SseEvent::default().data(f.text())));
    // A comment now and then: a page that is gone is noticed when that can't be sent.
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

fn connect(id: &str) -> Result<UnboundedReceiver<Frame>, Response> {
    let (_store, p) = enter(id)?;
    // No chat starts or stops being busy while STORE is held, so it stays with these.
    let busy: Vec<Arc<ChatHandle>> = rooms().get(id).into_iter().flat_map(|r| &r.seats).filter_map(|s| Some(s.now.as_ref()?.chat.clone())).collect();
    // All at once: what the page is told and the events that follow it fit together.
    let live: Vec<_> = busy.iter().map(|h| h.live()).collect();
    let mut rooms = rooms();
    let Some(room) = rooms.get_mut(id) else { return Err(not_here()) };
    let (tx, rx) = unbounded_channel();
    let mut stream = Stream { tx, left: HashMap::new() };
    let _ = stream.tx.send(Frame::Other(Arc::new(json!({"type": "hello", "view": room.view(&p)}))));
    live.iter().filter_map(|l| l.as_ref()).for_each(|l| stream.catch_up(l));
    // Pages that were closed since the last event.
    room.streams.retain(|s| !s.tx.is_closed());
    room.streams.push(stream);
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::super::tests::state;
    use super::*;

    /// A project of its own. Everything in it goes when the test is over.
    struct Place {
        st: Shared,
        id: String,
    }

    impl Place {
        fn new() -> Place {
            let id = crate::providers::new_id("p");
            let project = json!({"id": id, "name": "A test", "created": 1, "updated": 1});
            config::write_file(&projects::project_dir(&id).join("project.json"), project.to_string()).unwrap();
            Place { st: state(), id }
        }

        async fn ask(&self, body: Value) -> (StatusCode, Value) {
            told(open(State(self.st.clone()), UrlPath(self.id.clone()), Json(serde_json::from_value(body).unwrap())).await).await
        }

        /// A new session with this name.
        async fn session(&self, title: &str) -> Arc<ChatHandle> {
            let (status, v) = self.ask(json!({"title": title})).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            self.chat(v["session"]["chat"].as_str().unwrap()).await
        }

        async fn chat(&self, id: &str) -> Arc<ChatHandle> {
            self.st.chats.lock().await[id].clone()
        }

        fn sessions(&self) -> Vec<Value> {
            let _here = enter(&self.id).unwrap();
            rooms()[&self.id].seats.iter().map(Seat::view).collect()
        }

        fn names(&self) -> Vec<String> {
            self.sessions().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect()
        }

        /// As after a new start.
        fn forget(&self) {
            rooms().remove(&self.id);
        }

        fn file(&self) -> Value {
            serde_json::from_slice(&std::fs::read(path(&self.id)).unwrap()).unwrap()
        }

        /// The user gives the project this folder.
        fn moves(&self, to: &std::path::Path) {
            let file = projects::project_dir(&self.id).join("project.json");
            let mut project: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let was = project["cwd"].as_str().unwrap_or("").to_string();
            project["cwd"] = json!(to);
            std::fs::write(file, project.to_string()).unwrap();
            moved(&self.id, &was, to.to_str().unwrap());
        }

        /// The feed and the files, as a page gets them.
        fn board(&self) -> (Value, Value) {
            let room = &rooms()[&self.id];
            (json!(room.board.entries()), json!(room.files))
        }

        /// What the board has, an entry in a line.
        fn feed(&self) -> Vec<String> {
            let _here = enter(&self.id).unwrap();
            rooms()[&self.id].board.entries().iter().map(|e| in_short(&json!(e))).collect()
        }
    }

    fn in_short(e: &Value) -> String {
        let s = |key: &str| e[key].as_str().unwrap_or("-");
        let rest = match s("kind") {
            "started" => s("task").to_string(),
            "finished" => format!("{}: {}", s("outcome"), s("text")),
            "files" => e["files"].as_array().unwrap().iter().map(|f| format!("{} {}", f["change"].as_str().unwrap(), f["path"].as_str().unwrap())).collect::<Vec<_>>().join(", "),
            "note" => format!("{} to {}: {}", s("topic"), s("to_name"), s("text")),
            _ => String::new(),
        };
        format!("{} {}{} {rest}", s("name"), if e["removed"] == true { "no longer " } else { "" }, s("kind")).trim_end().to_string()
    }

    impl Drop for Place {
        fn drop(&mut self) {
            for m in chat_metas().into_iter().filter(|m| m.project.as_deref() == Some(self.id.as_str())) {
                let _ = std::fs::remove_file(chat_path(&m.id));
            }
            let _ = delete_project(&self.id, || std::fs::remove_dir_all(projects::project_dir(&self.id)));
        }
    }

    async fn told_by(r: impl std::future::Future<Output = Response>) -> (StatusCode, Value) {
        told(r.await).await
    }

    async fn told(r: Response) -> (StatusCode, Value) {
        let status = r.status();
        let body = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    fn end(how: How, text: &str) -> End {
        End { how, text: text.into(), files: 0 }
    }

    /// Answer a message with these events.
    fn reply(h: &Arc<ChatHandle>, text: &str, events: &[Value], end: Option<End>) {
        assert!(!h.busy.swap(true, Ordering::SeqCst));
        let mut guard = TurnGuard::new(h.clone());
        h.begin_turn(text, &[], None, false);
        events.iter().for_each(|e| h.emit(e.clone()));
        guard.end = end;
    }

    fn frames(rx: &mut UnboundedReceiver<Frame>) -> Vec<Value> {
        std::iter::from_fn(|| rx.try_recv().ok()).map(|f| serde_json::from_str(&f.text()).unwrap()).collect()
    }

    fn kinds(frames: &[Value]) -> Vec<&str> {
        frames.iter().map(|f| f["type"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn two_sessions_and_one_file() {
        let p = Place::new();
        let (a, b) = (p.session("A").await, p.session("B").await);
        let file = std::env::temp_dir().join("noesys-two-sessions.rs");
        let touch = |unseen| Touch { chat: a.id.clone(), kind: Kind::Edited, at: 5, unseen };
        let conflicts = || p.feed().iter().filter(|e| e.contains(" conflict")).count();
        assert!(matches!(activity::before_write("c_none", &file, &[touch(true)]), Before::Go), "no session");
        assert!(matches!(activity::before_write(&b.id, &file, &[touch(false)]), Before::Go), "A is done with it");
        for _ in 0..2 {
            let Before::Stop(why) = activity::before_write(&b.id, &file, &[touch(true)]) else { panic!() };
            assert!(why.contains("\"A\" changed") && why.contains("Read it again before you change it"), "{why}");
        }
        assert_eq!(conflicts(), 1, "the same again is no news");
        assert!(matches!(&sight(&a.id, None).unwrap().entries.last().unwrap().what, What::Conflict { with, stopped: true, .. } if *with == a.id));

        a.busy.store(true, Ordering::SeqCst);
        let guard = TurnGuard::new(a.clone());
        a.begin_turn("x", &[], None, false);
        files_changed(&a.id, &[(permissions::real_path(&file), Kind::Edited)]);
        assert!(matches!(activity::before_write(&b.id, &file, &[touch(false)]), Before::Warn(_)));
        assert!(matches!(activity::before_write(&b.id, &file, &[touch(false)]), Before::Go), "once in a reply");
        drop(guard);
        assert_eq!(conflicts(), 2);
        // A chat that is no session any more is one that can get in the way all the same.
        let other = Touch { chat: "c_gone".into(), ..touch(true) };
        assert!(matches!(activity::before_write(&b.id, &file, &[other]), Before::Stop(why) if why.contains("was deleted")));
    }

    #[test]
    fn why_a_session_waits() {
        let cwd = if cfg!(windows) { r"C:\app" } else { "/app" };
        let file = if cfg!(windows) { r"Write(C:\app\a.js)" } else { "Write(/app/a.js)" };
        assert_eq!(wants("Bash", "Bash(npm  test)", cwd), "Wants to run npm test");
        assert_eq!(wants("Write", file, cwd), "Wants to change a.js");
        assert_eq!(wants("WebFetch", "WebFetch(https://user:secret@example.com/a?b)", cwd), "Wants to open example.com");
        assert_eq!(wants("BrowserOpen", "BrowserOpen(http://localhost:3000/cart)", cwd), "Wants to open localhost");
        assert_eq!(wants("BrowserAct", "BrowserAct(click 3)", cwd), "Wants to use a web page");
        assert_eq!(wants("Bash", "", cwd), "Wants to run a command");
        assert_eq!(wants("mcp__x__add", "mcp__x__add(y)", cwd), "Wants to use add");
        let long = wants("Bash", &format!("Bash({})", "ä".repeat(100)), cwd);
        assert!(long.chars().count() == 80 && long.ends_with("ä…"));
    }

    #[tokio::test]
    async fn what_a_session_can_know_of_the_others() {
        let p = Place::new();
        let (a, b) = (p.session("A").await, p.session("B").await);
        assert!(is_session(&a.id) && !is_session("c_none") && sight("c_none", None).is_none());
        reply(&a, "do this", &[json!({"type": "thinking", "text": "secret"}), json!({"type": "text", "text": "secret"})], Some(end(How::Done, "secret")));
        let s = sight(&b.id, None).unwrap();
        assert_eq!((s.me.name.as_str(), s.others.len(), s.others[0].task.as_str()), ("B", 1, "do this"));
        assert!(!s.others[0].line().contains("secret"), "{}", s.others[0].line());
        assert!(sight(&b.id, Some(s.last)).is_none(), "nothing came after that");
        was_told(&b.id, "x");
        was_told(&b.id, "x");
        assert_eq!(p.feed().iter().filter(|e| e.starts_with("B told")).count(), 1);
    }

    #[test]
    fn a_name_and_a_color_that_are_free() {
        let names = |names: &[&str]| free_name(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&[]), "Main");
        assert_eq!(names(&["Main"]), "Session 2");
        assert_eq!(names(&["Main", "session 2", "Research", "Session 4"]), "Session 3");
        assert_eq!(names(&["Session 2"]), "Session 3", "there is one already, so it is not the main one");
        let used = |colors: &[&str]| free_color(&colors.iter().map(|c| Kept::new("c", c.to_string(), String::new())).collect::<Vec<_>>());
        assert_eq!(used(&[]), "indigo");
        assert_eq!(used(&["indigo", "orange"]), "teal");
        assert_eq!(used(&COLORS), "indigo");
        assert!(checked_color(Some("red".into())).is_err());
        assert_eq!(checked_color(Some(String::new())).unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn six_sessions_at_most_also_when_asked_at_once() {
        let p = Arc::new(Place::new());
        let asked: Vec<_> = (0..9).map(|_| tokio::spawn({ let p = p.clone(); async move { p.ask(json!({})).await } })).collect();
        let (mut opened, mut refused) = (Vec::new(), Vec::new());
        for a in asked {
            match a.await.unwrap() {
                (StatusCode::OK, v) => opened.push(v["session"].clone()),
                (status, v) => refused.push((status, v["error"]["message"].as_str().unwrap().to_string())),
            }
        }
        assert_eq!((opened.len(), refused.len()), (6, 3));
        assert!(refused.iter().all(|(s, why)| *s == StatusCode::CONFLICT && why.contains("6 sessions") && why.contains("its chat stays")), "{refused:?}");
        assert_eq!(p.names(), ["Main", "Session 2", "Session 3", "Session 4", "Session 5", "Session 6"]);
        let colors: Vec<_> = p.sessions().iter().map(|s| s["color"].as_str().unwrap().to_string()).collect();
        assert_eq!(colors, COLORS[..6]);
        // Those that were refused left no chats behind.
        assert_eq!(chat_metas().iter().filter(|m| m.project.as_deref() == Some(p.id.as_str())).count(), 6);
        // One place is free again, for a chat of the project that is there already.
        let first = opened.iter().find(|s| s["name"] == "Main").unwrap()["chat"].as_str().unwrap().to_string();
        reply(&p.chat(&first).await, "hi", &[], Some(end(How::Done, "")));
        p.chat(&first).await.agent.lock().await.messages.push(Message::user_text("hi"));
        let (_, v) = told(close(State(p.st.clone()), UrlPath((p.id.clone(), first.clone()))).await).await;
        assert_eq!(v, json!({"kept": true}));
        let (status, v) = p.ask(json!({"chat": first, "title": "Back"})).await;
        assert_eq!((status, &v["session"]["name"], &v["session"]["task"]), (StatusCode::OK, &json!("Back"), &json!("hi")));
        let (status, _) = p.ask(json!({"chat": first})).await;
        assert_eq!(status, StatusCode::CONFLICT, "it is open");
    }

    #[tokio::test]
    async fn what_a_session_shows() {
        let p = Place::new();
        let h = p.session("Research").await;
        let shows = || {
            let s = p.sessions().remove(0);
            ["status", "why", "doing"].map(|k| s[k].as_str().unwrap().to_string())
        };
        assert_eq!(shows(), ["idle", "", ""]);

        h.busy.store(true, Ordering::SeqCst);
        let mut guard = TurnGuard::new(h.clone());
        let turn = h.begin_turn("  look into this  ", &[], None, false);
        assert_eq!(shows(), ["running", "", "Thinking"]);
        for (event, doing) in [
            (json!({"type": "text", "text": "I "}), "Writing"),
            (json!({"type": "tool_call", "summary": "Edit(a.rs)"}), "Edit(a.rs)"),
            (json!({"type": "sub_tool", "summary": "Read(b.rs)"}), "Edit(a.rs)"),
            (json!({"type": "tool_result"}), "Thinking"),
            (json!({"type": "climb_check", "command": "x"}), "Running the tests"),
            (json!({"type": "queue", "items": []}), "Running the tests"),
        ] {
            h.emit(event);
            assert_eq!(shows(), ["running", "", doing]);
        }
        // Two at once: a helper asks as well.
        h.emit(json!({"type": "permission", "id": "1", "tool": "Bash"}));
        h.emit(json!({"type": "permission", "id": "2", "tool": "mcp__tracker__add_issue"}));
        assert_eq!(shows()[..2], ["waiting", "Wants to run a command"]);

        h.emit(json!({"type": "permission_resolved", "id": "1"}));
        assert_eq!(shows()[..2], ["waiting", "Wants to use add_issue"]);
        h.emit(json!({"type": "permission_resolved", "id": "2"}));
        assert_eq!(shows()[..2], ["running", ""]);
        let file = |name: &str| (PathBuf::from(name), Kind::Edited);
        files_changed(&h.id, &[file("a")]);
        files_changed(&h.id, &[file("a"), file("b")]);
        let s = p.sessions().remove(0);
        assert_eq!((&s["task"], &s["files"], &s["outcome"]), (&json!("look into this"), &json!(2), &Value::Null));
        guard.end = Some(End { how: How::Done, text: "x".repeat(500), files: 3 });
        drop(guard);
        let s = p.sessions().remove(0);
        assert_eq!((&s["status"], &s["files"], &s["seen"], &s["outcome"]["turn"]), (&json!("done"), &json!(3), &json!(false), &json!(turn)));
        assert_eq!(s["outcome"]["text"].as_str().unwrap().len(), 200);

        for (how, text, status, why) in [
            (How::Error, "No credit left\n\nAdd some.", "error", "No credit left"),
            (How::Stopped, "Stopped.", "idle", ""),
            (How::Plan, "1. Do it", "waiting", "The plan is ready"),
        ] {
            reply(&h, "again", &[], Some(end(how, text)));
            assert_eq!(shows(), [status, why, ""]);
        }
        // A panic in the task that answers.
        reply(&h, "again", &[], None);
        assert_eq!(shows(), ["error", "The reply ended unexpectedly", ""]);
        // Something that isn't a reply says what it is, and leaves the last outcome alone.
        h.busy.store(true, Ordering::SeqCst);
        let guard = TurnGuard::new(h.clone());
        guard.doing("Compacting the chat");
        assert_eq!(shows(), ["running", "", "Compacting the chat"]);
        drop(guard);
        assert_eq!(shows()[0], "error");
        change(&store(), &p.id, |s| s.sessions[0].seen = true).unwrap();
        assert_eq!(shows(), ["idle", "", ""]);
        assert_eq!(p.sessions()[0]["outcome"]["kind"], "error", "what happened can still be looked up");
    }

    #[tokio::test]
    async fn what_a_new_start_finds() {
        let p = Place::new();
        let mut chats = Vec::new();
        for name in ["Done", "Seen", "Plan", "Cut off", "Elsewhere", "Not saved"] {
            chats.push(p.session(name).await);
        }
        reply(&chats[0], "hi", &[], Some(end(How::Done, "Hello.")));
        reply(&chats[1], "hi", &[], Some(end(How::Done, "Hello.")));
        reply(&chats[2], "hi", &[], Some(end(How::Plan, "1. Do it")));
        {
            let store = store();
            change(&store, &p.id, |s| {
                s.sessions[1].seen = true;
                (s.sessions[0].color, s.sessions[0].focus) = ("lime".into(), "the page".into());
                s.sessions.swap(0, 2);
                s.layout = json!({"columns": [1, {"any": "thing"}]});
            })
            .unwrap();
        }
        // Three that are running, as the file says: by a Noesys that is gone, by another one
        // that is there, and by this one, which knows better.
        let running = config::home_dir().join("running");
        std::fs::create_dir_all(&running).unwrap();
        let other = crate::providers::new_id("r");
        let lock = std::fs::File::create(running.join(&other).with_extension("lock")).unwrap();
        lock.try_lock().unwrap();
        let mut file = p.file();
        for (i, program) in [(3, "r_gone".to_string()), (4, other.clone()), (5, unfinished::program().unwrap())] {
            file["sessions"][i]["running"] = json!({"turn": "t_1", "since": 7, "program": program});
        }
        std::fs::write(path(&p.id), file.to_string()).unwrap();
        p.forget();

        let all = p.sessions();
        let shown = |k: &str| all.iter().map(|s| s[k].as_str().unwrap_or("-")).collect::<Vec<_>>();
        assert_eq!(shown("name"), ["Plan", "Seen", "Done", "Cut off", "Elsewhere", "Not saved"]);
        assert_eq!(shown("status"), ["waiting", "idle", "done", "error", "running", "idle"]);
        assert_eq!(all[3]["why"], CLOSED);
        assert_eq!((&all[3]["outcome"]["turn"], &all[3]["seen"]), (&json!("t_1"), &json!(false)));
        assert_eq!(all[4]["since"], 7);
        assert_eq!((&all[2]["color"], &all[2]["focus"], &all[2]["task"]), (&json!("lime"), &json!("the page"), &json!("hi")));
        assert_eq!(rooms()[&p.id].layout, json!({"columns": [1, {"any": "thing"}]}));
        // The other Noesys is gone too, and wrote nothing more.
        drop(lock);
        std::fs::remove_file(running.join(&other).with_extension("lock")).unwrap();
        p.forget();
        assert_eq!(p.sessions()[4]["why"], CLOSED);
        // The feed has each of these once, however often the file is read.
        p.forget();
        let cut_off = p.feed().into_iter().filter(|e| e.contains(CLOSED)).collect::<Vec<_>>();
        assert_eq!(cut_off, ["Cut off", "Elsewhere"].map(|name| format!("{name} finished error: {CLOSED}")));
        // Once the user has seen it, it stays that way.
        change(&store(), &p.id, |s| s.sessions[4].seen = true).unwrap();
        p.forget();
        assert_eq!(p.sessions()[4]["status"], "idle");
    }

    #[tokio::test]
    async fn the_feed_has_what_the_sessions_do() {
        let p = Place::new();
        let folder = std::env::temp_dir().join(&p.id);
        std::fs::create_dir_all(&folder).unwrap();
        p.moves(&folder);
        let (a, b) = (p.session("A").await, p.session("B").await);
        let mut page = connect(&p.id).unwrap();
        frames(&mut page);
        let file = |name: &str, kind: Kind| (permissions::real_path(&folder).join(name), kind);

        a.busy.store(true, Ordering::SeqCst);
        let mut guard = TurnGuard::new(a.clone());
        a.begin_turn("make the page", &[], None, false);
        a.emit(json!({"type": "text", "text": "secret"}));
        files_changed(&a.id, &[file("page.html", Kind::Created)]);
        files_changed(&a.id, &[file("page.html", Kind::Edited), file("app.css", Kind::Edited)]);
        files_changed(&b.id, &[file("app.css", Kind::Edited)]); // b's user took something back
        // A message that was sent meanwhile: a turn of its own, in the same reply.
        a.begin_turn("and a button", &[], None, true);
        files_changed(&a.id, &[file("page.html", Kind::Edited)]);
        guard.end = Some(end(How::Done, "The page is ready."));
        drop(guard);
        given(&b, "Generate an image: a cat");
        change(&store(), &p.id, |s| drop(s.sessions.remove(1))).unwrap();
        files_changed(&b.id, &[file("late", Kind::Edited)]);

        let feed = [
            "A opened",
            "B opened",
            "A started make the page",
            "A files created page.html, edited app.css",
            "B files edited app.css",
            "A started and a button",
            "A files edited page.html",
            "A finished done: The page is ready.",
            "B started Generate an image: a cat",
            "B closed",
        ];
        assert_eq!(p.feed(), feed);
        // The page got the same, the entry that grew twice, and the files each time.
        let got = frames(&mut page);
        let entries: Vec<String> = got.iter().filter(|f| f["type"] == "activity").map(|f| in_short(&f["entry"])).collect();
        assert_eq!(entries[..3], ["A started make the page", "A files created page.html", feed[3]]);
        assert_eq!(entries[3..], feed[4..]);
        let files: Vec<&Value> = got.iter().filter(|f| f["type"] == "files").map(|f| &f["files"]).collect();
        assert_eq!(files.len(), 4, "{files:#?}");
        let clash = |i: usize, path: &str| files[i].as_array().unwrap().iter().find(|f| f["path"] == path).unwrap()["clash"].clone();
        assert_eq!([clash(1, "app.css"), clash(2, "app.css")], [false, false], "b was not running");
        // After a restart it is all there, and a page that comes now gets it at once.
        let (was, _) = p.board();
        p.forget();
        let mut late = connect(&p.id).unwrap();
        let view = frames(&mut late).remove(0)["view"].clone();
        assert_eq!(view["activity"], was);
        assert_eq!(&view["files"], files[3]);
        assert!(!view.to_string().contains("secret"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn two_that_work_on_a_file_at_the_same_time_are_marked() {
        let p = Place::new();
        let (a, b) = (p.session("A").await, p.session("B").await);
        let mut page = connect(&p.id).unwrap();
        let begin = |h: &Arc<ChatHandle>| {
            h.busy.store(true, Ordering::SeqCst);
            h.begin_turn("hi", &[], None, false);
            TurnGuard::new(h.clone())
        };
        let mut marked = || frames(&mut page).iter().filter(|f| f["type"] == "files").map(|f| f["files"][0]["clash"].clone()).collect::<Vec<_>>();
        let file = [(PathBuf::from("x"), Kind::Edited)];
        let (one, two) = (begin(&a), begin(&b));
        files_changed(&a.id, &file);
        assert_eq!(marked(), [false]);
        files_changed(&b.id, &file);
        assert_eq!(marked(), [true]);
        drop(one);
        assert_eq!(marked(), [false], "a is ready, so its work is all there to be seen");
        drop(two);
        let three = begin(&a);
        files_changed(&a.id, &file);
        assert_eq!(marked(), [false], "b changed it in another reply");
        drop(three);
    }

    #[tokio::test]
    async fn a_picture_that_takes_the_place_of_another_one_is_marked() {
        let p = Place::new();
        let (a, b) = (p.session("A").await, p.session("B").await);
        let (mut ctx, dir) = crate::tools::test_ctx("picture-clash");
        ctx.chat = a.id.clone();
        let ctx = Arc::new(ctx);
        a.busy.store(true, Ordering::SeqCst);
        let guard = TurnGuard::new(a.clone());
        a.begin_turn("a logo", &[], None, false);
        works_with(&a, &ctx);
        let file = dir.join("logo.png");
        // Each of another length: they are written within one tick of the clock.
        let png = |n: u32| [crate::images::tests::png(n, n), vec![0; n as usize]].concat();
        let clash = || p.board().1[0]["clash"].clone();
        assert!(!crate::tools::put_picture(&ctx, &file, &png(1)).unwrap());
        assert!(!crate::tools::put_picture(&ctx, &file, &png(2)).unwrap(), "its own");
        assert_eq!(clash(), json!(false));
        // B saves its own while the next one is being made.
        std::fs::write(&file, png(3)).unwrap();
        journal::wrote(&b.id, &journal::hold(&file), Some(2), Some(3));
        assert!(crate::tools::put_picture(&ctx, &file, &png(4)).unwrap());
        assert_eq!(clash(), json!(true));
        assert!(!crate::tools::put_picture(&ctx, &file, &png(5)).unwrap(), "said once");
        drop(guard);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn notes_of_the_user() {
        let p = Place::new();
        let (a, b) = (p.session("A").await, p.session("B").await);
        let mut page = connect(&p.id).unwrap();
        frames(&mut page);
        let tell = |body: Value| told_by(add_note(UrlPath(p.id.clone()), Json(serde_json::from_value(body).unwrap())));
        for (body, status) in [
            (json!({"text": "  "}), 400),
            (json!({"text": "x", "topic": "gossip"}), 400),
            (json!({"text": "x".repeat(MAX_NOTE + 1)}), 413),
            (json!({"text": "x", "to": "c_nobody"}), 404),
        ] {
            assert_eq!(tell(body).await.0.as_u16(), status);
        }
        let (_, all) = tell(json!({"text": " We use tabs.\nEverywhere. ", "topic": "decision", "to": ""})).await;
        let (_, one) = tell(json!({"text": "Hurry", "to": b.id})).await;
        assert_eq!((&all["entry"]["chat"], &all["entry"]["to"], &one["entry"]["to"]), (&Value::Null, &Value::Null, &json!(b.id)));
        let notes = ["You note decision to -: We use tabs.\nEverywhere.", "You note info to B: Hurry"];
        assert_eq!(p.feed()[2..], notes);
        assert_eq!(frames(&mut page).iter().map(|f| in_short(&f["entry"])).collect::<Vec<_>>(), notes);
        // Taken back, once.
        let n = one["entry"]["id"].as_i64().unwrap();
        for status in [204, 404] {
            assert_eq!(remove_note(UrlPath((p.id.clone(), n))).await.status().as_u16(), status);
        }
        assert_eq!(p.feed()[2..], notes[..1]);
        assert_eq!(frames(&mut page).iter().map(|f| in_short(&f["entry"])).collect::<Vec<_>>(), ["You no longer note info to B:"]);
        drop(a);
    }

    #[tokio::test]
    async fn the_feed_follows_when_a_chat_or_the_folder_changes() {
        let p = Place::new();
        let (a, b, unused) = (p.session("A").await, p.session("B").await, p.session("Unused").await);
        reply(&a, "the secret plan", &[], Some(end(How::Done, "a secret answer")));
        let (home, app) = (std::env::temp_dir().join("noesys-home"), std::env::temp_dir().join("noesys-home").join("app"));
        files_changed(&b.id, &[(permissions::real_path(&app).join("x.rs"), Kind::Edited)]);
        assert!(p.feed().last().unwrap().ends_with("/noesys-home/app/x.rs"));
        p.moves(&home);
        assert_eq!(p.feed().last().unwrap(), "B files edited app/x.rs");
        // While nobody has looked at the project since the start.
        p.forget();
        p.moves(&app);
        assert_eq!(p.feed().last().unwrap(), "B files edited x.rs");
        assert_eq!(rooms()[&p.id].files.len(), 1);

        remove_chat(&p.st, &unused.id).await;
        // This one was closed before it is deleted, and the project isn't open.
        change(&store(), &p.id, |s| s.sessions.retain(|k| k.chat != a.id)).unwrap();
        p.forget();
        remove_chat(&p.st, &a.id).await;
        assert_eq!(p.feed(), ["B opened", "B files edited x.rs", "A closed"]);
        activity::flush();
        let file = std::fs::read_to_string(path(&p.id).with_file_name("activity.jsonl")).unwrap();
        assert!(!file.contains("secret") && !file.contains(&unused.id));
    }

    #[tokio::test]
    async fn a_reply_that_quitting_stopped_is_not_done() {
        let how = |how: How, closing: bool| end(how, "Stopped.").outcome("t", closing);
        assert_eq!(how(How::Stopped, false).kind, How::Stopped);
        assert_eq!((how(How::Stopped, true).kind, how(How::Stopped, true).text.as_str()), (How::Error, CLOSED));
        assert_eq!(how(How::Done, true).kind, How::Done, "it was faster");
    }

    #[tokio::test]
    async fn a_chat_that_leaves_the_project_is_no_session_any_more() {
        let p = Place::new();
        let mut page = None;
        for (i, name) in ["Deleted", "Archived", "Moved", "Off the disk", "Stays"].iter().enumerate() {
            let h = p.session(name).await;
            page.get_or_insert_with(|| connect(&p.id).unwrap());
            let like = |body: Value| Json(serde_json::from_value::<PatchBody>(body).unwrap());
            let (st, id) = (State(p.st.clone()), UrlPath(h.id.clone()));
            match i {
                0 => drop(delete_chat(st, id).await),
                1 => drop(patch_chat(st, id, like(json!({"archived": true}))).await),
                2 => drop(patch_chat(st, id, like(json!({"project": ""}))).await),
                3 => {
                    std::fs::remove_file(chat_path(&h.id)).unwrap();
                    recheck();
                }
                _ => drop(patch_chat(st, id, like(json!({"title": "Renamed"}))).await),
            }
        }
        assert_eq!(p.names(), ["Renamed"]);
        let got = frames(page.as_mut().unwrap());
        assert_eq!(got.last().unwrap()["session"]["name"], "Renamed");
        assert_eq!(kinds(&got).iter().filter(|k| **k == "sessions").count(), 8, "one for each that came and went");
        // It is gone from the file too: out of the archive again, it is an ordinary chat.
        assert_eq!(p.file()["sessions"].as_array().unwrap().len(), 1);
        p.forget();
        assert_eq!(p.names(), ["Renamed"]);
        // Archived while nobody had looked at the workspace since the start.
        let last = p.sessions()[0]["chat"].as_str().unwrap().to_string();
        p.forget();
        let r = patch_chat(State(p.st.clone()), UrlPath(last), Json(PatchBody { archived: Some(true), ..Default::default() })).await;
        assert!(r.status().is_success());
        assert_eq!(p.file()["sessions"], json!([]));
    }

    #[tokio::test]
    async fn a_deleted_project_does_not_come_back() {
        let p = Place::new();
        let h = p.session("A").await;
        let mut page = connect(&p.id).unwrap();
        h.busy.store(true, Ordering::SeqCst);
        let guard = TurnGuard::new(h.clone());
        h.begin_turn("hi", &[], None, false);
        delete_project(&p.id, || std::fs::remove_dir_all(projects::project_dir(&p.id))).unwrap();
        drop(guard);
        assert!(!projects::project_dir(&p.id).exists());
        assert_eq!(*kinds(&frames(&mut page)).last().unwrap(), "gone");
        assert!(page.is_closed() || page.try_recv().is_err());
        assert_eq!(connect(&p.id).err().unwrap().status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_kept() {
        let p = Place::new();
        p.session("A").await;
        // One session that nobody can read costs only itself.
        let mut file = p.file();
        file["sessions"].as_array_mut().unwrap().insert(0, json!({"chat": 5}));
        std::fs::write(path(&p.id), file.to_string()).unwrap();
        assert_eq!(p.names(), ["A"]);
        std::fs::write(path(&p.id), "{\"sessions\": [").unwrap();
        assert_eq!(p.names(), [""; 0]);
        p.session("B").await;
        assert_eq!(p.names(), ["B"]);
        let copy = path(&p.id).with_extension("json.damaged");
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "{\"sessions\": [");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_for_a_moment_costs_no_session() {
        let p = Place::new();
        let a = p.session("A").await;
        p.session("B").await;
        // A folder in its place can't be read as a file, on any system.
        for file in [chat_path(&a.id), path(&p.id), path(&p.id).with_file_name("activity.jsonl")] {
            activity::flush();
            let aside = file.with_extension("aside");
            std::fs::rename(&file, &aside).unwrap();
            std::fs::create_dir(&file).unwrap();
            p.forget();
            METAS.lock().unwrap().remove(&file);
            let (status, v) = told_by(list(UrlPath(p.id.clone()))).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
            std::fs::remove_dir(&file).unwrap();
            std::fs::rename(&aside, &file).unwrap();
            assert_eq!(p.names(), ["A", "B"], "{}", file.display());
            assert!(p.feed().contains(&"A opened".to_string()));
        }
    }

    #[tokio::test]
    async fn a_page_goes_on_where_it_was_when_a_session_is_opened_again() {
        let p = Place::new();
        let h = p.session("A").await;
        let mut old = connect(&p.id).unwrap();
        h.busy.store(true, Ordering::SeqCst);
        let guard = TurnGuard::new(h.clone());
        let turn = h.begin_turn("one", &[], None, false);
        h.emit(json!({"type": "text", "text": "a"}));
        let shut = || change(&store(), &p.id, |s| s.sessions.clear()).unwrap();
        shut();
        let mut new = connect(&p.id).unwrap();
        h.emit(json!({"type": "text", "text": "b"}));
        seat(&p.id, &h, None, String::new()).unwrap();
        h.emit(json!({"type": "text", "text": "c"}));
        let ns = |f: &[Value]| f.iter().filter(|f| f["type"] == "turn" && f["turn"] == turn.as_str()).map(|f| f["n"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ns(&frames(&mut old)), [0, 1, 2, 3]);
        assert_eq!(ns(&frames(&mut new)), [0, 1, 2, 3], "it never had the beginning");
        // Closed again, and the next message is answered already: all of that turn is new.
        shut();
        let turn = h.begin_turn("two", &[], None, true);
        seat(&p.id, &h, None, String::new()).unwrap();
        let ns = |f: &[Value]| f.iter().filter(|f| f["type"] == "turn" && f["turn"] == turn.as_str()).map(|f| f["n"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ns(&frames(&mut old)), [0]);
        assert_eq!(p.sessions()[0]["task"], "two");
        drop(guard);
        assert_eq!(p.sessions()[0]["status"], "error");
    }

    #[tokio::test]
    async fn a_closed_page_is_forgotten() {
        let p = Place::new();
        let h = p.session("A").await;
        let pages: Vec<_> = (0..20).map(|_| connect(&p.id).unwrap()).collect();
        let streams = || rooms()[&p.id].streams.len();
        assert_eq!(streams(), 20);
        let mut stays = pages.into_iter().next();
        reply(&h, "hi", &[], Some(end(How::Done, "Hello.")));
        assert_eq!(streams(), 1, "the next event finds that nobody listens");
        assert_eq!(kinds(&frames(stays.as_mut().unwrap())), ["hello", "turn", "session", "activity", "idle", "session", "activity", "finished"]);
        drop(stays);
        let _new = connect(&p.id).unwrap();
        assert_eq!(streams(), 1, "or the next page, when nothing happens");
    }

    /// Replies begin, change files and end, pages come, a session is closed and opened again,
    /// one is renamed, all at the same time. Each page must get every event of a reply once and
    /// in order, and know in the end how things stand.
    #[tokio::test]
    async fn every_page_gets_everything_once_whatever_happens_meanwhile() {
        let p = Arc::new(Place::new());
        let chats = [p.session("A").await, p.session("B").await, p.session("C").await];
        let (finished, wait) = std::sync::mpsc::channel();
        std::thread::spawn({
            let (p, chats) = (p.clone(), chats.clone());
            move || finished.send(everything_at_once(&p, &chats))
        });
        let (turns, pages) = wait.recv_timeout(Duration::from_secs(60)).expect("they wait for each other");
        assert!(pages.len() > 10, "{} pages", pages.len());

        let all = p.sessions();
        assert_eq!(all.len(), 3);
        // The third can have been closed while its last reply ended.
        assert!(all[..2].iter().all(|s| s["status"] == "done") && all[2]["since"].is_null(), "{all:?}");
        let (feed, files) = p.board();
        assert_eq!(files.as_array().unwrap().iter().filter(|f| f["by"].as_array().unwrap().len() == 3).count(), 1, "{files}");
        for (mut rx, at) in pages {
            let mut view = Value::Null;
            let mut shown: Vec<Value> = Vec::new();
            let mut had: HashMap<Arc<str>, usize> = HashMap::new(); // events by turn
            let mut running: HashMap<String, Arc<str>> = HashMap::new(); // turn by chat
            while let Ok(f) = rx.try_recv() {
                let f = match f {
                    Frame::Turn { chat, turn, n, .. } => {
                        let next = had.entry(turn.clone()).or_default();
                        assert_eq!(n, *next, "an event is missing or came twice");
                        *next += 1;
                        running.insert(chat.to_string(), turn);
                        continue;
                    }
                    Frame::Other(f) => f,
                };
                let chat = f["chat"].as_str().unwrap_or("");
                match f["type"].as_str().unwrap() {
                    "hello" => {
                        view = f["view"].clone();
                        shown = view["sessions"].as_array().unwrap().clone();
                    }
                    "activity" => {
                        let feed = view["activity"].as_array_mut().unwrap();
                        match feed.iter_mut().find(|e| e["id"] == f["entry"]["id"]) {
                            Some(e) => *e = f["entry"].clone(),
                            None => feed.push(f["entry"].clone()),
                        }
                    }
                    "files" => view["files"] = f["files"].clone(),
                    "session" => {
                        let s = shown.iter_mut().find(|s| s["chat"] == f["session"]["chat"]).unwrap();
                        *s = f["session"].clone();
                    }
                    "sessions" => shown = f["sessions"].as_array().unwrap().clone(),
                    "idle" => drop(running.remove(chat)),
                    "finished" => assert!(!running.contains_key(chat) && f["outcome"]["turn"] == f["turn"]),
                    other => panic!("{other}"),
                }
            }
            assert!(running.keys().all(|c| *c == chats[2].id), "a reply without an end");
            // It may still show some that the board has let go.
            assert!(view["activity"].as_array().unwrap().ends_with(feed.as_array().unwrap()));
            assert_eq!(view["files"], files);
            // All of the replies in the sessions that were open the whole time.
            for (chat, turn, events, began) in &turns {
                match had.get(turn.as_str()).copied() {
                    Some(n) if *chat < 2 => assert_eq!(n, *events),
                    Some(n) => assert!(n <= *events),
                    None => assert!(*chat == 2 || *began < at, "a reply that nobody told the page about"),
                }
            }
            for (mut mine, real) in shown.into_iter().zip(&all) {
                mine["doing"] = real["doing"].clone(); // only the events tell this one
                assert_eq!(mine, *real);
            }
        }
        // What is saved is the same.
        p.forget();
        assert_eq!(p.sessions(), all);
        assert_eq!(p.board(), (feed, files));
    }

    /// (which chat, its turn, how many events it had, when it began) and the pages with
    /// the time when each was there.
    type Everything = (Vec<(usize, String, usize, std::time::Instant)>, Vec<(UnboundedReceiver<Frame>, std::time::Instant)>);

    fn everything_at_once(p: &Arc<Place>, chats: &[Arc<ChatHandle>; 3]) -> Everything {
        use std::time::Instant;
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            let talk = |which: usize| {
                let h = &chats[which];
                let mut turns = Vec::new();
                for i in 0..8 {
                    while h.busy.swap(true, Ordering::SeqCst) {}
                    let mut guard = TurnGuard::new(h.clone());
                    // One reply, or a queued message after it. Some end at once, some have so
                    // much to say that pages come in the middle.
                    for q in 0..1 + i % 2 {
                        let began = Instant::now();
                        let turn = h.begin_turn(&format!("message {i}.{q}"), &[], None, q > 0);
                        let steps = [0, 2, 100, 300][i % 4];
                        for n in 0..steps {
                            h.emit(json!({"type": "text", "text": n}));
                            h.emit_queue();
                        }
                        for n in 0..steps.min(5) {
                            files_changed(&h.id, &[(PathBuf::from(format!("{which}/{n}")), Kind::Edited), ("all".into(), Kind::Edited)]);
                            h.emit(json!({"type": "permission", "id": n, "tool": "Bash"}));
                            h.emit(json!({"type": "permission_resolved", "id": n}));
                        }
                        turns.push((which, turn, 1 + 2 * steps + 2 * steps.min(5), began));
                    }
                    guard.end = Some(end(How::Done, "Done."));
                }
                turns
            };
            let talks = [0, 1, 2].map(|which| s.spawn(move || talk(which)));
            let pages = s.spawn(|| {
                let mut pages = Vec::new();
                for i in 0.. {
                    // On a busy computer only few get to come before it is over.
                    if over.load(Ordering::SeqCst) && pages.len() > 10 {
                        break;
                    }
                    let page = connect(&p.id).unwrap();
                    // Every third is closed at once. The others are told of every reply from here on.
                    if i % 3 < 2 {
                        pages.push((page, Instant::now()));
                    }
                    std::thread::sleep(Duration::from_micros(500));
                }
                pages
            });
            s.spawn(|| {
                while !over.load(Ordering::SeqCst) {
                    let store = store();
                    let gone = &chats[2];
                    change(&store, &p.id, |s| s.sessions.retain(|k| k.chat != gone.id)).unwrap();
                    drop(store);
                    std::thread::yield_now();
                    seat(&p.id, gone, None, String::new()).unwrap();
                    std::thread::sleep(Duration::from_millis(15));
                }
            });
            s.spawn(|| {
                for i in 0.. {
                    if over.load(Ordering::SeqCst) {
                        break;
                    }
                    chats[0].meta.lock().unwrap().title = format!("A {i}");
                    chats[0].persist(None).unwrap();
                    changed(&chats[0], None);
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            let turns = talks.into_iter().flat_map(|t| t.join().unwrap()).collect();
            over.store(true, Ordering::SeqCst);
            (turns, pages.join().unwrap())
        })
    }
}
