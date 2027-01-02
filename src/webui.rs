//! Web UI backend: static assets plus a JSON/SSE API for chats, agent turns,
//! tool approvals, connections and settings. Chats live in
//! ~/.noesys/webui/chats/<id>.json; UI-edited settings in ~/.noesys/webui.toml.

use crate::agent::{Agent, AgentEvent, Sink, COMPACT_MARKER};
use crate::changes::{self, TurnMark};
use crate::climb::{self, Attempt, Climb, Ended};
use crate::config;
use crate::permissions::{self, Answer, Approver, Permissions};
use crate::proof;
use crate::router::{Lineup, NoAnswer, Router};
use crate::server::{err, AppState, Shared};
use crate::team;
use crate::tools::background::Background;
use crate::tools::{self, ToolCtx};
use crate::types::{Block, Message, Request, Role, Usage};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_stream::StreamExt;

const INDEX_HTML: &str = include_str!("webui/index.html");
const APP_JS: &str = include_str!("webui/app.js");
const TEAM_JS: &str = include_str!("webui/team.js");
const REVIEW_JS: &str = include_str!("webui/review.js");
const CHAT_JS: &str = include_str!("webui/chat.js");
const APP_CSS: &str = include_str!("webui/app.css");
const PLANNER_CSS: &str = include_str!("webui/planner/planner.css");
/// The scripts of the planner page by name, see index.html.
const PLANNER_JS: &[(&str, &str)] = &[
    ("store.js", include_str!("webui/planner/store.js")),
    ("fields.js", include_str!("webui/planner/fields.js")),
    ("today.js", include_str!("webui/planner/today.js")),
    ("table.js", include_str!("webui/planner/table.js")),
    ("board.js", include_str!("webui/planner/board.js")),
    ("calendar.js", include_str!("webui/planner/calendar.js")),
    ("project.js", include_str!("webui/planner/project.js")),
    ("detail.js", include_str!("webui/planner/detail.js")),
    ("page.js", include_str!("webui/planner/page.js")),
];
const WORKSPACE_CSS: &str = include_str!("webui/workspace/workspace.css");
/// The scripts of the workspace by name, see index.html.
const WORKSPACE_JS: &[(&str, &str)] = &[
    ("store.js", include_str!("webui/workspace/store.js")),
    ("stream.js", include_str!("webui/workspace/stream.js")),
    ("layout.js", include_str!("webui/workspace/layout.js")),
    ("windows.js", include_str!("webui/workspace/windows.js")),
    ("dock.js", include_str!("webui/workspace/dock.js")),
    ("side.js", include_str!("webui/workspace/side.js")),
    ("notify.js", include_str!("webui/workspace/notify.js")),
    ("page.js", include_str!("webui/workspace/page.js")),
];
const TERMINAL_CSS: &str = include_str!("webui/terminal/terminal.css");
/// The scripts of the terminal by name, see index.html.
const TERMINAL_JS: &[(&str, &str)] = &[
    ("panel.js", include_str!("webui/terminal/panel.js")),
    ("draw.js", include_str!("webui/terminal/draw.js")),
    ("keys.js", include_str!("webui/terminal/keys.js")),
];
const BROWSER_CSS: &str = include_str!("webui/browser/browser.css");
/// The scripts of the built-in browser by name, see index.html.
const BROWSER_JS: &[(&str, &str)] = &[
    ("pane.js", include_str!("webui/browser/pane.js")),
    ("tabs.js", include_str!("webui/browser/tabs.js")),
    ("bar.js", include_str!("webui/browser/bar.js")),
    ("pages.js", include_str!("webui/browser/pages.js")),
    ("settings.js", include_str!("webui/browser/settings.js")),
];
const ICON_PNG: &[u8] = include_bytes!("webui/icon.png");

/// The answer to a request for one of the scripts in `list`.
fn script(list: &[(&str, &'static str)], name: &str) -> Response {
    match list.iter().find(|(n, _)| *n == name) {
        Some((_, js)) => asset("text/javascript; charset=utf-8", js),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Only the app's own script runs, whatever ends up in the page's HTML.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
                   connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

const NEW_TITLE: &str = "New chat";

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

mod agents;
mod browser;
mod projects;
pub use projects::{adopt as adopt_chats, names as project_names};
mod skills;
mod memory;
mod planner;
mod mcp;
mod backup;
mod search;
mod spending;
mod documents;
mod files;
mod review;
mod sessions;
pub use sessions::{files_changed as session_changed_files, is_session, last_answer, leaves_note as session_leaves_note, sight as session_sight, writes as session_writes, was_told as session_was_told};
mod terminal;
mod unfinished;
pub use unfinished::recover;

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatMeta {
    pub id: String,
    pub title: String,
    pub model: String,
    /// The agent that answers instead of `model` (see crate::team).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// "agent" (tools) or "chat" (plain conversation).
    pub mode: String,
    pub cwd: String,
    pub permission_mode: String,
    pub created: i64,
    pub updated: i64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    /// The project the chat belongs to, if any (see projects.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Set when the chat was copied from another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched: Option<Branched>,
}

/// The records of file changes stay with the chat that made them: two chats that
/// revert the same changes would get in each other's way. The model only learns
/// what the copied messages can't tell it (see `changes::branch_note`).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Branched {
    /// Files whose changes were reverted when the copy was made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reverted: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct ChatFile {
    #[serde(flatten)]
    meta: ChatMeta,
    #[serde(default)]
    usage: Usage,
    /// Decode speed of the last turn (tokens/s), shown as tok/s.
    #[serde(default)]
    tps: Option<f64>,
    #[serde(default)]
    messages: Vec<Message>,
    /// Replies that changed files; what they changed is kept by changes.rs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    turns: Vec<TurnMark>,
    /// How the replies to a chat with the model "climb" came about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    climbs: Vec<Climb>,
    /// What it was told about other sessions, when it is one or was one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    told: Vec<crate::activity::Told>,
}

pub struct ChatHandle {
    id: String,
    agent: tokio::sync::Mutex<Agent>,
    meta: Mutex<ChatMeta>,
    cancel: Arc<AtomicBool>,
    busy: AtomicBool,
    /// Deleted while a turn was running: the turn must not save it back.
    deleted: AtomicBool,
    /// The running turn's events, so a page opened (or reloaded) mid-turn can
    /// replay them and follow the rest, approval requests included.
    live: Mutex<Option<LiveTurn>>,
    /// Held while the chat's file is read and rewritten.
    file: Mutex<()>,
    queue: Mutex<Queue>,
    /// What keeps the chat busy when it isn't a reply, and since when.
    quiet: Mutex<Option<(&'static str, i64)>>,
    /// The commands that its agent runs in the background.
    background: Arc<Background>,
}

/// Messages written while a reply runs. They are kept in memory only.
#[derive(Default)]
struct Queue {
    /// A turn is running that will deliver what is added.
    open: bool,
    items: Vec<Queued>,
}

struct Queued {
    id: String,
    text: String,
    images: Vec<ImageIn>,
    /// Left over from a reply that was stopped or failed: only the user sends it.
    held: bool,
}

/// More than anyone lines up by hand.
const MAX_QUEUED: usize = 20;

/// A message that is being answered. Each has an id of its own, the queued ones too.
struct LiveTurn {
    chat: Arc<str>,
    id: Arc<str>,
    since: i64,
    events: Vec<Arc<Value>>,
    subscribers: Vec<tokio::sync::mpsc::UnboundedSender<Arc<Value>>>,
    /// How many of the events the chat's history holds, and how many its file: none until
    /// the reply is complete.
    in_chat: usize,
    in_file: usize,
}

impl LiveTurn {
    fn add(&mut self, v: Value) {
        let v = Arc::new(v);
        self.subscribers.retain(|s| s.send(v.clone()).is_ok());
        sessions::event(self, self.events.len(), &v);
        self.events.push(v);
    }
}

impl ChatHandle {
    fn new(agent: Agent, meta: ChatMeta, cancel: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(ChatHandle {
            id: meta.id.clone(),
            background: agent.ctx.background.clone(),
            agent: tokio::sync::Mutex::new(agent),
            meta: Mutex::new(meta),
            cancel,
            busy: AtomicBool::new(false),
            deleted: AtomicBool::new(false),
            live: Mutex::new(None),
            file: Mutex::new(()),
            queue: Mutex::default(),
            quiet: Mutex::default(),
        })
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn quiet(&self) -> std::sync::MutexGuard<'_, Option<(&'static str, i64)>> {
        self.quiet.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The queue as the page shows it; the images are only counted.
    fn queue_view(&self) -> Value {
        let items = |q: &Queue| q.items.iter().map(|m| json!({"id": m.id, "text": m.text, "images": m.images.len(), "held": m.held})).collect();
        Value::Array(items(&self.queue()))
    }

    fn emit_queue(&self) {
        // The list is made while no other event can go out, or an older one could come last.
        self.emit_with(|| json!({"type": "queue", "items": self.queue_view()}));
    }

    /// Take the next message for the running turn, unless it was stopped.
    fn next_queued(&self) -> Option<Queued> {
        if self.cancel.load(Ordering::SeqCst) {
            return None;
        }
        let next = {
            let mut q = self.queue();
            let i = q.items.iter().position(|m| !m.held)?;
            q.items.remove(i)
        };
        self.emit_queue();
        Some(next)
    }

    /// The turn is over: take no more messages. Those left wait for the user.
    fn close_queue(&self) {
        let left = {
            let mut q = self.queue();
            q.open = false;
            q.items.iter_mut().for_each(|m| m.held = true);
            !q.items.is_empty()
        };
        if left {
            self.emit_queue();
        }
    }

    /// After a reply: the next message to answer, or None and the queue is closed.
    fn next_or_close(&self) -> Option<Queued> {
        loop {
            if let Some(m) = self.next_queued() {
                return Some(m);
            }
            let mut q = self.queue();
            // Look once more while nothing can be added, or it would be forgotten.
            if self.cancel.load(Ordering::SeqCst) || q.items.iter().all(|m| m.held) {
                q.open = false;
                break;
            }
        }
        self.close_queue();
        None
    }

    /// A message the user sent, as every page that follows the chat gets it.
    fn user_event(&self, text: &str, images: &[ImageIn], rewind_to: Option<usize>, queued: bool) -> Value {
        let cwd = PathBuf::from(&self.meta.lock().unwrap().cwd);
        json!({"type": "user", "text": text, "rewind_to": rewind_to, "queued": queued,
            "skill": crate::skills::invoked(&cwd, text),
            "images": images.iter().map(ImageIn::data_url).collect::<Vec<_>>()})
    }

    /// Start the turn that answers a message; returns its id. After a turn that has just
    /// ended this is the next queued message: who listens goes on listening.
    fn begin_turn(self: &Arc<Self>, text: &str, images: &[ImageIn], rewind_to: Option<usize>, queued: bool) -> String {
        let user = self.user_event(text, images, rewind_to, queued);
        let id = crate::providers::new_id("t");
        let shift = sessions::shift(self);
        {
            let mut live = self.live();
            let subscribers = live.take().map(|l| l.subscribers).unwrap_or_default();
            let (chat, turn) = (self.id.as_str().into(), id.as_str().into());
            let turn = live.insert(LiveTurn { chat, id: turn, since: now_ms(), events: Vec::new(), subscribers, in_chat: 0, in_file: 0 });
            shift.busy(self, Some(turn));
            self.queue().open = true; // before anybody sees that the reply has begun
            turn.add(user);
        }
        shift.save(self);
        id
    }

    /// Save the chat: everything from `agent`, or only the meta while a turn
    /// has the agent locked. A deleted chat stays deleted.
    fn persist(&self, agent: Option<&Agent>) -> anyhow::Result<()> {
        let _file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        self.save(agent)
    }

    /// Save the chat with a reply that is complete now. What was sent of it so far is in the
    /// chat from here on: a page that loads the chat gets only the rest (see `now`).
    fn persist_reply(&self, agent: &Agent) -> anyhow::Result<()> {
        // Held until both are done, so nobody finds the reply in the file and its events as new.
        let _file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self.save(Some(agent));
        if let Some(live) = self.live().as_mut() {
            live.in_chat = live.events.len();
            if saved.is_ok() {
                live.in_file = live.in_chat;
            }
        }
        saved
    }

    /// With `file` held.
    fn save(&self, agent: Option<&Agent>) -> anyhow::Result<()> {
        if self.is_deleted() {
            return Ok(());
        }
        let meta = self.meta.lock().unwrap().clone();
        match agent {
            Some(a) => save_chat(&meta, a),
            None => rewrite_meta(&meta).map(|()| unfinished::still_running(&meta.id)),
        }
    }

    /// Keep a copy of the chat in the middle of a reply (see unfinished.rs). `title` is
    /// for one that has none yet.
    fn keep_copy(&self, agent: &Agent, title: &str) {
        let _file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_deleted() {
            return;
        }
        let mut chat = chat_file(&self.meta.lock().unwrap().clone(), agent);
        if chat.meta.title == NEW_TITLE {
            chat.meta.title = title.into();
        }
        let changes = agent.ctx.changes.lock().unwrap().as_mut().and_then(|r| r.so_far());
        let end = agent.messages.len().saturating_sub(1);
        chat.turns.extend(changes.map(|id| TurnMark { id, start: agent.turn_start, end }));
        // Nothing depends on the copy as long as Noesys isn't closed before the reply ends.
        let _ = unfinished::keep(&chat);
    }

    /// Delete the chat's file for good, also if a turn is about to save it.
    fn erase(&self, id: &str) {
        self.deleted.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::Relaxed);
        self.background.end_all();
        let _file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_file(chat_path(id));
        unfinished::done(id);
        changes::forget(id);
    }

    /// The chat's file goes elsewhere: nothing is saved here any more.
    fn let_go(&self, id: &str) {
        self.background.end_all();
        let _file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        self.deleted.store(true, Ordering::SeqCst);
        unfinished::done(id);
    }

    fn is_deleted(&self) -> bool {
        self.deleted.load(Ordering::SeqCst)
    }

    fn live(&self) -> std::sync::MutexGuard<'_, Option<LiveTurn>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record an event of the running turn and pass it to every open stream.
    fn emit(&self, v: Value) {
        self.emit_with(|| v);
    }

    fn emit_with(&self, event: impl FnOnce() -> Value) {
        if let Some(live) = self.live().as_mut() {
            live.add(event());
        }
    }

    /// Is the chat busy, and where does a page that has its history go on listening? `has`
    /// tells how many events of a turn that history holds, so the page gets none of them twice.
    fn now(&self, has: fn(&LiveTurn) -> usize) -> (bool, Option<Value>) {
        let live = self.live();
        (self.busy.load(Ordering::SeqCst), live.as_ref().map(|l| json!({"turn": &*l.id, "n": has(l)})))
    }

    /// A stream of the running turn from its start, or from event `n` of the turn named.
    /// None when no turn runs, or another one.
    fn subscribe(&self, from: Option<(&str, usize)>) -> Option<tokio::sync::mpsc::UnboundedReceiver<Arc<Value>>> {
        let mut guard = self.live();
        let live = guard.as_mut()?;
        let n = match from {
            Some((turn, n)) if *turn == *live.id && n <= live.events.len() => n,
            Some(_) => return None,
            None => 0,
        };
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for e in &live.events[n..] {
            let _ = tx.send(e.clone());
        }
        live.subscribers.push(tx);
        Some(rx)
    }
}

fn sse(rx: tokio::sync::mpsc::UnboundedReceiver<Arc<Value>>) -> Response {
    let stream = UnboundedReceiverStream::new(rx).map(|v| Ok::<_, Infallible>(SseEvent::default().data(v.to_string())));
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

/// Clears `busy` (and ends the live turn) when the turn's task ends - by
/// returning, by failing, or by panicking - so a chat can never stay stuck
/// "answering" with no way to send again.
struct TurnGuard {
    chat: Arc<ChatHandle>,
    /// How the last reply ended; None while one runs.
    end: Option<sessions::End>,
}

impl TurnGuard {
    fn new(chat: Arc<ChatHandle>) -> Self {
        TurnGuard { chat, end: None }
    }

    /// It isn't a reply that keeps the chat busy, but this.
    fn doing(&self, what: &'static str) {
        let shift = sessions::shift(&self.chat);
        let _live = self.chat.live();
        *self.chat.quiet() = Some((what, now_ms()));
        shift.busy(&self.chat, None);
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        let chat = &self.chat;
        chat.close_queue();
        let shift = sessions::shift(chat);
        // None when the message was refused, or something else kept the chat busy.
        let turn = chat.live().as_ref().map(|l| l.id.clone());
        if let Some(turn) = turn {
            let end = self.end.take().unwrap_or_else(sessions::End::unexpected);
            shift.ended(chat, &turn, end);
        }
        // In one step: nobody finds the turn gone and the chat still busy.
        let mut live = chat.live();
        *live = None;
        *chat.quiet() = None;
        chat.busy.store(false, Ordering::SeqCst);
        shift.idle(chat);
    }
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-cache")], body).into_response()
}

fn asset_png(content_type: &'static str, body: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-cache")], body).into_response()
}

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        // no-cache: the browser revalidates, so a new noesys build shows its new UI at once.
        .route("/", get(|| async { ([(header::CONTENT_SECURITY_POLICY, CSP), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], asset("text/html; charset=utf-8", INDEX_HTML)) }))
        .route("/assets/app.js", get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }))
        .route("/assets/team.js", get(|| async { asset("text/javascript; charset=utf-8", TEAM_JS) }))
        .route("/assets/review.js", get(|| async { asset("text/javascript; charset=utf-8", REVIEW_JS) }))
        .route("/assets/chat.js", get(|| async { asset("text/javascript; charset=utf-8", CHAT_JS) }))
        .route("/assets/app.css", get(|| async { asset("text/css; charset=utf-8", APP_CSS) }))
        .route("/assets/planner/planner.css", get(|| async { asset("text/css; charset=utf-8", PLANNER_CSS) }))
        .route("/assets/planner/:script", get(|UrlPath(name): UrlPath<String>| async move { script(PLANNER_JS, &name) }))
        .route("/assets/workspace/workspace.css", get(|| async { asset("text/css; charset=utf-8", WORKSPACE_CSS) }))
        .route("/assets/workspace/:script", get(|UrlPath(name): UrlPath<String>| async move { script(WORKSPACE_JS, &name) }))
        .route("/assets/terminal/terminal.css", get(|| async { asset("text/css; charset=utf-8", TERMINAL_CSS) }))
        .route("/assets/terminal/:script", get(|UrlPath(name): UrlPath<String>| async move { script(TERMINAL_JS, &name) }))
        .route("/assets/browser/browser.css", get(|| async { asset("text/css; charset=utf-8", BROWSER_CSS) }))
        .route("/assets/browser/:script", get(|UrlPath(name): UrlPath<String>| async move { script(BROWSER_JS, &name) }))
        .route("/assets/icon.png", get(|| async { asset_png("image/png", ICON_PNG) }))
        .route("/api/info", get(info))
        .route("/api/quit", post(quit))
        .route("/api/models", get(models))
        .route("/api/workspace", get(workspace_info))
        .route("/api/pick-folder", post(pick_folder))
        .route("/api/instructions", get(get_instructions).put(put_instructions))
        .route("/api/chats", get(list_chats).post(create_chat))
        .route("/api/chats/:id", get(get_chat_view).patch(patch_chat).delete(delete_chat))
        // Attached images make these bodies large (up to 10 × 5 MB, base64).
        .route("/api/chats/:id/send", post(send).layer(axum::extract::DefaultBodyLimit::max(80 * 1024 * 1024)))
        .route("/api/chats/:id/queue", post(add_queued).layer(axum::extract::DefaultBodyLimit::max(80 * 1024 * 1024)))
        .route("/api/chats/:id/queue/:qid", axum::routing::delete(remove_queued))
        .route("/api/chats/:id/compact", post(compact))
        .route("/api/chats/:id/branch", post(branch))
        .route("/api/chats/:id/image", post(generate_image))
        .route("/api/images/:file", get(get_image))
        .route("/api/chats/:id/stop", post(stop))
        .route("/api/chats/:id/live", get(live))
        .route("/api/chats/:id/export", get(export))
        .route("/api/chats/:id/diff", get(chat_diff))
        .route("/api/chats/:id/background", get(background_commands))
        .route("/api/chats/:id/background/:n/stop", post(stop_background))
        .route("/api/chats/:id/changes/:turn", get(preview_revert).post(revert))
        .route("/api/chats/:id/proof/:turn", get(prove_command).post(prove))
        .route("/api/approvals/:id", post(approve))
        .route("/api/connections", get(list_connections))
        .route("/api/connections/:name", axum::routing::put(put_connection).delete(delete_connection))
        .route("/api/connections/:name/test", get(test_connection))
        .route("/api/connections/:name/enabled", post(set_connection_enabled))
        .route("/api/connections-verify", post(verify_connection))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/ui-settings", get(get_ui_settings).put(put_ui_settings))
        .route("/api/chats-export", get(export_all))
        // As large as an export of all chats gets with the images in them.
        .route("/api/chats-import", post(import_chats).layer(axum::extract::DefaultBodyLimit::max(1024 * 1024 * 1024)))
        .route("/api/chats-bulk", post(bulk_chats))
        .merge(projects::routes())
        .merge(agents::routes())
        .merge(skills::routes())
        .merge(memory::routes())
        .merge(planner::routes())
        .merge(mcp::routes())
        .merge(search::routes())
        .merge(backup::routes())
        .merge(spending::routes())
        .merge(documents::routes())
        .merge(files::routes())
        .merge(review::routes())
        .merge(sessions::routes())
        .merge(browser::routes())
        .merge(terminal::routes())
}

// ---------------------------------------------------------------- UI settings

/// Preferences from the Settings dialog (theme, interface switches, system
/// prompt, generation parameters...). The browser owns the shape; the server
/// reads `system`, `params` and `title_generation`.
use config::{read_ui_settings, ui_settings_path};

struct TurnSettings {
    system: String,
    params: crate::types::Params,
    title_generation: bool,
}

fn turn_settings() -> TurnSettings {
    let s = read_ui_settings();
    TurnSettings {
        system: s["system"].as_str().unwrap_or("").to_string(),
        params: serde_json::from_value(s["params"].clone()).unwrap_or_default(),
        title_generation: s["title_generation"].as_bool().unwrap_or(true),
    }
}

async fn get_ui_settings() -> Response {
    Json(read_ui_settings()).into_response()
}

/// Changes what it is given and keeps the other settings.
async fn put_ui_settings(Json(v): Json<Value>) -> Response {
    let Value::Object(changes) = v else {
        return err(StatusCode::BAD_REQUEST, "settings must be a JSON object");
    };
    if let Some(p) = changes.get("params").filter(|p| !p.is_null()) {
        if let Err(e) = serde_json::from_value::<crate::types::Params>(p.clone()) {
            return err(StatusCode::BAD_REQUEST, format!("advanced parameters: {e}"));
        }
    }
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = keep_damaged(&ui_settings_path()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("settings.json is damaged and could not be copied, so it was left as it is: {e}"));
    }
    let mut all = read_ui_settings().as_object().cloned().unwrap_or_default();
    all.extend(changes);
    let v = Value::Object(all);
    let data = v.to_string();
    if data.len() > 512 * 1024 {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "settings are too large");
    }
    if let Err(e) = config::write_file(&ui_settings_path(), &data) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(v).into_response()
}

