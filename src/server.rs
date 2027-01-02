//! `noesys serve`: the web UI (/, /api) plus an OpenAI-compatible gateway (/v1).
//! Point Open WebUI or any OpenAI client at http://127.0.0.1:4141/v1 and every
//! configured provider, alias and fallback chain is available as one connection.

use crate::config::Config;
use crate::permissions::PendingMap;
use crate::router::Router;
use crate::spending;
use crate::tools::RouterHandle;
use crate::types::{Block, Event, Message, Request, Role, StopReason};
use crate::webui;
use axum::extract::{Request as HttpRequest, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::sse::{Event as SseEvent, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_stream::StreamExt;

pub struct AppState {
    pub config: RwLock<Arc<Config>>,
    pub router: RouterHandle,
    /// Directory `noesys serve` started in: default workspace for new chats.
    pub cwd: PathBuf,
    pub explicit_config: Option<PathBuf>,
    pub chats: tokio::sync::Mutex<HashMap<String, Arc<webui::ChatHandle>>>,
    pub pending: PendingMap,
}

impl AppState {
    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap().clone()
    }
    pub fn router(&self) -> Arc<Router> {
        self.router.read().unwrap().clone()
    }
    /// Re-read config files and rebuild the router (after the UI edits them).
    pub async fn reload(&self) -> anyhow::Result<()> {
        let mut cfg = Config::load(&self.cwd, self.explicit_config.as_deref())?;
        // Keep CLI-level serve settings.
        cfg.serve = self.config().serve.clone();
        let mut router = Router::from_config(&cfg)?;
        router.inherit(&self.router());
        // The edit may have turned off the connection the default model lives
        // on; point it at one that is still on (or, failing that, one the
        // account can actually use).
        if router.canonical(&cfg.model).is_err() {
            if let Some(m) = router.instead(&cfg.backup_models, std::time::Duration::from_secs(5)).await {
                cfg.model = m;
            }
        }
        if router.canonical(cfg.fast_model()).is_err() {
            cfg.fast_model = None;
        }
        *self.router.write().unwrap() = Arc::new(router);
        *self.config.write().unwrap() = Arc::new(cfg);
        Ok(())
    }
}

pub type Shared = Arc<AppState>;

pub fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": {"message": msg.into(), "type": "noesys_error"}}))).into_response()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Did the page that sent this come from a loopback address, so from this computer?
pub fn asked_locally(headers: &HeaderMap) -> bool {
    let host = headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = match host.split_once(']') {
        Some((v6, _)) => format!("{v6}]"),
        None => host.split(':').next().unwrap_or("").to_string(),
    };
    is_loopback_host(&name)
}

/// Did a page of another site send this request? Browsers let any page POST to
/// 127.0.0.1 without reading the answer, which is enough to change settings,
/// restore a backup or start a turn. Programs send neither header.
fn cross_site(headers: &HeaderMap) -> bool {
    let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    if let Some(site) = get("sec-fetch-site") {
        return !matches!(site, "same-origin" | "none");
    }
    // Plain http:// on a LAN address: only Origin is sent.
    match get("origin") {
        Some(origin) => origin.split_once("://").map(|(_, h)| h) != get("host"),
        None => false,
    }
}

/// Protects /api and /v1:
/// - when bound to loopback, rejects requests whose Host header isn't a
///   loopback name (blocks DNS-rebinding pages from driving the agent);
/// - rejects requests sent by pages of other sites;
/// - when serve.api_key is set, requires `Authorization: Bearer <key>`.
async fn guard(State(st): State<Shared>, req: HttpRequest, next: Next) -> Response {
    let cfg = st.config();
    if is_loopback_host(&cfg.serve.host) && !asked_locally(req.headers()) {
        return err(StatusCode::FORBIDDEN, "host not allowed");
    }
    let path = req.uri().path();
    let protected = path.starts_with("/api/") || path.starts_with("/v1/");
    if protected && cross_site(req.headers()) {
        return err(StatusCode::FORBIDDEN, "requests from other sites are not allowed");
    }
    if protected && path != "/api/info" {
        if let Some(key) = &cfg.serve.api_key {
            let ok = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim_start_matches("Bearer ").trim() == key)
                .unwrap_or(false);
            if !ok {
                return err(StatusCode::UNAUTHORIZED, "invalid api key");
            }
        }
    }
    next.run(req).await
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

async fn models(State(st): State<Shared>) -> Response {
    let router = st.router();
    let mut data = Vec::new();
    for (alias, target) in &router.aliases {
        let owner = target.split('/').next().unwrap_or("noesys");
        if router.providers.get(owner).is_some_and(|p| p.cfg.enabled) {
            data.push(json!({"id": alias, "object": "model", "created": 0, "owned_by": format!("noesys:{target}")}));
        }
    }
    for (name, p) in router.providers.iter().filter(|(_, p)| p.cfg.enabled) {
        for m in &p.cfg.models {
            data.push(json!({"id": format!("{name}/{m}"), "object": "model", "created": 0, "owned_by": name}));
        }
    }
    Json(json!({"object": "list", "data": data})).into_response()
}

/// OpenAI message content can be a string or an array of parts.
fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Images in OpenAI `image_url` parts given as data: URLs (remote URLs are not fetched).
fn content_images(v: &Value) -> Vec<Block> {
    let Value::Array(parts) = v else { return Vec::new() };
    parts
        .iter()
        .filter(|p| p["type"] == "image_url")
        .filter_map(|p| p["image_url"]["url"].as_str().or_else(|| p["image_url"].as_str()))
        .filter_map(crate::images::parse_data_url)
        .map(|(media_type, data)| Block::Image { media_type, data })
        .collect()
}

fn parse_messages(body: &Value) -> (String, Vec<Message>) {
    let mut system = Vec::new();
    let mut out: Vec<Message> = Vec::new();
    for m in body["messages"].as_array().into_iter().flatten() {
        let text = content_text(&m["content"]);
        let role = match m["role"].as_str().unwrap_or("user") {
            "system" | "developer" => {
                system.push(text);
                continue;
            }
            "assistant" => Role::Assistant,
            _ => Role::User,
        };
        let mut blocks = if role == Role::User { content_images(&m["content"]) } else { Vec::new() };
        if !text.is_empty() {
            blocks.push(Block::Text { text });
        }
        if blocks.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.role == role => last.content.extend(blocks),
            _ => out.push(Message { role, content: blocks }),
        }
    }
    (system.join("\n\n"), out)
}