/// A settings file that can't be read counts as empty, and writing it would lose
/// what is in it: copy it first, without overwriting an earlier copy.
fn keep_damaged(path: &std::path::Path) -> std::io::Result<()> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if data.trim_ascii().is_empty() || serde_json::from_slice::<Value>(&data).is_ok_and(|v| v.is_object()) {
        return Ok(());
    }
    for n in 1.. {
        let mut copy = path.as_os_str().to_owned();
        copy.push(if n == 1 { ".damaged".to_string() } else { format!(".damaged{n}") });
        match std::fs::read(&copy) {
            Ok(old) if old == data => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return std::fs::write(&copy, &data),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- storage

fn chats_dir() -> PathBuf {
    config::home_dir().join("webui").join("chats")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn chat_path(id: &str) -> PathBuf {
    chats_dir().join(format!("{id}.json"))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn chat_file(meta: &ChatMeta, agent: &Agent) -> ChatFile {
    ChatFile { meta: meta.clone(), usage: agent.usage, tps: agent.last_tps, messages: agent.messages.clone(), turns: agent.turns.clone(), climbs: agent.climbs.clone(), told: agent.told.clone() }
}

/// The agent of a chat from its file: what `chat_file` takes from it, it gets back.
fn agent_of(st: &AppState, meta: &ChatMeta, f: ChatFile, cancel: Arc<AtomicBool>, background: Arc<Background>) -> Agent {
    let mut a = build_agent(st, meta, cancel, background, f.messages, f.usage);
    (a.last_tps, a.turns, a.climbs, a.told) = (f.tps, f.turns, f.climbs, f.told);
    a
}

/// A chat as it is saved. None when it can't be read.
fn read_chat(id: &str) -> Option<ChatFile> {
    serde_json::from_slice(&std::fs::read(chat_path(id)).ok()?).ok()
}

fn save_chat(meta: &ChatMeta, agent: &Agent) -> anyhow::Result<()> {
    write_chat(&chat_file(meta, agent))
}

fn write_chat(file: &ChatFile) -> anyhow::Result<()> {
    let path = chat_path(&file.meta.id);
    config::write_file(&path, serde_json::to_vec(file)?)?;
    // The file's time and size may look as before.
    METAS.lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
    saw_file(&file.meta.id, file_stamp(&file.meta.id));
    Ok(())
}

/// The time and size of a file.
type Stamp = (std::time::SystemTime, u64);

fn stamp(path: &std::path::Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The files of chats as this program last read or wrote them. The desktop app and
/// `noesys serve` can run on the same chats: a file that looks different now was
/// saved by the other one.
static SEEN: Mutex<std::collections::BTreeMap<String, Stamp>> = Mutex::new(std::collections::BTreeMap::new());

fn file_stamp(id: &str) -> Option<Stamp> {
    stamp(&chat_path(id))
}

fn saw_file(id: &str, stamp: Option<Stamp>) {
    if let Some(s) = stamp {
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(id.into(), s);
    }
}

fn saved_elsewhere(id: &str) -> bool {
    let now = file_stamp(id);
    now.is_some() && now != SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(id).copied()
}

/// Replace the meta in a chat's file and keep its messages.
fn rewrite_meta(meta: &ChatMeta) -> anyhow::Result<()> {
    let mut file: ChatFile = serde_json::from_slice(&std::fs::read(chat_path(&meta.id))?)?;
    file.meta = meta.clone();
    write_chat(&file)
}

fn noop_sink() -> Sink {
    Arc::new(|_| {})
}

fn make_ctx(st: &AppState, meta: &ChatMeta, cancel: Arc<AtomicBool>, background: Arc<Background>) -> Arc<ToolCtx> {
    let cfg = st.config();
    let perms = Permissions::new(&cfg.permissions, Approver::Web(st.pending.clone()));
    if let Some(m) = permissions::parse_mode(&meta.permission_mode) {
        perms.set_mode(m);
    }
    Arc::new(ToolCtx {
        chat: meta.id.clone(),
        cwd: PathBuf::from(&meta.cwd),
        config: cfg,
        router: st.router.clone(),
        perms: Arc::new(perms),
        cancel,
        read_files: Mutex::new(Default::default()),
        todos: Mutex::new(Vec::new()),
        changes: Default::default(),
        planned: Default::default(),
        asker: Default::default(),
        background,
        room: Default::default(),
    })
}

/// The agent that the user chose for the chat, or its own model. That also answers when
/// the agent was turned off or deleted since.
fn set_role(agent: &mut Agent, meta: &ChatMeta) {
    // A plain chat has no tools, and no job to do with them.
    let name = meta.agent.as_deref().filter(|_| !agent.chat_mode);
    agent.set_role(name.and_then(|name| team::find(&agent.ctx.config, name)));
}

/// Give a chat that is already loaded the settings and permission rules saved
/// since; its mode, "always" grants, files read, tasks and background commands stay.
fn refresh_config(st: &AppState, agent: &mut Agent, meta: &ChatMeta) {
    let config = st.config();
    let old = agent.ctx.clone();
    if Arc::ptr_eq(&old.config, &config) {
        return;
    }
    let read_files = std::mem::take(&mut *old.read_files.lock().unwrap());
    let todos = std::mem::take(&mut *old.todos.lock().unwrap());
    agent.ctx = Arc::new(ToolCtx {
        chat: old.chat.clone(),
        cwd: old.cwd.clone(),
        perms: Arc::new(old.perms.with_rules(&config.permissions, Approver::Web(st.pending.clone()))),
        config,
        router: old.router.clone(),
        cancel: old.cancel.clone(),
        read_files: Mutex::new(read_files),
        todos: Mutex::new(todos),
        changes: Default::default(),
        planned: Default::default(),
        asker: Default::default(),
        background: old.background.clone(),
        room: Default::default(),
    });
    set_role(agent, meta);
}

fn build_agent(st: &AppState, meta: &ChatMeta, cancel: Arc<AtomicBool>, background: Arc<Background>, messages: Vec<Message>, usage: Usage) -> Agent {
    let ctx = make_ctx(st, meta, cancel, background);
    let mut a = Agent::new(ctx, meta.model.clone(), false, noop_sink());
    a.messages = messages;
    a.usage = usage;
    a.set_chat_mode(meta.mode == "chat");
    set_role(&mut a, meta);
    a
}

async fn get_chat(st: &Shared, id: &str) -> Result<Arc<ChatHandle>, Response> {
    if !valid_id(id) {
        return Err(err(StatusCode::BAD_REQUEST, "bad chat id"));
    }
    let mut chats = st.chats.lock().await;
    let loaded = chats.get(id).cloned();
    if let Some(h) = loaded.as_ref().filter(|h| h.busy.load(Ordering::SeqCst) || !saved_elsewhere(id)) {
        return Ok(h.clone());
    }
    let stamp = file_stamp(id); // before reading: a save in between is noticed next time
    let read = std::fs::read(chat_path(id)).map_err(|_| err(StatusCode::NOT_FOUND, "chat not found"));
    let parsed = read.and_then(|d| serde_json::from_slice::<ChatFile>(&d).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("corrupt chat: {e}"))));
    let f = match (parsed, &loaded) {
        (Ok(f), _) => f,
        (Err(_), Some(h)) => return Ok(h.clone()),
        (Err(e), None) => return Err(e),
    };
    let cancel = loaded.as_ref().map(|h| h.cancel.clone()).unwrap_or_default();
    let background = loaded.as_ref().map(|h| h.background.clone()).unwrap_or_default();
    let meta = f.meta.clone();
    let agent = agent_of(st, &meta, f, cancel.clone(), background);
    let h = match loaded {
        // Go on from what the other program saved, or the next save here would undo it.
        Some(h) => {
            match h.agent.try_lock() {
                Ok(mut a) => {
                    *a = agent;
                    *h.meta.lock().unwrap() = meta;
                }
                Err(_) => return Ok(h.clone()),
            }
            sessions::changed(&h, None);
            h
        }
        None => {
            let h = ChatHandle::new(agent, meta, cancel);
            chats.insert(id.to_string(), h.clone());
            h
        }
    };
    saw_file(id, stamp);
    Ok(h)
}

/// `~` and `~/x` in a folder the user typed.
fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            dirs::home_dir().unwrap_or_default().join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(p),
    }
}

/// Canonical directory path, without Windows' \\?\ prefix.
fn check_dir(p: &str) -> Result<String, Response> {
    let found = tools::aside(|| std::fs::canonicalize(expand_home(p.trim())).map(|path| (path.is_dir(), path)));
    let (is_dir, path) = found.map_err(|_| err(StatusCode::BAD_REQUEST, format!("folder not found: {p}")))?;
    if !is_dir {
        return Err(err(StatusCode::BAD_REQUEST, format!("not a folder: {p}")));
    }
    Ok(config::plain_path(&path).display().to_string())
}

// ---------------------------------------------------------------- transcript

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part {
    Text { text: String },
    Tool { id: String, name: String, summary: String, input: Value, result: Option<String>, is_error: bool },
    Notice { text: String },
}

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
enum Item {
    /// `index` is the message index, used to edit/regenerate from here.
    User {
        text: String,
        index: usize,
        /// Attached images as data: URLs.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
        /// Skill the user ran with /name in this message.
        #[serde(skip_serializing_if = "Option::is_none")]
        skill: Option<String>,
        /// What it was told about the other sessions with this message.
        #[serde(skip_serializing_if = "Option::is_none")]
        told: Option<String>,
    },
    Assistant {
        parts: Vec<Part>,
        /// The message index of the reply's last step, used to branch from here.
        #[serde(skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        /// The files the reply changed. A list: a message whose first reply
        /// failed can have two.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        changes: Vec<changes::View>,
        /// The models that tried, when the chat's model is "climb".
        #[serde(skip_serializing_if = "Option::is_none")]
        climb: Option<Climb>,
    },
    Notice { text: String },
}

/// The file changes of a chat's replies, for `transcript`.
fn change_views(id: &str, turns: &[TurnMark], cwd: &str) -> Vec<(TurnMark, changes::View)> {
    let dir = changes::chat_dir(id);
    turns.iter().filter_map(|t| Some((t.clone(), changes::view(&dir, &t.id, cwd.as_ref())?))).collect()
}

fn transcript(messages: &[Message], mut turns: Vec<(TurnMark, changes::View)>, climbs: &[Climb]) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut climbs = climbs.to_vec();
    // Show the changes of the replies that end at message `i` under the reply.
    let mut attach = |items: &mut Vec<Item>, i: usize, earlier_only: bool| {
        while let Some(k) = turns.iter().position(|(t, _)| t.end == i && (!earlier_only || t.start < i)) {
            let view = turns.remove(k).1;
            match items.last_mut() {
                Some(Item::Assistant { changes, .. }) => changes.push(view),
                _ => items.push(Item::Assistant { parts: Vec::new(), index: None, changes: vec![view], climb: None }),
            }
        }
        while let Some(k) = climbs.iter().position(|c| c.end == i && (!earlier_only || c.start < i)) {
            let c = climbs.remove(k);
            match items.last_mut() {
                Some(Item::Assistant { climb, .. }) => *climb = Some(c),
                _ => items.push(Item::Assistant { parts: Vec::new(), index: None, changes: Vec::new(), climb: Some(c) }),
            }
        }
    };
    for (i, m) in messages.iter().enumerate() {
        if m.role == Role::User {
            // The results of a stopped reply and the next question share a message.
            attach(&mut items, i, true);
        }
        add_message(&mut items, i, m);
        attach(&mut items, i, false);
    }
    items
}