fn finish_reason(s: &StopReason) -> &'static str {
    match s {
        StopReason::MaxTokens => "length",
        StopReason::Refusal(_) => "content_filter",
        StopReason::ToolUse => "tool_calls",
        _ => "stop",
    }
}

async fn chat(State(st): State<Shared>, _headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let cfg = st.config();
    let router = st.router();
    let model = body["model"].as_str().unwrap_or(&cfg.model).to_string();
    if let Err(e) = router.canonical(&model) {
        return err(StatusCode::NOT_FOUND, e.to_string());
    }
    let (system, messages) = parse_messages(&body);
    if messages.is_empty() {
        return err(StatusCode::BAD_REQUEST, "no messages");
    }
    let max_tokens = body["max_tokens"]
        .as_u64()
        .or_else(|| body["max_completion_tokens"].as_u64())
        .map(|v| v as u32)
        .unwrap_or(cfg.max_tokens);
    // Writing to the cache costs extra, so only for a conversation that goes on.
    let cache = messages.iter().any(|m| m.role == Role::Assistant);
    let id = crate::providers::new_id("chatcmpl");
    let created = now();

    if !body["stream"].as_bool().unwrap_or(false) {
        let cancel = AtomicBool::new(false);
        let req = Request { system: &system, messages: &messages, tools: &[], max_tokens, params: None, cache };
        return match spending::scope("api", router.complete(&model, &req, &mut |_| {}, &cancel)).await {
            Ok(c) => {
                let text: String = Message { role: Role::Assistant, content: c.blocks }.text();
                Json(json!({
                    "id": id, "object": "chat.completion", "created": created, "model": model,
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
                                 "finish_reason": finish_reason(&c.stop)}],
                    "usage": {"prompt_tokens": c.usage.input_tokens, "completion_tokens": c.usage.output_tokens,
                              "total_tokens": c.usage.input_tokens + c.usage.output_tokens},
                    "system_fingerprint": c.served_by,
                }))
                .into_response()
            }
            Err(e) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
        };
    }

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let model_c = model.clone();
    tokio::spawn(async move {
        let chunk = |delta: Value, finish: Value| {
            json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": model_c,
                   "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        };
        let _ = tx.send(chunk(json!({"role": "assistant", "content": ""}), Value::Null));
        let cancel = AtomicBool::new(false);
        let req = Request { system: &system, messages: &messages, tools: &[], max_tokens, params: None, cache };
        let tx2 = tx.clone();
        let chunk2 = chunk;
        let cut = &cancel;
        let mut on = move |ev: Event<'_>| match ev {
            Event::Text(t) => {
                let _ = tx2.send(chunk2(json!({"content": t}), Value::Null));
            }
            Event::Thinking(t) => {
                let _ = tx2.send(chunk2(json!({"reasoning_content": t}), Value::Null));
            }
            // What the client already has can't be taken back, so a second
            // attempt would repeat it: end with an error instead.
            Event::Restart => cut.store(true, Ordering::Relaxed),
            _ => {}
        };
        let result = tokio::select! {
            r = spending::scope("api", router.complete(&model_c, &req, &mut on, &cancel)) => r,
            _ = tx.closed() => return, // the client went away: stop the model too
        };
        match result {
            Err(_) if cancel.load(Ordering::Relaxed) => {
                let _ = tx.send(json!({"error": {"message": "the provider's reply was cut off"}}));
            }
            Ok(c) => {
                let _ = tx.send(chunk(json!({}), json!(finish_reason(&c.stop))));
            }
            Err(e) => {
                let _ = tx.send(json!({"error": {"message": format!("{e:#}")}}));
            }
        }
    });
    let stream = UnboundedReceiverStream::new(rx)
        .map(|v| Ok::<_, Infallible>(SseEvent::default().data(v.to_string())))
        .chain(tokio_stream::once(Ok(SseEvent::default().data("[DONE]"))));
    Sse::new(stream).into_response()
}