fn add_message(items: &mut Vec<Item>, i: usize, m: &Message) {
    match m.role {
        Role::User => {
            for b in &m.content {
                if let Block::ToolResult { tool_use_id, content, is_error, .. } = b {
                    if let Some(Item::Assistant { parts, .. }) = items.last_mut() {
                        // Some servers reuse ids ("call_0"): fill the first call still open.
                        let open = parts.iter_mut().find_map(|p| match p {
                            Part::Tool { id, result, is_error, .. } if id == tool_use_id && result.is_none() => Some((result, is_error)),
                            _ => None,
                        });
                        if let Some((result, e)) = open {
                            *result = Some(content.clone());
                            *e = *is_error;
                        }
                    }
                }
            }
            // A skill run with /name travels as its own text block; show only its name.
            let mut skill = None;
            let news: Vec<&str> = m.content.iter().filter_map(|b| if let Block::Text { text } = b { crate::notes::told(text) } else { None }).collect();
            let told = (!news.is_empty()).then(|| news.join("\n\n"));
            let text = m
                .content
                .iter()
                .filter_map(|b| match b {
                    Block::Text { text } if crate::notes::told(text).is_some() => None,
                    Block::Text { text } => match (crate::skills::marker_name(text), crate::notes::shown(text)) {
                        (Some(n), _) => {
                            skill = Some(n.to_string());
                            None
                        }
                        // What Noesys told the model is part of the reply.
                        (_, Some(text)) => {
                            if let Some(Item::Assistant { parts, .. }) = items.last_mut() {
                                parts.push(Part::Notice { text });
                            }
                            None
                        }
                        _ => Some(text.as_str()),
                    },
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let images: Vec<String> = m.images().into_iter().map(|(mt, d)| format!("data:{mt};base64,{d}")).collect();
            if (text.trim().is_empty() && images.is_empty()) || text == "Continue the task where you left off." {
                return;
            }
            if text.starts_with(COMPACT_MARKER) {
                items.push(Item::Notice { text: "Earlier messages were summarised to save context.".into() });
            } else {
                items.push(Item::User { text, index: i, images, skill, told });
            }
        }
        Role::Assistant => {
            if matches!(items.last(), Some(Item::Notice { .. })) && i == 1 {
                return; // the "Understood" acknowledgement after compaction
            }
            let parts: Vec<Part> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    Block::Text { text } if !text.is_empty() => Some(Part::Text { text: text.clone() }),
                    Block::ToolUse { id, name, input } => Some(Part::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        summary: tools::summarize(name, input),
                        input: input.clone(),
                        result: None,
                        is_error: false,
                    }),
                    _ => None,
                })
                .collect();
            match items.last_mut() {
                Some(Item::Assistant { parts: p, index, .. }) => {
                    p.extend(parts);
                    *index = Some(i);
                }
                _ => items.push(Item::Assistant { parts, index: Some(i), changes: Vec::new(), climb: None }),
            }
        }
    }
}

// ---------------------------------------------------------------- handlers

async fn info(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let cfg = st.config();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "default_model": cfg.model,
        "fast_model": cfg.fast_model(),
        "cwd": st.cwd.display().to_string(),
        // Opened without a folder: then the page goes on in the one last worked in.
        "cwd_is_home": dirs::home_dir().is_some_and(|d| d == st.cwd),
        "auth_required": cfg.serve.api_key.is_some(),
        "permission_mode": permissions::mode_name(&cfg.permissions.mode),
        "platform": std::env::consts::OS,
        "folder_picker": crate::folder_picker::AVAILABLE && crate::server::asked_locally(&headers),
        "can_quit": crate::desktop::can_quit(),
    }))
    .into_response()
}

/// End the app from its page (see desktop.rs).
async fn quit(State(st): State<Shared>) -> Response {
    if !crate::desktop::can_quit() {
        return err(StatusCode::FORBIDDEN, "only a Noesys that was opened as an app can be ended from its page");
    }
    // Replies that are running stop first: that saves what they have.
    sessions::closing();
    let chats: Vec<_> = st.chats.lock().await.values().cloned().collect();
    chats.iter().for_each(|h| h.cancel.store(true, Ordering::SeqCst));
    for _ in 0..30 {
        if !chats.iter().any(|h| h.busy.load(Ordering::SeqCst)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    crate::activity::flush();
    crate::desktop::quit();
    Json(json!({"ok": true})).into_response()
}

async fn models(State(st): State<Shared>) -> Response {
    let router = st.router();
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let ladder = router.ladder(climb::NAME);
    if ladder.len() > 1 {
        out.push(json!({"id": climb::NAME, "provider": "Noesys", "label": ladder.join(" → "), "kind": "climb"}));
    }
    for (alias, target) in &router.aliases {
        if router.canonical(alias).is_ok() {
            out.push(json!({"id": alias, "provider": target.split('/').next().unwrap_or(""), "label": format!("{alias} → {target}"), "kind": "alias"}));
        }
    }
    let lookups = router.providers.iter().filter(|(_, p)| p.cfg.enabled).map(|(name, p)| {
        let p = p.clone();
        let name = name.clone();
        async move {
            // One that names a key it doesn't have would only be refused. Without a
            // key, as for a server on the network, it can answer.
            let live = if p.cfg.resolve_key().is_some() || p.cfg.api_key_env.is_none() || p.cfg.base_url.contains("127.0.0.1") || p.cfg.base_url.contains("localhost") {
                tokio::time::timeout(Duration::from_secs(4), p.list_models()).await.ok().and_then(|r| r.ok()).unwrap_or_default()
            } else {
                Vec::new()
            };
            (name, p.cfg.models.clone(), live)
        }
    });
    for (name, configured, live) in futures_util::future::join_all(lookups).await {
        for m in configured.into_iter().chain(live) {
            let id = format!("{name}/{m}");
            if seen.insert(id.clone()) {
                out.push(json!({"id": id, "provider": name, "label": id, "kind": "model"}));
            }
        }
    }
    Json(out).into_response()
}

#[derive(Deserialize)]
struct WorkspaceQuery {
    /// Folder to describe; empty means the server's working folder.
    #[serde(default)]
    path: String,
}

/// The sidebar's Active Workspace card: folder name, a short display path and
/// the checked-out Git branch when the folder lives in a repository.
async fn workspace_info(State(st): State<Shared>, Query(q): Query<WorkspaceQuery>) -> Response {
    let home = dirs::home_dir().unwrap_or_default();
    let raw = q.path.trim();
    let cwd = if raw.is_empty() {
        st.cwd.clone()
    } else {
        let p = expand_home(raw);
        if p.is_absolute() {
            p
        } else {
            st.cwd.join(p)
        }
    };
    let name = cwd
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cwd.display().to_string());
    let display = match cwd.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy().replace('\\', "/")),
        Err(_) => cwd.to_string_lossy().replace('\\', "/"),
    };
    let (exists, branch, instructions) = tools::aside(|| {
        let exists = cwd.is_dir();
        (exists, if exists { git_branch(&cwd) } else { None }, instruction_paths(&cwd))
    });
    Json(json!({
        "path": cwd.display().to_string(),
        "name": name,
        "display": display,
        "exists": exists,
        "git_branch": branch,
        "instructions": instructions,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct PickFolder {
    #[serde(default)]
    start: String,
}

/// Open the system's folder picker on this computer's screen and answer with the
/// folder: {path}, {path: null} when cancelled, or {error}.
async fn pick_folder(State(st): State<Shared>, headers: HeaderMap, Json(b): Json<PickFolder>) -> Response {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if !crate::folder_picker::AVAILABLE || !crate::server::asked_locally(&headers) {
        return err(StatusCode::FORBIDDEN, "the folder picker only opens for a page on the same computer");
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        return err(StatusCode::CONFLICT, "the folder picker is already open");
    }
    let asked = st.cwd.join(expand_home(b.start.trim()));
    let start = config::plain_path(if tools::aside(|| asked.is_dir()) { &asked } else { &st.cwd });
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        // A panic must not leave the picker marked as open.
        let picked = std::panic::catch_unwind(|| crate::folder_picker::pick(&start)).unwrap_or_else(|_| Err(anyhow::anyhow!("it stopped unexpectedly")));
        OPEN.store(false, Ordering::SeqCst);
        let _ = tx.send(match picked {
            Ok(path) => json!({ "path": path }),
            Err(e) => json!({ "error": format!("the folder picker did not open: {e}") }),
        });
    });
    // People take their time: a space now and then (JSON allows it) keeps the
    // browser from giving up on the answer.
    let body = futures_util::stream::unfold(Some(rx), |rx| async {
        let mut rx = rx?;
        Some(match tokio::time::timeout(Duration::from_secs(15), &mut rx).await {
            Err(_) => (Ok::<_, Infallible>(" ".to_string()), Some(rx)),
            Ok(v) => (Ok(v.unwrap_or_else(|_| json!({ "path": null })).to_string()), None),
        })
    });
    ([(header::CONTENT_TYPE, "application/json")], axum::body::Body::from_stream(body)).into_response()
}

/// The instruction files the agent reads when it works in `cwd`.
fn instruction_paths(cwd: &std::path::Path) -> Vec<String> {
    crate::agent::instruction_files(cwd).into_iter().map(|(p, _)| config::plain_path(&p).display().to_string()).collect()
}

/// The folder's own instruction file and its text. One that isn't there yet is
/// NOESYS.md; a file that can't be read as text is an error, so it is never replaced.
fn own_instructions(cwd: &std::path::Path) -> Result<(PathBuf, Option<String>), Response> {
    let names = crate::agent::INSTRUCTION_FILES;
    let path = names.iter().map(|n| cwd.join(n)).find(|p| p.exists()).unwrap_or_else(|| cwd.join(names[0]));
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok((path, Some(t))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((path, None)),
        Err(e) => Err(err(StatusCode::CONFLICT, format!("could not read {}: {e}", path.display()))),
    }
}

async fn get_instructions(Query(q): Query<WorkspaceQuery>) -> Response {
    let cwd = PathBuf::from(tri!(check_dir(&q.path)));
    let (path, text) = tri!(own_instructions(&cwd));
    let path = path.display().to_string();
    let others: Vec<String> = instruction_paths(&cwd).into_iter().filter(|p| *p != path).collect();
    Json(json!({"path": path, "text": text, "others": others})).into_response()
}

#[derive(Deserialize)]
struct InstructionsBody {
    /// The working folder.
    path: String,
    text: String,
    /// The text that was edited; None when there was no file.
    was: Option<String>,
}

/// Save the folder's instruction file, unless it changed since it was opened.
async fn put_instructions(Json(b): Json<InstructionsBody>) -> Response {
    let cwd = PathBuf::from(tri!(check_dir(&b.path)));
    let (path, now) = tri!(own_instructions(&cwd));
    if now != b.was {
        return err(StatusCode::CONFLICT, format!("{} was changed meanwhile; open it again", path.display()));
    }
    // The page's text box knows only "\n": a file with Windows' line ends keeps them.
    let text = match &now {
        Some(t) if t.contains("\r\n") => b.text.replace("\r\n", "\n").replace('\n', "\r\n"),
        _ => b.text,
    };
    if now.is_some() || !text.trim().is_empty() {
        if let Err(e) = std::fs::write(&path, &text) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not save {}: {e}", path.display()));
        }
    }
    Json(json!({"path": path.display().to_string()})).into_response()
}

/// What the replies of a chat changed on disk, all together.
async fn chat_diff(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let cwd = PathBuf::from(&h.meta.lock().unwrap().cwd);
    let turns = match h.agent.try_lock() {
        Ok(a) => a.turns.clone(),
        // A reply is running: the ones before it.
        Err(_) => read_chat(&id).map(|f| f.turns).unwrap_or_default(),
    };
    let from = cwd.clone();
    let files = tokio::task::spawn_blocking(move || changes::diff(&changes::chat_dir(&id), &turns, &cwd)).await;
    Json(json!({"files": files.unwrap_or_default(), "cwd": from})).into_response()
}

/// The commands that run in the background of a chat, and those that ended lately.
async fn background_commands(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    Json(json!({"commands": h.background.list()})).into_response()
}

async fn stop_background(State(st): State<Shared>, UrlPath((id, n)): UrlPath<(String, u32)>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    if !h.background.stop(n).await {
        return err(StatusCode::NOT_FOUND, "this command is not running any more");
    }
    Json(json!({"commands": h.background.list()})).into_response()
}

/// The branch checked out at `dir` (or the short commit when HEAD is detached),
/// found by walking up to the nearest `.git` directory or gitfile (worktrees).
fn git_branch(dir: &std::path::Path) -> Option<String> {
    for anc in dir.ancestors() {
        let dot = anc.join(".git");
        let git_dir = if dot.is_dir() {
            dot
        } else if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim().to_string();
            let p = PathBuf::from(target);
            if p.is_absolute() {
                p
            } else {
                anc.join(p)
            }
        } else {
            continue;
        };
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        if let Some(r) = head.strip_prefix("ref:") {
            let r = r.trim();
            return Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_string());
        }
        return (head.len() >= 7).then(|| head.chars().take(7).collect());
    }
    None
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    q: String,
    /// true: only archived chats; false (default): only active ones.
    #[serde(default)]
    archived: bool,
    /// Only the chats of this project.
    #[serde(default)]
    project: Option<String>,
}