pub async fn serve(config: Arc<Config>, router: Arc<Router>, cwd: PathBuf, explicit_config: Option<PathBuf>) -> anyhow::Result<()> {
    let host = &config.serve.host;
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", config.serve.port) // IPv6
    } else {
        format!("{host}:{}", config.serve.port)
    };
    let app = build_app(config.clone(), router, cwd, explicit_config);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let shown = if config.serve.host == "0.0.0.0" { format!("127.0.0.1:{}", config.serve.port) } else { addr.clone() };
    println!("noesys web UI:     http://{shown}/");
    println!("OpenAI-compatible: http://{shown}/v1   (default model: {})", config.model);
    if config.serve.api_key.is_none() && !is_loopback_host(&config.serve.host) {
        println!("WARNING: listening on {} without serve.api_key - anyone on the network can run tools on this machine", config.serve.host);
    }
    let page = format!("http://{shown}/");
    crate::planner::reminders::on_click(move |to| crate::desktop::open_external(&format!("{page}{to}")));
    crate::planner::reminders::start();
    // At once, and not when the next one is there too: what is typed in a terminal comes back in small parts.
    axum::serve(listener, app).tcp_nodelay(true).await?;
    Ok(())
}

/// The web UI and the /v1 gateway, ready to serve on any listener.
pub fn build_app(config: Arc<Config>, router: Arc<Router>, cwd: PathBuf, explicit_config: Option<PathBuf>) -> axum::Router {
    if !cfg!(test) {
        crate::terminal::offer();
        webui::recover(); // before anyone looks at the chats
        webui::adopt_chats();
        std::thread::spawn(|| {
            crate::changes::prune();
            crate::checkpoint::prune();
            crate::proof::prune();
        });
    }
    let state = Arc::new(AppState {
        config: RwLock::new(config.clone()),
        router: Arc::new(RwLock::new(router)),
        cwd,
        explicit_config,
        chats: tokio::sync::Mutex::new(HashMap::new()),
        pending: Arc::new(Mutex::new(HashMap::new())),
    });
    axum::Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .route("/health", get(|| async { Json(json!({"status": "ok", "app": "noesys"})) }))
        .merge(webui::routes())
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_of_other_sites_are_recognised() {
        let h = |pairs: &[(&'static str, &'static str)]| pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect::<HeaderMap>();
        let host = ("host", "127.0.0.1:4141");
        for (name, local) in [("127.0.0.1:4141", true), ("localhost", true), ("[::1]:4141", true), ("192.168.1.5:4141", false), ("127.0.0.1.evil.example", false), ("[::2]:4141", false), ("", false)] {
            assert_eq!(asked_locally(&h(&[("host", name)])), local, "{name}");
        }
        assert!(!cross_site(&h(&[host])));
        assert!(!cross_site(&h(&[host, ("origin", "http://127.0.0.1:4141")])));
        assert!(!cross_site(&h(&[host, ("sec-fetch-site", "same-origin")])));
        assert!(!cross_site(&h(&[host, ("sec-fetch-site", "none")])));
        // Behind a reverse proxy that rewrites Host.
        assert!(!cross_site(&h(&[host, ("origin", "https://noesys.example"), ("sec-fetch-site", "same-origin")])));
        assert!(cross_site(&h(&[host, ("origin", "https://evil.example")])));
        assert!(cross_site(&h(&[host, ("origin", "http://127.0.0.1:8000")])));
        assert!(cross_site(&h(&[host, ("origin", "null")])));
        assert!(cross_site(&h(&[host, ("sec-fetch-site", "cross-site")])));
        assert!(cross_site(&h(&[host, ("sec-fetch-site", "same-site")])));
    }
}