/// Every saved chat file, parsed with `T` (ChatMeta skips the messages).
fn each_chat_file(mut f: impl FnMut(&std::path::Path, &[u8])) {
    if let Ok(rd) = std::fs::read_dir(chats_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(data) = std::fs::read(&p) {
                f(&p, &data);
            }
        }
    }
}

/// What the lists show of each chat file, so that a refresh doesn't read every
/// file again. None for one that is not a chat.
static METAS: Mutex<std::collections::BTreeMap<PathBuf, (Stamp, Option<ChatMeta>)>> = Mutex::new(std::collections::BTreeMap::new());

/// Every saved chat, without its messages. A file is read only when its time or
/// size changed.
fn chat_metas() -> Vec<ChatMeta> {
    let mut cache = METAS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = chats_dir();
    let mut now = std::collections::BTreeMap::new();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stamp) = stamp(&p) else { continue };
        let meta = match cache.remove(&p).filter(|(then, _)| *then == stamp) {
            Some((_, meta)) => meta,
            None => {
                let Ok(data) = std::fs::read(&p) else { continue };
                serde_json::from_slice(&data).ok()
            }
        };
        now.insert(p, (stamp, meta));
    }
    *cache = now; // files that are gone go with the old one
    cache.values().filter_map(|(_, m)| m.clone()).collect()
}

/// The same for one chat; None when it is gone.
fn chat_meta(id: &str) -> Option<ChatMeta> {
    let (path, stamp) = (chat_path(id), valid_id(id).then(|| file_stamp(id))??);
    let mut cache = METAS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, meta)) = cache.get(&path).filter(|(then, _)| *then == stamp) {
        return meta.clone();
    }
    let meta: Option<ChatMeta> = serde_json::from_slice(&std::fs::read(&path).ok()?).ok();
    cache.insert(path, (stamp, meta.clone()));
    meta
}

/// Is `needle` (lower case) in the chat's title or in what was said? The raw
/// file would also match field names, image data and escaped characters.
fn mentions(f: &ChatFile, needle: &str) -> bool {
    f.meta.title.to_lowercase().contains(needle)
        || f.messages.iter().flat_map(|m| &m.content).any(|b| match b {
            Block::Text { text } => crate::skills::marker_name(text).is_none() && !crate::notes::is_note(text) && text.to_lowercase().contains(needle),
            _ => false,
        })
}

async fn list_chats(Query(q): Query<ListQuery>) -> Response {
    let needle = q.q.trim().to_lowercase();
    let wanted = |m: &ChatMeta| m.archived == q.archived && (q.project.is_none() || m.project == q.project);
    let mut metas: Vec<ChatMeta> = Vec::new();
    if needle.is_empty() {
        metas = chat_metas().into_iter().filter(wanted).collect();
    } else {
        each_chat_file(|_, data| {
            if let Ok(f) = serde_json::from_slice::<ChatFile>(data) {
                if wanted(&f.meta) && mentions(&f, &needle) {
                    metas.push(f.meta);
                }
            }
        });
    }
    metas.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.updated.cmp(&a.updated)));
    Json(metas).into_response()
}

#[derive(Deserialize, Default)]
struct CreateBody {
    model: Option<String>,
    agent: Option<String>,
    mode: Option<String>,
    cwd: Option<String>,
    permission_mode: Option<String>,
    project: Option<String>,
}

/// The agent named in a request; "" is none.
fn chosen_agent(cfg: &config::Config, name: Option<String>) -> Result<Option<String>, Response> {
    match name.filter(|n| !n.is_empty()) {
        Some(n) if team::find(cfg, &n).is_none() => Err(err(StatusCode::BAD_REQUEST, format!("there is no agent `{n}`, or it is turned off"))),
        name => Ok(name),
    }
}

async fn create_chat(State(st): State<Shared>, Json(b): Json<CreateBody>) -> Response {
    let h = tri!(new_chat(&st, b, NEW_TITLE.into()).await);
    let meta = h.meta.lock().unwrap().clone();
    Json(meta).into_response()
}

async fn new_chat(st: &Shared, b: CreateBody, title: String) -> Result<Arc<ChatHandle>, Response> {
    let cfg = st.config();
    // A chat started in a project takes the project's defaults for anything not given.
    let project = match b.project.filter(|p| !p.is_empty()) {
        Some(id) => Some(projects::load(&id).ok_or_else(|| err(StatusCode::BAD_REQUEST, "project not found"))?),
        None => None,
    };
    let pdef = |f: fn(&projects::Project) -> &String| project.as_ref().map(f).filter(|s| !s.is_empty()).cloned();
    let model = b.model.filter(|m| !m.is_empty()).or_else(|| pdef(|p| &p.model)).unwrap_or_else(|| cfg.model.clone());
    st.router().canonical(&model).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let agent = chosen_agent(&cfg, b.agent)?;
    let cwd = match b.cwd.filter(|c| !c.trim().is_empty()).or_else(|| pdef(|p| &p.cwd)) {
        Some(c) => check_dir(&c)?,
        None => st.cwd.display().to_string(),
    };
    let mode = match b.mode.or_else(|| pdef(|p| &p.mode)).as_deref() {
        Some("chat") => "chat",
        _ => "agent",
    };
    let pm = b
        .permission_mode
        .filter(|p| permissions::parse_mode(p).is_some())
        .unwrap_or_else(|| permissions::mode_name(&cfg.permissions.mode).to_string());
    let project = project.map(|p| p.id).or_else(|| (mode == "agent").then(|| projects::of_folder(&cwd)).flatten());
    let now = now_ms();
    let meta = ChatMeta {
        id: crate::providers::new_id("c"),
        title: clip_chars(&title, 120),
        model,
        agent,
        mode: mode.into(),
        cwd,
        permission_mode: pm,
        created: now,
        updated: now,
        pinned: false,
        archived: false,
        project,
        branched: None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let agent = build_agent(st, &meta, cancel.clone(), Default::default(), Vec::new(), Usage::default());
    save_chat(&meta, &agent).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let id = meta.id.clone();
    let h = ChatHandle::new(agent, meta, cancel);
    st.chats.lock().await.insert(id, h.clone());
    Ok(h)
}

#[derive(Deserialize)]
struct BranchBody {
    /// The last message to copy: the `index` of a message or reply on the page.
    /// Without it the whole chat is copied.
    #[serde(default)]
    index: Option<usize>,
}

/// Copy a chat, or its beginning, into a new chat. The original stays as it is.
async fn branch(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<BranchBody>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let source = match h.agent.try_lock() {
        Ok(a) if !h.busy.load(Ordering::SeqCst) => a,
        _ => return err(StatusCode::CONFLICT, "wait for the current reply to finish"),
    };
    let Some(messages) = branch_messages(&source.messages, b.index) else {
        return err(StatusCode::CONFLICT, "the chat has changed since; reload it and try again");
    };
    let mut meta = h.meta.lock().unwrap().clone();
    let kept: Vec<TurnMark> = source.turns.iter().filter(|t| t.start < messages.len()).cloned().collect();
    // A copy of a copy: what the first one knew still holds.
    let mut branched = meta.branched.take().unwrap_or_default();
    for f in changes::reverted(&changes::chat_dir(&id), &kept) {
        if !branched.reverted.contains(&f) {
            branched.reverted.push(f);
        }
    }
    meta.branched = Some(branched);
    meta.id = crate::providers::new_id("c");
    meta.title = branch_title(&meta.title, b.index.is_some());
    meta.permission_mode = without_bypass(&meta.permission_mode, &st.config());
    meta.created = now_ms();
    meta.updated = meta.created;
    meta.pinned = false;
    meta.archived = false;
    // A new agent: "always" grants, files read and tokens used belong to the original.
    let cancel = Arc::new(AtomicBool::new(false));
    let mut agent = build_agent(&st, &meta, cancel.clone(), Default::default(), messages, Usage::default());
    agent.repair_after_interrupt();
    // How a reply came about is still true, unless the copy ends in the middle of it.
    agent.climbs = source.climbs.iter().filter(|c| c.end < agent.messages.len()).cloned().collect();
    agent.told = source.told.clone();
    // Held while saving: deleting the original must see that its pictures are still in use.
    let mut chats = st.chats.lock().await;
    if h.is_deleted() {
        return err(StatusCode::NOT_FOUND, "chat not found");
    }
    if let Err(e) = save_chat(&meta, &agent) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    chats.insert(meta.id.clone(), ChatHandle::new(agent, meta.clone(), cancel));
    Json(meta).into_response()
}

/// The messages up to and including `index`, or all of them. None when `index` is not
/// a message or a whole reply that the page shows.
fn branch_messages(messages: &[Message], index: Option<usize>) -> Option<Vec<Message>> {
    let Some(at) = index else { return Some(messages.to_vec()) };
    let ends_here = |item: &Item| match item {
        Item::User { index, .. } => *index == at,
        Item::Assistant { index, .. } => *index == Some(at),
        Item::Notice { .. } => false,
    };
    if !transcript(messages, Vec::new(), &[]).iter().any(ends_here) {
        return None;
    }
    let mut out = messages[..=at].to_vec();
    // A reply that was stopped, or given another message, ends with tool calls. Their
    // results are in the next message, which may hold the next question too.
    if !out[at].tool_uses().is_empty() {
        let results: Vec<Block> =
            messages.get(at + 1).map(|m| m.content.iter().filter(|b| matches!(b, Block::ToolResult { .. })).cloned().collect()).unwrap_or_default();
        if !results.is_empty() {
            out.push(Message { role: Role::User, content: results });
        }
    }
    Some(out)
}

/// "Fix the bug" -> "Fix the bug (branch)". A copy of a copy doesn't get longer, and
/// a chat without a title yet still gets one from its first message.
fn branch_title(title: &str, part: bool) -> String {
    if title == NEW_TITLE {
        return title.into();
    }
    let base = title.strip_suffix(" (branch)").or_else(|| title.strip_suffix(" (copy)")).unwrap_or(title);
    format!("{} ({})", clip_chars(base, 110), if part { "branch" } else { "copy" })
}

/// "Never ask" is chosen for one chat: one made from it starts like any new chat.
fn without_bypass(mode: &str, cfg: &config::Config) -> String {
    match permissions::parse_mode(mode) {
        None | Some(config::PermissionMode::Bypass) => permissions::mode_name(&cfg.permissions.mode).to_string(),
        Some(_) => mode.to_string(),
    }
}

async fn get_chat_view(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let meta = || h.meta.lock().unwrap().clone();
    // While a turn runs the agent is locked; show the last saved copy.
    let mut context = Value::Null;
    let (meta, (busy, follow), (items, usage, tps, todos)) = match h.agent.try_lock() {
        // Nothing is added to the history while it is locked here, so its end and the place
        // to go on listening fit together.
        Ok(mut a) => {
            let (now, meta) = (h.now(|l| l.in_chat), meta());
            if !now.0 {
                refresh_config(&st, &mut a, &meta); // the context size may have been changed
            }
            context = context_view(&a);
            let todos = a.ctx.todos.lock().unwrap().clone();
            let view = (transcript(&a.messages, change_views(&id, &a.turns, &meta.cwd), &a.climbs), a.usage, a.last_tps, todos);
            (meta, now, view)
        }
        Err(_) => {
            // Both change together, see `persist_reply`.
            let (data, now) = {
                let _file = h.file.lock().unwrap_or_else(|e| e.into_inner());
                (std::fs::read(chat_path(&id)), h.now(|l| l.in_file))
            };
            let meta = meta();
            let view = match data.ok().and_then(|d| serde_json::from_slice::<ChatFile>(&d).ok()) {
                Some(f) => (transcript(&f.messages, change_views(&id, &f.turns, &meta.cwd), &f.climbs), f.usage, f.tps, Vec::new()),
                None => (Vec::new(), Usage::default(), None, Vec::new()),
            };
            (meta, now, view)
        }
    };
    // Busy without a turn to follow: an image is being generated, for example.
    Json(json!({"meta": meta, "items": items, "usage": usage, "tps": tps, "busy": busy, "live": follow.is_some(), "follow": follow,
                "todos": todos, "context": context, "queue": h.queue_view()}))
    .into_response()
}

/// How full the context is of the model that answers next.
fn context_view(agent: &Agent) -> Value {
    json!({"used": agent.context_used(), "window": agent.ctx.config.context_window_for(&agent.next_model())})
}

#[derive(Deserialize, Default)]
struct PatchBody {
    title: Option<String>,
    pinned: Option<bool>,
    archived: Option<bool>,
    model: Option<String>,
    /// The agent that answers from now on; "": the chat's own model.
    agent: Option<String>,
    mode: Option<String>,
    cwd: Option<String>,
    permission_mode: Option<String>,
    /// Move the chat into a project; "" takes it out.
    project: Option<String>,
}

async fn patch_chat(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<PatchBody>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let needs_agent = b.model.is_some() || b.agent.is_some() || b.mode.is_some() || b.cwd.is_some() || b.permission_mode.is_some();
    if needs_agent && h.busy.load(Ordering::Relaxed) {
        return err(StatusCode::CONFLICT, "wait for the current reply to finish");
    }
    if let Some(m) = &b.model {
        if let Err(e) = st.router().canonical(m) {
            return err(StatusCode::BAD_REQUEST, e.to_string());
        }
    }
    let role = match b.agent {
        Some(name) => Some(tri!(chosen_agent(&st.config(), Some(name)))),
        None => None,
    };
    let cwd = match &b.cwd {
        Some(c) => Some(tri!(check_dir(c))),
        None => None,
    };
    if let Some(p) = &b.permission_mode {
        if permissions::parse_mode(p).is_none() {
            return err(StatusCode::BAD_REQUEST, "permission_mode must be plan, ask, accept-edits or bypass");
        }
    }
    if let Some(p) = b.project.as_deref().filter(|p| !p.is_empty()) {
        if projects::load(p).is_none() {
            return err(StatusCode::BAD_REQUEST, "project not found");
        }
    }
    // A running turn keeps the agent; title, pin, archive and project don't need it.
    let mut agent = h.agent.try_lock().ok();
    if needs_agent && agent.is_none() {
        return err(StatusCode::CONFLICT, "wait for the current reply to finish");
    }
    // A code chat belongs to its folder. A session stays with the others, wherever it works,
    // and so does a chat in a project without a folder.
    let before = h.meta.lock().unwrap().clone();
    let to_folder = b.project.is_none() && b.mode.as_ref().unwrap_or(&before.mode) != "chat" && match before.project.as_deref() {
        None => true,
        Some(p) => cwd.as_ref().is_some_and(|c| *c != before.cwd) && projects::load(p).is_none_or(|p| !p.cwd.is_empty()) && !sessions::seated(&id, p),
    };
    let folder = if to_folder { projects::of_folder(cwd.as_ref().unwrap_or(&before.cwd)) } else { None };
    let was_in;
    let meta = {
        let mut meta = h.meta.lock().unwrap();
        was_in = meta.project.clone();
        if let Some(t) = b.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            meta.title = clip_chars(t, 120);
        }
        if let Some(p) = b.pinned {
            meta.pinned = p;
        }
        if let Some(a) = b.archived {
            meta.archived = a;
        }
        if let Some(p) = b.project {
            meta.project = Some(p).filter(|p| !p.is_empty());
        } else if folder.is_some() {
            meta.project = folder;
        }
        if let Some(agent) = agent.as_deref_mut() {
            if let Some(m) = b.model {
                meta.model = m.clone();
                agent.set_model(m);
            }
            if let Some(mode) = b.mode {
                meta.mode = if mode == "chat" { "chat".into() } else { "agent".into() };
                agent.set_chat_mode(meta.mode == "chat");
            }
            if let Some(role) = role {
                meta.agent = role;
                refresh_config(&st, agent, &meta); // it can be newer than the chat's settings
            }
            set_role(agent, &meta);
            if let Some(p) = b.permission_mode {
                if let Some(m) = permissions::parse_mode(&p) {
                    agent.ctx.perms.set_mode(m);
                }
                meta.permission_mode = p;
            }
            if let Some(c) = cwd {
                // A new context: "always" grants were given for the old folder.
                meta.cwd = c;
                let all = chat_file(&meta, agent);
                *agent = agent_of(&st, &meta, all, h.cancel.clone(), h.background.clone());
            }
        }
        meta.updated = now_ms();
        meta.clone()
    };
    let saved = h.persist(agent.as_deref());
    drop(agent);
    sessions::changed(&h, was_in.as_deref());
    if let Err(e) = saved {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(meta).into_response()
}

async fn delete_chat(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    if !valid_id(&id) {
        return err(StatusCode::BAD_REQUEST, "bad chat id");
    }
    remove_chat(&st, &id).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn remove_chat(st: &Shared, id: &str) {
    let mut images = Vec::new();
    // The lock is held until the file is gone, so nothing loads the chat again meanwhile.
    let mut chats = st.chats.lock().await;
    let project = chat_meta(id).and_then(|m| m.project);
    images.extend(std::fs::read(chat_path(id)).map(|d| crate::images::referenced(&String::from_utf8_lossy(&d))).unwrap_or_default());
    match chats.remove(id) {
        Some(h) => {
            // The in-memory turn may be ahead of the file; take its image refs too.
            if let Ok(a) = h.agent.try_lock() {
                images.extend(crate::images::referenced(&serde_json::to_string(&a.messages).unwrap_or_default()));
            }
            h.erase(id);
        }
        None => {
            let _ = std::fs::remove_file(chat_path(id));
            changes::forget(id);
        }
    }
    sessions::deleted(id, project.as_deref());
    drop(chats);
    crate::browser::tool::forget(id);
    delete_unused_images(images);
}

/// Delete generated images no remaining chat refers to (imported copies share files).
fn delete_unused_images(names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let mut still_used = std::collections::HashSet::new();
    each_chat_file(|_, data| still_used.extend(crate::images::referenced(&String::from_utf8_lossy(data))));
    projects::trash::each_chat(|text| still_used.extend(crate::images::referenced(text)));
    for n in names {
        if !still_used.contains(&n) {
            let _ = std::fs::remove_file(crate::images::images_dir().join(&n));
        }
    }
}

// ---------------------------------------------------------------- image generation

#[derive(Deserialize)]
struct ImageBody {
    prompt: String,
    #[serde(default)]
    size: Option<String>,
    /// Message index to regenerate from (the UI sends this when it edits).
    #[serde(default)]
    rewind_to: Option<usize>,
}

/// Do this to its end, also when the page that asked for it is closed or loaded again
/// meanwhile: the work costs time and money.
async fn to_its_end(work: impl std::future::Future<Output = Response> + Send + 'static) -> Response {
    tokio::spawn(work).await.unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong; try again"))
}

/// Generate an image from a prompt and add it to the chat as a user request
/// plus an assistant reply that shows the image.
async fn generate_image(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<ImageBody>) -> Response {
    let prompt = b.prompt.trim().to_string();
    if prompt.is_empty() {
        return err(StatusCode::BAD_REQUEST, "describe the image to generate");
    }
    tri!(check_limit());
    let settings = crate::images::GenSettings::load();
    if let Err(e) = settings.ready() {
        return err(StatusCode::BAD_REQUEST, e.to_string());
    }
    let h = tri!(get_chat(&st, &id).await);
    if h.busy.swap(true, Ordering::SeqCst) {
        return err(StatusCode::CONFLICT, "this chat is already answering");
    }
    // Clears `busy` on every exit path, including a dropped request.
    let turn = TurnGuard::new(h.clone());
    h.cancel.store(false, Ordering::SeqCst);
    tri!(check_rewind(&h, b.rewind_to).await);
    turn.doing("Making a picture");
    to_its_end(async move {
        let _turn = turn;
        make_image(&st, &h, &settings, &prompt, &b).await.unwrap_or_else(|r| r)
    })
    .await
}

/// Stop ends the request: nothing else could, once it goes on without its page.
async fn make_image(st: &Shared, h: &Arc<ChatHandle>, settings: &crate::images::GenSettings, prompt: &str, b: &ImageBody) -> Result<Response, Response> {
    let router = st.router();
    let result = tokio::select! {
        made = crate::images::generate(&router, settings, prompt, b.size.as_deref()) => made,
        _ = crate::agent::wait_cancel(&h.cancel) => return Err(err(StatusCode::CONFLICT, "Stopped.")),
    };
    let g = result.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    let name = crate::images::save(&g).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not save the image: {e}")))?;
    let mut agent = h.agent.lock().await;
    agent.repair_after_interrupt();
    // Regenerating replaces the old image instead of appending a duplicate.
    let dropped = b.rewind_to.map(|idx| rewind(&mut agent, idx)).unwrap_or_default();
    start_recording(h, &agent, &h.id, &dropped);
    let request = Block::Text { text: format!("Generate an image: {prompt}") };
    match agent.messages.last_mut() {
        Some(m) if m.role == Role::User => m.content.push(request),
        _ => agent.messages.push(Message { role: Role::User, content: vec![request] }),
    }
    agent.turn_start = agent.messages.len() - 1;
    let alt: String = prompt.chars().map(|c| if matches!(c, '[' | ']' | '\n' | '\r') { ' ' } else { c }).take(200).collect();
    let mut reply = format!("![{alt}](/api/images/{name})");
    if let Some(r) = g.revised_prompt.filter(|r| r.trim() != prompt) {
        reply.push_str(&format!("\n\n*Prompt used: {}*", r.trim()));
    }
    agent.messages.push(Message::assistant_text(reply));
    stop_recording(h, &mut agent, "");
    let meta = {
        let mut meta = h.meta.lock().unwrap();
        if meta.title == NEW_TITLE {
            meta.title = clip_chars(prompt.lines().next().unwrap_or("Image"), 60);
        }
        meta.updated = now_ms();
        meta.clone()
    };
    h.persist(Some(&agent)).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sessions::changed(h, None);
    sessions::given(h, &format!("Generate an image: {prompt}"));
    Ok(Json(json!({"ok": true, "file": name, "url": format!("/api/images/{name}"), "meta": meta})).into_response())
}

async fn get_image(UrlPath(name): UrlPath<String>) -> Response {
    if !crate::images::valid_file_name(&name) {
        return err(StatusCode::NOT_FOUND, "no such image");
    }
    let Ok(bytes) = std::fs::read(crate::images::images_dir().join(&name)) else {
        return err(StatusCode::NOT_FOUND, "no such image");
    };
    let ct = crate::images::sniff(&bytes).unwrap_or("application/octet-stream");
    (
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

async fn stop(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    h.cancel.store(true, Ordering::Relaxed);
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct ApproveBody {
    /// "y", "a" (always, in this chat) or "n"; anything else is a no.
    answer: String,
    /// With "n": what the model should do instead.
    #[serde(default)]
    feedback: Option<String>,
}

async fn approve(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<ApproveBody>) -> Response {
    match st.pending.lock().unwrap().remove(&id) {
        Some(tx) => {
            let _ = tx.send(Answer::parse(&b.answer, b.feedback.as_deref()));
            Json(json!({"ok": true})).into_response()
        }
        None => err(StatusCode::NOT_FOUND, "this request is no longer pending"),
    }
}

#[derive(Clone, Deserialize)]
struct ImageIn {
    media_type: String,
    /// Base64, without the data: prefix.
    data: String,
}

impl ImageIn {
    fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data)
    }
}

/// A message's images as blocks, after checking them.
fn image_blocks(text: &str, images: &[ImageIn]) -> Result<Vec<Block>, Response> {
    if text.trim().is_empty() && images.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty message"));
    }
    if images.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(err(StatusCode::BAD_REQUEST, format!("attach at most {MAX_IMAGES_PER_MESSAGE} images per message")));
    }
    for im in images {
        crate::images::check_image(&im.media_type, &im.data).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    Ok(to_blocks(images))
}

fn to_blocks(images: &[ImageIn]) -> Vec<Block> {
    images.iter().map(|im| Block::Image { media_type: im.media_type.clone(), data: im.data.clone() }).collect()
}

#[derive(Deserialize)]
struct QueueBody {
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<ImageIn>,
}

/// Add a message to the running reply: the agent gets it before its next step,
/// or it is answered next when the reply ends first.
async fn add_queued(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<QueueBody>) -> Response {
    tri!(image_blocks(&b.text, &b.images));
    let h = tri!(get_chat(&st, &id).await);
    let item = Queued { id: crate::providers::new_id("q"), text: b.text, images: b.images, held: false };
    let qid = item.id.clone();
    {
        let mut q = h.queue();
        if !q.open || h.cancel.load(Ordering::SeqCst) {
            return err(StatusCode::CONFLICT, "the reply has just ended; send the message again");
        }
        if q.items.len() >= MAX_QUEUED {
            return err(StatusCode::CONFLICT, format!("at most {MAX_QUEUED} messages can wait"));
        }
        q.items.push(item);
    }
    h.emit_queue();
    Json(json!({"id": qid})).into_response()
}

/// Take a message out of the queue. The answer holds all of it, to edit or send.
async fn remove_queued(State(st): State<Shared>, UrlPath((id, qid)): UrlPath<(String, String)>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let found = {
        let mut q = h.queue();
        q.items.iter().position(|m| m.id == qid).map(|i| q.items.remove(i))
    };
    let Some(m) = found else {
        return err(StatusCode::NOT_FOUND, "this message has been sent already");
    };
    h.emit_queue();
    Json(json!({"text": m.text, "images": m.images.iter().map(ImageIn::data_url).collect::<Vec<_>>()})).into_response()
}

/// Replace the conversation with a summary, as happens by itself when the
/// context is nearly full.
async fn compact(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    if h.busy.swap(true, Ordering::SeqCst) {
        return err(StatusCode::CONFLICT, "wait for the current reply to finish");
    }
    let turn = TurnGuard::new(h.clone());
    h.cancel.store(false, Ordering::SeqCst);
    to_its_end(async move {
        let turn = turn;
        let mut agent = h.agent.lock().await;
        if agent.messages.len() <= 2 {
            return err(StatusCode::BAD_REQUEST, "this chat is too short to compact");
        }
        turn.doing("Compacting the chat");
        let meta = h.meta.lock().unwrap().clone();
        refresh_config(&st, &mut agent, &meta);
        if let Err(e) = crate::spending::scope(&id, agent.compact(None)).await {
            return match h.cancel.load(Ordering::SeqCst) {
                true => err(StatusCode::CONFLICT, "Stopped. The chat was not changed."),
                false => err(StatusCode::BAD_GATEWAY, format!("could not compact the chat: {e:#}")),
            };
        }
        h.meta.lock().unwrap().updated = now_ms();
        if let Err(e) = h.persist(Some(&agent)) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        Json(json!({"context": context_view(&agent)})).into_response()
    })
    .await
}

#[derive(Deserialize)]
struct SendBody {
    #[serde(default)]
    text: String,
    /// Message index of a user message to edit/regenerate from.
    #[serde(default)]
    rewind_to: Option<usize>,
    #[serde(default)]
    images: Vec<ImageIn>,
    /// Answer with the id of the turn in place of its stream: the page listens elsewhere.
    #[serde(default)]
    detached: bool,
}

const MAX_IMAGES_PER_MESSAGE: usize = 10;

/// A rewind drops everything after the message, so it must really be one the
/// user wrote: the page may show an older state of the chat.
async fn check_rewind(h: &ChatHandle, idx: Option<usize>) -> Result<(), Response> {
    let Some(idx) = idx else { return Ok(()) };
    let agent = h.agent.lock().await;
    let users = |b: &Block| match b {
        Block::Text { text } => !crate::notes::is_note(text),
        b => !matches!(b, Block::ToolResult { .. }),
    };
    let ok = agent.messages.get(idx).is_some_and(|m| m.role == Role::User && m.content.iter().any(users));
    if ok {
        Ok(())
    } else {
        Err(err(StatusCode::CONFLICT, "the chat has changed since; reload it and try again"))
    }
}

/// Drop message `idx` and everything after it. Returns the dropped replies that
/// changed files, oldest first.
fn rewind(agent: &mut Agent, idx: usize) -> Vec<String> {
    if idx >= agent.messages.len() {
        return Vec::new();
    }
    let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut agent.turns).into_iter().partition(|t| t.start < idx);
    agent.turns = kept;
    agent.climbs.retain(|c| c.start < idx);
    agent.messages.truncate(idx + 1);
    if let Some(last) = agent.messages.last_mut() {
        // Keep only results of earlier tool calls; the edited text and images are resent.
        last.content.retain(|b| matches!(b, Block::ToolResult { .. }));
        if last.content.is_empty() {
            agent.messages.pop();
        }
    }
    agent.repair_after_interrupt();
    // A message added to a running reply cuts that reply short, not away.
    let last = agent.messages.len().saturating_sub(1);
    agent.turns.iter_mut().for_each(|t| t.end = t.end.min(last));
    agent.climbs.iter_mut().for_each(|c| c.end = c.end.min(last));
    agent.last_prompt_tokens = 0; // was counted with the dropped messages
    dropped.into_iter().map(|t| t.id).collect()
}

/// Keep copies of the files the next reply changes. It takes over the changes of
/// the replies it replaces.
fn start_recording(h: &ChatHandle, agent: &Agent, id: &str, replaces: &[String]) {
    let dir = changes::chat_dir(id);
    let mut r = changes::Recorder::new(&dir);
    r.root = permissions::folder_path(&agent.ctx.cwd);
    if let Err(e) = r.take_over(&dir, replaces) {
        h.emit(json!({"type": "notice", "text": format!("the file changes of the replaced reply can't be reverted any more: {e:#}")}));
    }
    *agent.ctx.changes.lock().unwrap() = Some(r);
}

/// The reply is complete and ended with the words `said`: note in the chat which
/// files it changed. Returns how many.
fn stop_recording(h: &ChatHandle, agent: &mut Agent, said: &str) -> usize {
    let Some(r) = agent.ctx.changes.lock().unwrap().take() else { return 0 };
    let (turn, problems) = r.finish(said);
    for p in problems {
        h.emit(json!({"type": "notice", "text": p}));
    }
    let Some(id) = turn else { return 0 };
    let files = changes::paths(&changes::chat_dir(&h.id), &id).len();
    let end = agent.messages.len().saturating_sub(1);
    agent.turns.push(TurnMark { id, start: agent.turn_start, end });
    files
}

#[derive(Deserialize)]
struct RevertQuery {
    /// Bring reverted changes back instead.
    #[serde(default)]
    undo: bool,
}

/// What a revert would do to each file.
async fn preview_revert(State(st): State<Shared>, UrlPath((id, turn)): UrlPath<(String, String)>, Query(q): Query<RevertQuery>) -> Response {
    run_revert(&st, &id, &turn, q.undo, true).await
}

/// Put the files a reply changed back, or (`undo`) bring the changes back.
async fn revert(State(st): State<Shared>, UrlPath((id, turn)): UrlPath<(String, String)>, Json(b): Json<RevertQuery>) -> Response {
    run_revert(&st, &id, &turn, b.undo, false).await
}

async fn run_revert(st: &Shared, id: &str, turn: &str, undo: bool, dry: bool) -> Response {
    let h = tri!(get_chat(st, id).await);
    // Held until the files are in place: no reply may start meanwhile.
    let agent = match h.agent.try_lock() {
        Ok(a) if !h.busy.load(Ordering::SeqCst) => a,
        _ => return err(StatusCode::CONFLICT, "wait for the current reply to finish"),
    };
    if !agent.turns.iter().any(|t| t.id == turn) {
        return err(StatusCode::NOT_FOUND, "the chat has changed since; reload it and try again");
    }
    let dir = changes::chat_dir(id);
    let cwd = agent.ctx.cwd.clone();
    let steps = match changes::revert(&dir, turn, &cwd, undo, dry) {
        Ok(s) => s,
        Err(e) => return err(StatusCode::CONFLICT, format!("{e:#}")),
    };
    if !dry {
        // The model must look at these files again before it edits them.
        let paths = changes::paths(&dir, turn);
        changes::review::forget(&dir, &paths);
        agent.ctx.read_files.lock().unwrap().retain(|p, _| !paths.contains(&permissions::real_path(p)));
    }
    Json(json!({"steps": steps, "changes": changes::view(&dir, turn, &cwd)})).into_response()
}

/// The command "Prove it" starts with.
async fn prove_command(State(st): State<Shared>, UrlPath((id, turn)): UrlPath<(String, String)>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let cwd = PathBuf::from(&h.meta.lock().unwrap().cwd);
    match changes::to_prove(&changes::chat_dir(&id), &turn) {
        Ok((_, proof)) => Json(json!({"command": proof::suggest(proof.as_ref(), &cwd)})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct ProveBody {
    command: String,
}

/// Run the tests in a copy of the folder, with a reply's changes and without.
async fn prove(State(st): State<Shared>, UrlPath((id, turn)): UrlPath<(String, String)>, Json(b): Json<ProveBody>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    if h.busy.swap(true, Ordering::SeqCst) {
        return err(StatusCode::CONFLICT, "wait for the current reply to finish");
    }
    let guard = TurnGuard::new(h.clone());
    h.cancel.store(false, Ordering::SeqCst);
    let agent = h.agent.lock().await; // no reply may start meanwhile
    if !agent.turns.iter().any(|t| t.id == turn) {
        return err(StatusCode::NOT_FOUND, "the chat has changed since; reload it and try again");
    }
    let (dir, cwd) = (changes::chat_dir(&id), agent.ctx.cwd.clone());
    let files = match changes::to_prove(&dir, &turn) {
        Ok((files, _)) => files,
        Err(e) => return err(StatusCode::CONFLICT, format!("{e:#}")),
    };
    guard.doing("Running the tests");
    let result = match proof::compare(&cwd, files, &b.command, &st.config().env, &h.cancel).await {
        Ok(c) => changes::set_comparison(&dir, &turn, c),
        Err(_) if h.cancel.load(Ordering::SeqCst) => return err(StatusCode::CONFLICT, "Stopped."),
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    match result {
        Ok(()) => Json(json!({"changes": changes::view(&dir, &turn, &cwd)})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

fn clip_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

async fn generate_title(agent: &Agent, user: &str, answer: &str, cancel: &AtomicBool) -> Option<String> {
    let (cfg, router, others) = (&agent.ctx.config, agent.ctx.router(), agent.models());
    let mut line = Lineup::new(&router, cfg, [cfg.fast_model()].into_iter().chain(others.iter().map(String::as_str))).ok()?;
    line.patient = false;
    let msgs = vec![Message::user_text(format!(
        "Write a short title (3-6 words, no quotes, no final punctuation) for a conversation that starts like this.\n\nUser: {}\n\nAssistant: {}",
        clip_chars(user, 1200),
        clip_chars(answer, 1200)
    ))];
    let req = Request { system: "You write concise chat titles. Reply with the title only.", messages: &msgs, tools: &[], max_tokens: 2000, params: None, cache: false };
    let c = tokio::time::timeout(Duration::from_secs(20), router.ask(&mut line, &req, &mut |_| {}, cancel))
        .await
        .ok()?
        .ok()?;
    let text = Message { role: Role::Assistant, content: c.blocks }.text();
    let t = text.lines().find(|l| !l.trim().is_empty())?.trim().trim_matches(|c| c == '"' || c == '*' || c == '#').trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(clip_chars(&t, 80))
    }
}

/// Refuse something new when the monthly limit is reached and set to stop.
fn check_limit() -> Result<(), Response> {
    crate::spending::blocked().map_or(Ok(()), |why| Err(err(StatusCode::PAYMENT_REQUIRED, why)))
}

async fn send(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<SendBody>) -> Response {
    let images = tri!(image_blocks(&b.text, &b.images));
    tri!(check_limit());
    let h = tri!(get_chat(&st, &id).await);
    if h.busy.swap(true, Ordering::SeqCst) {
        return err(StatusCode::CONFLICT, "this chat is already answering");
    }
    // Ends the live turn and clears `busy` on every exit path, a panic included.
    let turn = TurnGuard::new(h.clone());
    // From here on a Stop belongs to this turn.
    h.cancel.store(false, Ordering::SeqCst);
    if h.is_deleted() {
        return err(StatusCode::NOT_FOUND, "chat not found");
    }
    tri!(check_rewind(&h, b.rewind_to).await);
    // The turn's events go to this request's stream and to any page that opens the chat meanwhile.
    let first = h.begin_turn(&b.text, &b.images, b.rewind_to, false);
    let response = match b.detached {
        true => Json(json!({"turn": first})).into_response(),
        false => sse(h.subscribe(None).expect("live turn")),
    };
    tokio::spawn(async move {
        let mut turn = turn;
        let (mut answered, end) = crate::spending::scope(&id, answer(&st, &h, &id, &b.text, images, b.rewind_to)).await;
        turn.end = Some(end);
        // Then what the user wrote meanwhile. After a Stop or an error it waits.
        // At the spending limit it waits as well: it is new.
        while answered && crate::spending::blocked().is_none() {
            let Some(m) = h.next_or_close() else { break };
            turn.end = None;
            h.begin_turn(&m.text, &m.images, None, true);
            let end;
            (answered, end) = crate::spending::scope(&id, answer(&st, &h, &id, &m.text, to_blocks(&m.images), None)).await;
            turn.end = Some(end);
        }
    });
    response
}

/// The messages that joined the running reply. When Climb starts the reply over,
/// the next model gets them again.
#[derive(Default)]
struct Joined {
    given: Vec<(String, Vec<ImageIn>)>,
    again: std::collections::VecDeque<(String, Vec<ImageIn>)>,
}

/// Run the turn with one model after the other until one's work passes the tests.
async fn climb_up(h: &Arc<ChatHandle>, agent: &mut Agent, ladder: &[String], system: &str, text: &str, images: Vec<Block>, joined: &Mutex<Joined>) -> anyhow::Result<String> {
    let router = agent.ctx.router();
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut notes = String::new();
    let result = loop {
        let model = ladder[attempts.len()].clone();
        // The next model takes over when one fails, and the backups when the last one does.
        agent.backups = if attempts.len() + 1 < ladder.len() { Some(Vec::new()) } else { None };
        agent.set_user_system(format!("{system}\n\n{notes}").trim());
        agent.set_model(model.clone());
        h.emit(json!({"type": "climb", "attempts": attempts, "model": model}));
        let start = agent.snapshot();
        let started = agent.ctx.background.last();
        let before = agent.messages.len();
        let result = agent.run_turn_with(text.to_string(), images.clone()).await;
        if result.is_err() && agent.messages.len() == before {
            agent.backups = None;
            agent.set_model(climb::NAME.into());
            return result; // no model was asked: a broken skill, for example
        }
        let stopped = || h.cancel.load(Ordering::SeqCst);
        // No other model could be asked then, so this one's work stays.
        let at_limit = crate::spending::blocked();
        let verdict = match &result {
            Ok(_) => climb::check(&agent.ctx, &agent.sink, |command| h.emit(json!({"type": "climb_check", "command": command}))).await,
            Err(_) if stopped() || at_limit.is_some() => climb::Verdict { ended: Ended::Stopped, why: String::new(), output: String::new() },
            Err(e) => climb::Verdict { ended: Ended::Error, why: format!("{e:#}"), output: String::new() },
        };
        let cost = climb::cost_of(&router, &agent.calls);
        attempts.push(Attempt { model: model.clone(), ended: verdict.ended, why: verdict.why.clone(), cost });
        let next = matches!(verdict.ended, Ended::Failed | Ended::Error) && attempts.len() < ladder.len() && !stopped();
        if let Some(why) = at_limit.as_ref().filter(|_| next) {
            h.emit(json!({"type": "notice", "text": why}));
        }
        if !next || at_limit.is_some() {
            break result;
        }
        // First, because they could go on writing. The next model can start its own.
        agent.ctx.background.end_after(started).await;
        let mut problems = agent.ctx.roll_back();
        // Or the next model would add the same tasks and events again.
        let planned = std::mem::take(&mut *agent.ctx.planned.lock().unwrap());
        problems.extend(crate::planner::undo(planned));
        agent.restore(start);
        let mut j = joined.lock().unwrap();
        let given = std::mem::take(&mut j.given);
        given.into_iter().rev().for_each(|m| j.again.push_front(m));
        notes.push_str(&climb::note(&model, &verdict));
        notes.push_str("\n\n");
        for p in problems {
            h.emit(json!({"type": "notice", "text": p}));
            notes.push_str(&format!("{p}\n\n"));
        }
    };
    let end = agent.messages.len().saturating_sub(1);
    let calls: Vec<Usage> = agent.calls.iter().map(|(_, tokens)| *tokens).collect();
    agent.climbs.push(Climb::new(&router, ladder, attempts, &calls, agent.turn_start, end));
    agent.backups = None;
    agent.set_model(climb::NAME.into());
    result
}

/// What went wrong, for the user.
fn explain(agent: &Agent, e: &anyhow::Error) -> String {
    let msg = format!("{e:#}");
    let spent = e.downcast_ref::<NoAnswer>().is_some_and(NoAnswer::spent);
    match msg.as_str() {
        "interrupted" => "Stopped.".into(),
        _ if spent && agent.models().len() == 1 => {
            format!("{msg}\n\nAnother model can go on when this happens: add one under Agents → Backup models, in the panel on the right.")
        }
        _ => msg,
    }
}

/// Answer one message and save the chat. False when the reply failed or was stopped: the
/// next message waits then.
async fn answer(st: &Shared, h: &Arc<ChatHandle>, id: &str, text: &str, images: Vec<Block>, rewind_to: Option<usize>) -> (bool, sessions::End) {
    let mut agent = h.agent.lock().await;
    let meta = h.meta.lock().unwrap().clone();
    refresh_config(st, &mut agent, &meta);
    agent.sink = {
        let h = h.clone();
        Arc::new(move |ev: AgentEvent| h.emit(serde_json::to_value(&ev).unwrap_or(Value::Null)))
    };
    let joined: Arc<Mutex<Joined>> = Arc::default();
    agent.inbox = Some({
        let (h, joined) = (h.clone(), joined.clone());
        Arc::new(move || {
            let again = joined.lock().unwrap().again.pop_front();
            let (text, images) = again.or_else(|| h.next_queued().map(|m| (m.text, m.images)))?;
            h.emit(h.user_event(&text, &images, None, true));
            let blocks = to_blocks(&images);
            joined.lock().unwrap().given.push((text.clone(), images));
            Some((text, blocks))
        })
    });
    let settings = turn_settings();
    agent.params = settings.params;
    // The user's system prompt, then the project's instructions and knowledge.
    let mut system = settings.system.clone();
    if let Some(ctx) = meta.project.as_deref().and_then(projects::context) {
        if !system.trim().is_empty() {
            system.push_str("\n\n");
        }
        system.push_str(&ctx);
    }
    let dropped = rewind_to.map(|idx| rewind(&mut agent, idx)).unwrap_or_default();
    let reverted = changes::note(&changes::chat_dir(id), &agent.turns, &agent.ctx.cwd);
    // Without tools the files don't matter.
    let copied = meta.branched.filter(|_| !agent.chat_mode).map(|b| changes::branch_note(&b.reverted, &agent.ctx.cwd)).unwrap_or_default();
    for note in [copied, reverted].iter().filter(|n| !n.is_empty()) {
        if !system.trim().is_empty() {
            system.push_str("\n\n");
        }
        system.push_str(note);
    }
    agent.set_user_system(&system);
    start_recording(h, &agent, id, &dropped);
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Image").trim();
    let stand_in = clip_chars(first, 60);
    agent.keep = Some({
        let (h, title) = (h.clone(), stand_in.clone());
        Arc::new(move |agent: &Agent| h.keep_copy(agent, &title))
    });
    // An agent has models of its own; the chat's only stands in for them.
    let ladder = if agent.role.is_none() { st.router().ladder(&agent.model) } else { Vec::new() };
    agent.climbing = !ladder.is_empty();
    sessions::works_with(h, &agent.ctx);
    let result = match ladder.is_empty() {
        true => agent.run_turn_with(text.to_string(), images).await,
        false => climb_up(h, &mut agent, &ladder, &system, text, images, &joined).await,
    };
    // The last model ended before it took these: they are the next messages.
    let left = std::mem::take(&mut joined.lock().unwrap().again);
    if !left.is_empty() {
        let mut q = h.queue();
        for (text, images) in left.into_iter().rev() {
            q.items.insert(0, Queued { id: crate::providers::new_id("q"), text, images, held: false });
        }
        drop(q);
        h.emit_queue();
    }
    let mut problem = None;
    let answer = match &result {
        Ok(t) => t.clone(),
        Err(e) => {
            agent.repair_after_interrupt();
            let message = explain(&agent, e);
            h.emit(json!({"type": "error", "message": message}));
            problem = Some(message);
            String::new()
        }
    };
    let files = stop_recording(h, &mut agent, &answer);
    // The meta is changed in place: the chat can be renamed, pinned or moved
    // while the turn runs.
    let untitled = {
        let mut meta = h.meta.lock().unwrap();
        let untitled = meta.title == NEW_TITLE;
        if untitled {
            meta.title = stand_in.clone();
        }
        meta.updated = now_ms();
        meta.model = agent.model.clone();
        untitled
    };
    // Before the title, which can take a while: the reply is safe from here on.
    let mut saved = h.persist_reply(&agent);
    if saved.is_ok() {
        unfinished::done(id);
    }
    sessions::changed(h, None);
    if untitled && result.is_ok() && settings.title_generation {
        if let Some(t) = generate_title(&agent, text, &answer, &h.cancel).await {
            let renamed = {
                let mut meta = h.meta.lock().unwrap();
                let ours = meta.title == stand_in;
                if ours {
                    meta.title = t;
                }
                ours
            };
            if renamed {
                saved = h.persist_reply(&agent);
                sessions::changed(h, None);
            }
        }
    }
    if h.is_deleted() {
        changes::forget(id);
    }
    if let Err(e) = saved {
        let message = format!("could not save chat: {e}");
        h.emit(json!({"type": "error", "message": message}));
        problem = Some(message);
    }
    let title = h.meta.lock().unwrap().title.clone();
    let todos = agent.ctx.todos.lock().unwrap().clone();
    let (usage, tps, context) = (agent.usage, agent.last_tps, context_view(&agent));
    let planned = !agent.chat_mode && agent.ctx.perms.planning();
    agent.sink = noop_sink();
    (agent.inbox, agent.keep) = (None, None);
    drop(agent);
    h.emit(json!({"type": "done", "usage": usage, "tps": tps, "title": title, "todos": todos, "context": context}));
    let stopped = h.cancel.load(Ordering::SeqCst);
    let how = match &problem {
        _ if stopped => sessions::How::Stopped,
        Some(_) => sessions::How::Error,
        None if planned => sessions::How::Plan,
        None => sessions::How::Done,
    };
    (result.is_ok() && !stopped, sessions::End { how, text: problem.unwrap_or(answer), files })
}

#[derive(Deserialize)]
struct LiveQuery {
    /// Go on in this turn, from its event `n`: the `follow` of the chat as it was loaded.
    turn: Option<String>,
    #[serde(default)]
    n: usize,
}

/// Follow the running turn (from its start), e.g. after the page was reloaded.
/// When the chat is idle the stream says so and ends. So it does when the turn asked for is
/// over ("moved"): the chat has changed since it was loaded.
async fn live(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Query(q): Query<LiveQuery>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let (stream, none) = match &q.turn {
        Some(turn) => (h.subscribe(Some((turn, q.n))), "moved"),
        None => (h.subscribe(None), "idle"),
    };
    sse(stream.unwrap_or_else(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = tx.send(Arc::new(json!({"type": none})));
        rx
    }))
}

/// A code fence longer than any run of backticks in `text`.
fn fence_for(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// `text` with the code block it ends in closed, so that what follows it in a
/// Markdown file is not code too.
fn close_fence(text: &str) -> String {
    let mut open: Option<(usize, char, usize)> = None; // indent, mark, length
    for line in text.lines() {
        let body = line.trim_start_matches(' ');
        let Some(mark @ ('`' | '~')) = body.chars().next() else { continue };
        let n = body.chars().take_while(|&c| c == mark).count();
        let (indent, rest) = (line.len() - body.len(), &body[n..]);
        if n < 3 || indent > 3 {
            continue;
        }
        match open {
            None if mark == '~' || !rest.contains('`') => open = Some((indent, mark, n)),
            Some((_, m, len)) if m == mark && n >= len && rest.trim().is_empty() => open = None,
            _ => {}
        }
    }
    match open {
        Some((indent, mark, n)) => format!("{}\n{}{}", text.trim_end(), " ".repeat(indent), mark.to_string().repeat(n)),
        None => text.to_string(),
    }
}

async fn export(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let meta = h.meta.lock().unwrap().clone();
    let messages = match h.agent.try_lock() {
        Ok(a) => a.messages.clone(),
        Err(_) => return err(StatusCode::CONFLICT, "wait for the current reply to finish"),
    };
    let mut md = format!("# {}\n\n_Model: {} · Folder: {}_\n\n", meta.title, meta.model, meta.cwd);
    for item in transcript(&messages, Vec::new(), &[]) {
        match item {
            Item::User { text, images, .. } => {
                md.push_str(&format!("## User\n\n{}\n\n", close_fence(&text)));
                if !images.is_empty() {
                    md.push_str(&format!("_({} image{} attached)_\n\n", images.len(), if images.len() == 1 { "" } else { "s" }));
                }
            }
            Item::Notice { text } => md.push_str(&format!("> {text}\n\n")),
            Item::Assistant { parts, .. } => {
                md.push_str("## Assistant\n\n");
                for p in parts {
                    match p {
                        Part::Notice { text } => md.push_str(&format!("> {text}\n\n")),
                        Part::Text { text } => md.push_str(&format!("{}\n\n", close_fence(&text))),
                        Part::Tool { summary, result, is_error, .. } => {
                            md.push_str(&format!("**{}** `{}`\n\n", if is_error { "✗" } else { "●" }, summary));
                            if let Some(r) = result {
                                let r = crate::tools::clip(&r, 4000);
                                let fence = fence_for(&r);
                                md.push_str(&format!("{fence}\n{r}\n{fence}\n\n"));
                            }
                        }
                    }
                }
            }
        }
    }
    let fname: String = meta.title.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    (
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{fname}.md\"")),
        ],
        md,
    )
        .into_response()
}

// ---------------------------------------------------------------- connections & settings

/// Held while webui.toml is changed, so two changes at once both count.
static SETTINGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// webui.toml, to change and write back. A file that can't be read is an error:
/// starting from an empty one would throw away every saved connection.
fn overrides() -> Result<toml::Table, Response> {
    config::read_overrides().map_err(|e| err(StatusCode::CONFLICT, without_quotes(format!("{e:#}"))))
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Does a key saved for one address belong at the other? Scheme, host and port
/// say which server it is; on this computer the port may change.
fn same_server(saved: &str, url: &str) -> bool {
    if saved.trim_end_matches('/') == url {
        return true;
    }
    let (Ok(a), Ok(b)) = (reqwest::Url::parse(saved), reqwest::Url::parse(url)) else { return false };
    let local = |u: &reqwest::Url| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    a.scheme() == b.scheme() && (local(&a) && local(&b) || a.host_str() == b.host_str() && a.port_or_known_default() == b.port_or_known_default())
}

/// A TOML error quotes the line it stopped at, which may hold a key: keep the
/// file, the line number and the reason.
fn without_quotes(e: String) -> String {
    let quoted = |l: &&str| l.trim_start().trim_start_matches(|c: char| c.is_ascii_digit()).trim_start().starts_with('|');
    e.lines().filter(|l| !quoted(l)).collect::<Vec<_>>().join("\n")
}

/// Save webui.toml and load the result. `note` goes before the reload's error.
async fn save_overrides(st: &Shared, t: &toml::Table, note: &str) -> Result<(), Response> {
    config::write_overrides(t).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    st.reload().await.map_err(|e| err(StatusCode::BAD_REQUEST, without_quotes(format!("{note}{e:#}"))))
}

async fn list_connections(State(st): State<Shared>) -> Response {
    let router = st.router();
    let overrides = config::read_overrides().unwrap_or_default();
    let ui_defined = overrides.get("providers").and_then(|p| p.as_table()).cloned().unwrap_or_default();
    let out: Vec<Value> = router
        .providers
        .iter()
        .map(|(name, p)| {
            json!({
                "name": name,
                "kind": match p.cfg.kind { config::ProviderKind::Openai => "openai", config::ProviderKind::Anthropic => "anthropic" },
                "base_url": p.cfg.base_url,
                "key_set": p.cfg.resolve_key().is_some(),
                "key_env": p.cfg.api_key_env,
                "models": p.cfg.models,
                "enabled": p.cfg.enabled,
                "edited_in_ui": ui_defined.contains_key(name),
            })
        })
        .collect();
    Json(out).into_response()
}

#[derive(Deserialize)]
struct ConnectionBody {
    kind: String,
    base_url: String,
    /// New key; omitted or empty keeps the current one.
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    models: Option<Vec<String>>,
}

async fn put_connection(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Json(b): Json<ConnectionBody>) -> Response {
    if !valid_name(&name) {
        return err(StatusCode::BAD_REQUEST, "name: letters, digits, - and _ only");
    }
    if b.kind != "openai" && b.kind != "anthropic" {
        return err(StatusCode::BAD_REQUEST, "kind must be openai or anthropic");
    }
    let url = b.base_url.trim().trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return err(StatusCode::BAD_REQUEST, "base URL must start with http:// or https://");
    }
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    // What is saved for one server is not for another one.
    let moved = st.config().providers.get(&name).filter(|c| !same_server(&c.base_url, url)).cloned();
    if moved.as_ref().is_some_and(|c| c.resolve_key().is_some()) && b.api_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
        return err(StatusCode::BAD_REQUEST, "not saved: the address is a different server, and the saved key is not for it. Type the key again (any word for a server without one)");
    }
    let providers = t.entry("providers").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(providers) = providers.as_table_mut() else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: providers is not a table");
    };
    let entry = providers.entry(name.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(entry) = entry.as_table_mut() else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: provider is not a table");
    };
    if let Some(old) = moved {
        let own = entry.remove("headers");
        let own = own.as_ref().and_then(|h| h.as_table());
        // Those of config.toml can't be taken away from here.
        if let Some(h) = old.headers.keys().find(|h| !own.is_some_and(|o| o.contains_key(h.as_str()))) {
            return err(StatusCode::BAD_REQUEST, format!("not saved: this connection sends the header {h}, which would go to the new server too. Add a new connection for that server, or change this one in config.toml"));
        }
    }
    entry.insert("kind".into(), toml::Value::String(b.kind));
    entry.insert("base_url".into(), toml::Value::String(url.to_string()));
    if let Some(k) = b.api_key.filter(|k| !k.trim().is_empty()) {
        entry.insert("api_key".into(), toml::Value::String(k.trim().to_string()));
    }
    if let Some(models) = b.models {
        let list: Vec<toml::Value> = models.into_iter().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).map(toml::Value::String).collect();
        entry.insert("models".into(), toml::Value::Array(list));
    }
    tri!(save_overrides(&st, &t, "saved, but the configuration is invalid: ").await);
    Json(json!({"ok": true})).into_response()
}

async fn delete_connection(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> Response {
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    let removed = t.get_mut("providers").and_then(|p| p.as_table_mut()).and_then(|p| p.remove(&name)).is_some();
    if !removed {
        return err(StatusCode::NOT_FOUND, "only connections added or edited in the web UI can be removed here");
    }
    if t.get("providers").and_then(|p| p.as_table()).is_some_and(|p| p.is_empty()) {
        t.remove("providers");
    }
    tri!(save_overrides(&st, &t, "").await);
    Json(json!({"ok": true})).into_response()
}

/// Whether a server answers, and the models it lists.
async fn try_connection(p: &crate::providers::Provider) -> Response {
    match tokio::time::timeout(Duration::from_secs(10), p.list_models()).await {
        Ok(Ok(models)) => Json(json!({"ok": true, "models": models})).into_response(),
        Ok(Err(e)) => Json(json!({"ok": false, "error": e.to_string()})).into_response(),
        Err(_) => Json(json!({"ok": false, "error": "timed out"})).into_response(),
    }
}

async fn test_connection(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> Response {
    let router = st.router();
    let Some(p) = router.providers.get(&name).cloned() else {
        return err(StatusCode::NOT_FOUND, "no such connection");
    };
    try_connection(&p).await
}

async fn get_settings(State(st): State<Shared>) -> Response {
    let cfg = st.config();
    Json(json!({"model": cfg.model, "fast_model": cfg.fast_model(), "backup_models": cfg.backup_models,
                "permission_mode": permissions::mode_name(&cfg.permissions.mode),
                "context_window": cfg.context_window, "context_windows": cfg.context_windows,
                "climb": climb_view(&cfg, &st.router())}))
    .into_response()
}

/// The models of Climb, each with the price that was set and the one Noesys knows.
fn climb_view(cfg: &config::Config, router: &Router) -> Vec<Value> {
    let view = |m: &String| json!({"model": m, "price": cfg.prices.get(m), "known": climb::known_price(router, m), "usable": router.canonical(m).is_ok()});
    cfg.climb.models.iter().map(view).collect()
}

/// A context smaller than this doesn't even hold the agent's instructions.
const MIN_CONTEXT: u64 = 2000;

#[derive(Deserialize)]
struct SettingsBody {
    /// Context size in tokens per model; null goes back to the normal size.
    /// Models that are not listed keep theirs.
    #[serde(default)]
    context_windows: std::collections::BTreeMap<String, Option<u64>>,
    model: Option<String>,
    fast_model: Option<String>,
    permission_mode: Option<String>,
    /// The models of Climb, cheapest first.
    climb: Option<Vec<String>>,
    /// Those that stand in for a chat's model, in this order.
    backup_models: Option<Vec<String>>,
    /// Dollars per million tokens per model; null goes back to the known price.
    #[serde(default)]
    prices: std::collections::BTreeMap<String, Option<climb::Price>>,
}

async fn put_settings(State(st): State<Shared>, Json(b): Json<SettingsBody>) -> Response {
    let router = st.router();
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    for (key, val) in [("model", &b.model), ("fast_model", &b.fast_model)] {
        if let Some(v) = val {
            if let Err(e) = router.canonical(v) {
                return err(StatusCode::BAD_REQUEST, e.to_string());
            }
            t.insert(key.into(), toml::Value::String(v.clone()));
        }
    }
    if let Some(p) = &b.permission_mode {
        if permissions::parse_mode(p).is_none() {
            return err(StatusCode::BAD_REQUEST, "permission_mode must be plan, ask, accept-edits or bypass");
        }
        let perms = t.entry("permissions").or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if let Some(perms) = perms.as_table_mut() {
            perms.insert("mode".into(), toml::Value::String(p.clone()));
        }
    }
    if !b.context_windows.is_empty() {
        let sizes = t.entry("context_windows").or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(sizes) = sizes.as_table_mut() else {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: context_windows is not a table");
        };
        for (model, size) in b.context_windows {
            match size {
                Some(n) if (MIN_CONTEXT..=100_000_000).contains(&n) => {
                    sizes.insert(model, toml::Value::Integer(n as i64));
                }
                Some(_) => return err(StatusCode::BAD_REQUEST, format!("the context size must be at least {MIN_CONTEXT} tokens")),
                None => {
                    sizes.remove(&model);
                }
            }
        }
        if sizes.is_empty() {
            t.remove("context_windows");
        }
    }
    if let Some(models) = b.backup_models {
        tri!(agents::check_models(&router, &models, &st.config().backup_models));
        t.insert("backup_models".into(), toml::Value::Array(models.into_iter().map(toml::Value::String).collect()));
    }
    if let Some(models) = b.climb {
        for (i, m) in models.iter().enumerate() {
            if m.trim() == climb::NAME || models[..i].contains(m) {
                return err(StatusCode::BAD_REQUEST, format!("{m} can't be added to Climb twice or as itself"));
            }
            if let Err(e) = router.canonical(m) {
                // One that stopped working may stay, or nothing else could be changed.
                if !st.config().climb.models.contains(m) {
                    return err(StatusCode::BAD_REQUEST, e.to_string());
                }
            }
        }
        if models.len() > climb::MAX_MODELS {
            return err(StatusCode::BAD_REQUEST, format!("Climb takes at most {} models", climb::MAX_MODELS));
        }
        if models.is_empty() && st.config().model == climb::NAME {
            return err(StatusCode::CONFLICT, "Climb is the default model: choose another one first");
        }
        let list = models.into_iter().map(toml::Value::String).collect();
        t.insert("climb".into(), toml::Value::Table(toml::Table::from_iter([("models".to_string(), toml::Value::Array(list))])));
    }
    if !b.prices.is_empty() {
        let prices = t.entry("prices").or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(prices) = prices.as_table_mut() else {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: prices is not a table");
        };
        for (model, price) in b.prices {
            match price {
                Some(p) if p.valid() => {
                    let value = toml::Value::try_from(p).expect("a price is a table");
                    prices.insert(model, value);
                }
                Some(_) => return err(StatusCode::BAD_REQUEST, "a price must be a number of dollars, 0 or more"),
                None => {
                    prices.remove(&model);
                }
            }
        }
        if prices.is_empty() {
            t.remove("prices");
        }
    }
    tri!(save_overrides(&st, &t, "").await);
    get_settings(State(st)).await
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

/// Turn a connection on or off. Works for connections from config.toml too: the
/// override only sets `enabled` in webui.toml and the layers are merged.
async fn set_connection_enabled(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Json(b): Json<EnabledBody>) -> Response {
    if !st.router().providers.contains_key(&name) {
        return err(StatusCode::NOT_FOUND, "no such connection");
    }
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    let providers = t.entry("providers").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(entry) = providers
        .as_table_mut()
        .map(|p| p.entry(name.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new())))
        .and_then(|e| e.as_table_mut())
    else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: unexpected layout");
    };
    if b.enabled {
        entry.remove("enabled");
    } else {
        entry.insert("enabled".into(), toml::Value::Boolean(false));
    }
    // Drop an override that no longer says anything.
    if entry.is_empty() {
        if let Some(p) = t.get_mut("providers").and_then(|p| p.as_table_mut()) {
            p.remove(&name);
            if p.is_empty() {
                t.remove("providers");
            }
        }
    }
    tri!(save_overrides(&st, &t, "").await);
    // config.toml itself turns it off: only saying the opposite here helps.
    if b.enabled && st.router().providers.get(&name).is_some_and(|p| !p.cfg.enabled) {
        let table = || toml::Value::Table(toml::Table::new());
        let providers = t.entry("providers").or_insert_with(table).as_table_mut();
        if let Some(entry) = providers.and_then(|p| p.entry(name).or_insert_with(table).as_table_mut()) {
            entry.insert("enabled".into(), toml::Value::Boolean(true));
        }
        tri!(save_overrides(&st, &t, "").await);
    }
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct VerifyBody {
    /// Existing connection to start from (keeps its key and headers).
    #[serde(default)]
    name: Option<String>,
    kind: String,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// Check a URL and key before saving, by listing the server's models.
async fn verify_connection(State(st): State<Shared>, Json(b): Json<VerifyBody>) -> Response {
    let url = b.base_url.trim().trim_end_matches('/').to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return err(StatusCode::BAD_REQUEST, "base URL must start with http:// or https://");
    }
    let router = st.router();
    let existing = b.name.as_deref().and_then(|n| router.providers.get(n)).map(|p| p.cfg.clone());
    let fresh = json!({"kind": b.kind, "base_url": url});
    let mut cfg: config::ProviderConfig = match existing {
        Some(c) => c,
        None => match serde_json::from_value(fresh.clone()) {
            Ok(c) => c,
            Err(_) => return err(StatusCode::BAD_REQUEST, "kind must be openai or anthropic"),
        },
    };
    let Ok(kind) = serde_json::from_value::<config::ProviderKind>(fresh["kind"].clone()) else {
        return err(StatusCode::BAD_REQUEST, "kind must be openai or anthropic");
    };
    let typed = b.api_key.filter(|k| !k.trim().is_empty());
    // What is saved for one server is not sent to another one.
    if !same_server(&cfg.base_url, &url) {
        if typed.is_none() && cfg.resolve_key().is_some() {
            return Json(json!({"ok": false, "error": "the saved key was not sent, because the address is a different server: type the key again to test it"})).into_response();
        }
        (cfg.api_key, cfg.api_key_env) = (None, None);
        cfg.headers.clear();
    }
    cfg.kind = kind;
    cfg.base_url = url;
    if let Some(k) = typed {
        cfg.api_key = Some(k.trim().to_string());
    }
    let name = b.name.unwrap_or_else(|| "verify".into());
    match crate::providers::Provider::new(&name, cfg) {
        Ok(p) => try_connection(&p).await,
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

// ---------------------------------------------------------------- bulk chat actions

/// All chats (archived included) as one JSON array, in the format import takes.
async fn export_all() -> Response {
    let mut chats: Vec<Value> = Vec::new();
    each_chat_file(|_, data| {
        if let Ok(v) = serde_json::from_slice::<Value>(data) {
            chats.push(v);
        }
    });
    let name = format!("noesys-chats-{}.json", chrono::Local::now().format("%Y-%m-%d"));
    (
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        ],
        Value::Array(chats).to_string(),
    )
        .into_response()
}

/// An imported file can come from anyone: it can make its chat ask more often than
/// the user's other chats do, not less.
fn imported_mode(mode: &str, cfg: &config::Config) -> String {
    let own = &cfg.permissions.mode;
    match permissions::parse_mode(mode) {
        Some(m) if m <= *own => mode.to_string(),
        _ => permissions::mode_name(own).to_string(),
    }
}

/// The folder of an imported chat, if this computer has it. A network path is not
/// even looked at: Windows would sign in to the server that the file names.
fn imported_dir(cwd: &str) -> Option<String> {
    use std::path::{Component, Path, Prefix};
    let path = Path::new(cwd.trim());
    let local = match path.components().next()? {
        Component::Prefix(p) => matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => true,
    };
    if !local || !path.is_absolute() {
        return None;
    }
    check_dir(cwd).ok()
}

/// Import chats exported by noesys (an array, or {"chats": [...]}). Each gets a
/// new id, so importing twice makes copies rather than overwriting.
async fn import_chats(State(st): State<Shared>, Json(v): Json<Value>) -> Response {
    let list = match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("chats") {
            Some(Value::Array(a)) => a,
            _ => return err(StatusCode::BAD_REQUEST, "expected a list of chats"),
        },
        _ => return err(StatusCode::BAD_REQUEST, "expected a list of chats"),
    };
    let cfg = st.config();
    let (mut imported, mut skipped) = (0usize, 0usize);
    for item in list {
        let Ok(mut f) = serde_json::from_value::<ChatFile>(item) else {
            skipped += 1;
            continue;
        };
        f.meta.id = crate::providers::new_id("c");
        f.turns.clear(); // the copies behind them belong to the original chat
        f.meta.title = clip_chars(f.meta.title.trim(), 120);
        if f.meta.title.is_empty() {
            f.meta.title = "Imported chat".into();
        }
        if f.meta.mode != "chat" {
            f.meta.mode = "agent".into();
        }
        f.meta.permission_mode = imported_mode(&f.meta.permission_mode, &cfg);
        f.meta.cwd = imported_dir(&f.meta.cwd).unwrap_or_else(|| st.cwd.display().to_string());
        if f.meta.project.as_deref().is_some_and(|p| projects::load(p).is_none()) {
            f.meta.project = None;
        }
        if f.meta.project.is_none() && f.meta.mode != "chat" {
            f.meta.project = projects::of_folder(&f.meta.cwd);
        }
        match write_chat(&f) {
            Ok(()) => imported += 1,
            Err(_) => skipped += 1,
        }
    }
    Json(json!({"imported": imported, "skipped": skipped})).into_response()
}

#[derive(Deserialize)]
struct BulkBody {
    /// "archive_all", "unarchive_all" or "delete_all".
    action: String,
}

async fn bulk_chats(State(st): State<Shared>, Json(b): Json<BulkBody>) -> Response {
    let archive = match b.action.as_str() {
        "archive_all" => Some(true),
        "unarchive_all" => Some(false),
        "delete_all" => None,
        _ => return err(StatusCode::BAD_REQUEST, "action must be archive_all, unarchive_all or delete_all"),
    };
    let mut chats = st.chats.lock().await;
    let mut count = 0usize;
    match archive {
        None => {
            let loaded: Vec<_> = chats.drain().collect();
            let mut ids = Vec::new();
            each_chat_file(|p, _| {
                count += 1;
                ids.extend(p.file_stem().and_then(|s| s.to_str()).map(String::from));
            });
            for (id, h) in loaded {
                h.erase(&id);
            }
            each_chat_file(|p, _| {
                let _ = std::fs::remove_file(p);
            });
            // Projects in the trash keep what they need.
            let mut trashed = false;
            projects::trash::each_chat(|_| trashed = true);
            if trashed {
                let images = std::fs::read_dir(crate::images::images_dir()).into_iter().flatten().flatten();
                delete_unused_images(images.filter_map(|e| e.file_name().into_string().ok()).collect());
                ids.iter().for_each(|id| changes::forget(id));
            } else {
                let _ = std::fs::remove_dir_all(crate::images::images_dir());
                changes::forget_all();
            }
            crate::checkpoint::forget_all();
            sessions::recheck();
        }
        Some(flag) => {
            // Loaded chats save their in-memory meta later, so update it too.
            for h in chats.values() {
                h.meta.lock().unwrap().archived = flag;
            }
            each_chat_file(|p, data| {
                let Ok(mut f) = serde_json::from_slice::<ChatFile>(data) else { return };
                if f.meta.archived == flag {
                    return;
                }
                f.meta.archived = flag;
                let saved = match chats.get(&f.meta.id) {
                    // Loaded: a turn may be saving it right now.
                    Some(h) => h.persist(None).is_ok(),
                    None => serde_json::to_vec(&f).ok().and_then(|d| config::write_file(p, d).ok()).is_some(),
                };
                if saved {
                    count += 1;
                }
            });
            sessions::recheck();
        }
    }
    Json(json!({"ok": true, "count": count})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Noesys of its own, for tests with chats. Its models are never asked.
    pub fn state() -> Shared {
        let cfg: config::Config = toml::from_str(config::SAMPLE_CONFIG).unwrap();
        let router = Arc::new(Router::from_config(&cfg).unwrap());
        Arc::new(AppState {
            config: std::sync::RwLock::new(Arc::new(cfg)),
            router: Arc::new(std::sync::RwLock::new(router)),
            cwd: std::env::temp_dir(),
            explicit_config: None,
            chats: Default::default(),
            pending: Default::default(),
        })
    }

    #[tokio::test]
    async fn every_answered_message_is_a_turn_with_an_id_of_its_own() {
        let like = CreateBody { mode: Some("chat".into()), ..Default::default() };
        let h = new_chat(&state(), like, "A test".into()).await.unwrap();
        let follow = |has: fn(&LiveTurn) -> usize| h.now(has).1.map(|v| (v["turn"].as_str().unwrap().to_string(), v["n"].as_u64().unwrap()));
        let texts = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Arc<Value>>| {
            let events = std::iter::from_fn(|| rx.try_recv().ok());
            events.map(|e| e["text"].as_str().or(e["type"].as_str()).unwrap().to_string()).collect::<Vec<_>>()
        };
        assert!(h.subscribe(None).is_none() && follow(|l| l.in_chat).is_none());

        let guard = TurnGuard::new(h.clone());
        let one = h.begin_turn("one", &[], None, false);
        let mut page = h.subscribe(None).unwrap();
        h.emit(json!({"type": "text", "text": "first answer"}));
        // Not saved yet: whoever loads the chat needs all of it.
        assert_eq!(follow(|l| l.in_chat), Some((one.clone(), 0)));
        {
            let mut agent = h.agent.lock().await;
            agent.messages = vec![Message::user_text("one"), Message::assistant_text("first answer")];
            h.persist_reply(&agent).unwrap();
        }
        // Saved: the chat has these two, so only the rest is new.
        for has in [|l: &LiveTurn| l.in_chat, |l: &LiveTurn| l.in_file] {
            assert_eq!(follow(has), Some((one.clone(), 2)));
        }
        h.emit(json!({"type": "done"}));
        assert_eq!(texts(&mut h.subscribe(Some((&one, 2))).unwrap()), ["done"]);
        assert_eq!(texts(&mut h.subscribe(None).unwrap()), ["one", "first answer", "done"]);

        // The next message: the page that listens goes on listening.
        let two = h.begin_turn("two", &[], None, true);
        assert_ne!(one, two);
        assert_eq!(follow(|l| l.in_file), Some((two.clone(), 0)));
        assert_eq!(texts(&mut page), ["one", "first answer", "done", "two"]);
        assert_eq!(texts(&mut h.subscribe(None).unwrap()), ["two"]);
        assert!(h.subscribe(Some((&one, 2))).is_none(), "that turn is over");
        assert!(h.subscribe(Some((&two, 9))).is_none(), "there is no such event");
        drop(guard);
        assert!(follow(|l| l.in_chat).is_none() && !h.busy.load(Ordering::SeqCst));
        assert!(matches!(page.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)), "the stream ends with the reply");
        h.erase(&h.id);
    }

    fn call(id: &str) -> Message {
        Message { role: Role::Assistant, content: vec![Block::ToolUse { id: id.into(), name: "Read".into(), input: json!({}) }] }
    }

    fn results(id: &str, question: Option<&str>) -> Message {
        let mut content = vec![Block::ToolResult { tool_use_id: id.into(), content: "r".into(), is_error: false, images: Vec::new() }];
        content.extend(question.map(|text| Block::Text { text: text.into() }));
        Message { role: Role::User, content }
    }

    /// The parts of the copy, one letter per block: t(ext), c(all), r(esult).
    fn copy(messages: &[Message], index: usize) -> Option<String> {
        let letter = |b: &Block| match b {
            Block::ToolUse { .. } => 'c',
            Block::ToolResult { .. } => 'r',
            _ => 't',
        };
        let copied = branch_messages(messages, Some(index))?;
        Some(copied.iter().map(|m| m.content.iter().map(letter).collect::<String>()).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn a_branch_ends_after_a_whole_message_or_reply() {
        let chat = [
            Message::user_text("one"),
            call("a"),
            results("a", None),
            Message::assistant_text("done"),
            Message::user_text("two"),
            call("b"),
            results("b", Some("three")), // the reply was stopped, or given this message while it ran
            call("c"),
            results("c", None),
        ];
        let copies: Vec<_> = (0..=chat.len()).map(|i| copy(&chat, i)).collect();
        let copies: Vec<_> = copies.iter().map(|c| c.as_deref().unwrap_or("-")).collect();
        assert_eq!(
            copies,
            ["t", "-", "-", "t c r t", "t c r t t", "t c r t t c r", "t c r t t c rt", "t c r t t c rt c r", "-", "-"],
            "in the middle of a reply there is nothing to branch from"
        );
        assert_eq!(branch_messages(&chat, None).unwrap().len(), chat.len());
    }

    #[test]
    fn a_branch_cannot_end_at_the_summary() {
        let chat = [Message::user_text(format!("{COMPACT_MARKER}\n\nx")), Message::assistant_text("Understood."), Message::user_text("go on")];
        assert_eq!((0..3).map(|i| copy(&chat, i).is_some()).collect::<Vec<_>>(), [false, false, true]);
    }

    #[test]
    fn an_imported_chat_brings_no_permissions_along() {
        let mut cfg: config::Config = toml::from_str(config::SAMPLE_CONFIG).unwrap();
        let mut modes = |own: &str| {
            cfg.permissions.mode = permissions::parse_mode(own).unwrap();
            ["plan", "ask", "accept-edits", "bypass", "?"].map(|m| imported_mode(m, &cfg))
        };
        assert_eq!(modes("plan"), ["plan"; 5]);
        assert_eq!(modes("ask"), ["plan", "ask", "ask", "ask", "ask"]);
        assert_eq!(modes("accept-edits"), ["plan", "ask", "accept-edits", "accept-edits", "accept-edits"]);
        assert_eq!(modes("bypass"), ["plan", "ask", "accept-edits", "bypass", "bypass"]);
    }

    #[test]
    fn an_imported_chat_works_in_a_folder_of_this_computer() {
        let here = check_dir(&std::env::temp_dir().display().to_string()).unwrap();
        assert_eq!(imported_dir(&here), Some(here.clone()));
        for other in ["", ".", "C:", r"\\127.0.0.1\C$", "//127.0.0.1/C$", r"\\?\UNC\127.0.0.1\C$", r"\\.\C:\", r"C:\not\here"] {
            assert_eq!(imported_dir(other), None, "{other}");
        }
    }

    #[test]
    fn a_saved_key_stays_with_its_server() {
        let saved = "https://api.example.com/v1";
        assert!(same_server(saved, "https://api.example.com/v2"));
        assert!(same_server(saved, "https://API.example.com:443/v1"));
        for other in ["http://api.example.com/v1", "https://example.com/v1", "https://api.example.com:8443/v1", "https://api.example.com.evil.test/v1"] {
            assert!(!same_server(saved, other), "{other}");
        }
        assert!(same_server("http://127.0.0.1:11434/v1", "http://localhost:8080/v1"));
        assert!(!same_server("http://127.0.0.1:11434/v1", "http://192.168.0.2:11434/v1"));
    }

    #[test]
    fn a_toml_error_does_not_repeat_the_line() {
        let e = toml::from_str::<toml::Table>("a = 1\napi_key = \"sk-secret\n").unwrap_err();
        let shown = without_quotes(format!("webui.toml is not valid TOML: {e}"));
        assert!(!shown.contains("sk-secret"), "{shown}");
        assert!(shown.contains("webui.toml") && shown.contains("line 2") && shown.lines().count() > 1, "{shown}");
    }

    #[test]
    fn a_code_block_left_open_is_closed() {
        assert_eq!(close_fence("a\n```rs\nfn f() {"), "a\n```rs\nfn f() {\n```");
        assert_eq!(close_fence("1. x\n  ~~~~\n  ~~~\n"), "1. x\n  ~~~~\n  ~~~\n  ~~~~");
        for closed in ["```\nx\n```", "````md\n```\n````", "say ``` to start", "```inline``` code"] {
            assert_eq!(close_fence(closed), closed);
        }
    }

    #[test]
    fn branch_titles() {
        assert_eq!(branch_title("Fix it", true), "Fix it (branch)");
        assert_eq!(branch_title("Fix it (branch)", true), "Fix it (branch)");
        assert_eq!(branch_title("Fix it (branch)", false), "Fix it (copy)");
        assert_eq!(branch_title(NEW_TITLE, false), NEW_TITLE);
        assert!(branch_title(&"é".repeat(120), true).chars().count() <= 120);
    }
}
