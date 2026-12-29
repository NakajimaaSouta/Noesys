//! MCP (Model Context Protocol) client. Noesys connects to the servers listed in
//! ~/.noesys/mcp.json (the `mcpServers` format of Claude Desktop and Claude Code)
//! and offers their tools to the agent as `mcp__<server>__<tool>`.
//!
//! Transports: stdio (a local program speaking newline-delimited JSON-RPC) and
//! Streamable HTTP (JSON-RPC POSTs answered with JSON or an SSE stream).

use crate::providers::sse::Decoder;
use crate::images::MAX_PER_RESULT;
use crate::tools::{clip, ProcessTree, ToolOutput};
use crate::types::ToolSpec;
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

const PROTOCOL_VERSION: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_RESULT_CHARS: usize = 50_000;

// ---------------------------------------------------------------- config

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerConfig {
    /// "stdio" or "http" ("streamable-http" and "sse" are read as http). Optional:
    /// a `url` means http, a `command` means stdio.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// Tools of this server the agent doesn't get.
    #[serde(rename = "disabledTools", default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
    /// Fields other apps put here; kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ServerConfig {
    pub fn is_http(&self) -> bool {
        self.url.is_some() || matches!(self.kind.as_deref(), Some("http" | "streamable-http" | "sse"))
    }

    pub fn check(&self) -> Result<()> {
        if self.is_http() {
            let url = self.url.as_deref().unwrap_or("").trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                bail!("give the server's URL (http:// or https://)");
            }
        } else if self.command.as_deref().unwrap_or("").trim().is_empty() {
            bail!("give the command that starts the server");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct McpFile {
    #[serde(rename = "mcpServers", default)]
    pub servers: BTreeMap<String, ServerConfig>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub fn config_path() -> PathBuf {
    crate::config::home_dir().join("mcp.json")
}

/// The file's servers; none when it doesn't exist. A file that can't be read is
/// an error, so it is never overwritten with an empty one.
pub fn load_config() -> Result<McpFile> {
    let p = config_path();
    if !p.exists() {
        return Ok(McpFile::default());
    }
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    // Notepad and PowerShell put a byte order mark in front.
    serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("{} is not valid; fix it first", p.display()))
}

pub fn save_config(f: &McpFile) -> Result<()> {
    crate::config::write_file(&config_path(), serde_json::to_vec_pretty(f)?)
}

pub fn valid_server_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// The name the model sees: mcp__server__tool, at most 64 characters.
pub fn full_name(server: &str, tool: &str) -> String {
    let n = format!("mcp__{}__{}", sanitize(server), sanitize(tool));
    n.chars().take(64).collect()
}

// ---------------------------------------------------------------- connections

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct Stdio_ {
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    pending: Pending,
    alive: Arc<AtomicBool>,
    /// The end of what it printed there.
    stderr: Arc<Mutex<Vec<u8>>>,
    /// Ends the server and what it started (`npx.cmd` runs node as a grandchild)
    /// when the connection is dropped. Before `child`: fields drop in order.
    _tree: ProcessTree,
    _child: Child,
}

struct Http {
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session: Mutex<Option<String>>,
    version: Mutex<Option<String>>,
}

enum Transport {
    Stdio(Stdio_),
    Http(Http),
}

pub struct Conn {
    transport: Transport,
    next_id: AtomicU64,
    /// The server was turned off, removed or restarted: calls that run end, and
    /// the last one to end stops the program.
    closed: AtomicBool,
}

async fn write_line(stdin: &tokio::sync::Mutex<ChildStdin>, v: &Value) -> Result<()> {
    let mut line = serde_json::to_vec(v)?;
    line.push(b'\n');
    let mut w = stdin.lock().await;
    w.write_all(&line).await?;
    w.flush().await?;
    Ok(())
}

/// Answer requests the server sends us (we offer no client features).
fn answer_server_request(msg: &Value) -> Value {
    let id = msg["id"].clone();
    match msg["method"].as_str().unwrap_or("") {
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "roots/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"roots": []}}),
        m => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not supported: {m}")}}),
    }
}

/// "%NAME%" in an argument, as cmd.exe reads it.
#[cfg(windows)]
fn expand(arg: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
    let (mut out, mut rest) = (String::new(), arg);
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        match after.split_once('%').and_then(|(name, tail)| Some((var(name)?, tail))) {
            Some((value, tail)) => {
                out.push_str(&value);
                rest = tail;
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

/// Find the program on Windows, where `npx` is really `npx.cmd`. `var` gives the
/// value of an environment variable.
#[cfg_attr(not(windows), allow(unused_variables))]
fn command_for(program: &str, args: &[String], var: &dyn Fn(&str) -> Option<String>) -> Command {
    #[cfg(windows)]
    {
        let p = std::path::Path::new(program);
        let resolved = if p.extension().is_some() || p.components().count() > 1 {
            Some(p.to_path_buf())
        } else {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths).find_map(|dir| {
                    ["exe", "cmd", "bat", "com"].iter().map(|e| dir.join(format!("{program}.{e}"))).find(|c| c.is_file())
                })
            })
        };
        // A .cmd or .bat is left to Command: it quotes the arguments for cmd.exe,
        // where a space in a path or an `&` in a URL would otherwise break them.
        // That also keeps cmd.exe from putting in the values of variables.
        if let Some(r) = resolved {
            let batch = r.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
            let mut c = Command::new(r);
            c.args(args.iter().map(|a| if batch { expand(a, var) } else { a.clone() }));
            return c;
        }
    }
    let mut c = Command::new(program);
    c.args(args);
    c
}

impl Conn {
    fn spawn_stdio(cfg: &ServerConfig, extra_env: &BTreeMap<String, String>) -> Result<Conn> {
        let program = cfg.command.as_deref().unwrap_or("").trim();
        let var = |name: &str| {
            let set = |m: &BTreeMap<String, String>| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
            set(&cfg.env).or_else(|| set(extra_env)).or_else(|| std::env::var(name).ok())
        };
        let mut cmd = command_for(program, &cfg.args, &var);
        cmd.envs(extra_env).envs(&cfg.env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        if let Some(d) = cfg.cwd.as_deref().filter(|d| !d.trim().is_empty()) {
            cmd.current_dir(d);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn().with_context(|| format!("could not start `{program}`"))?;
        let tree = ProcessTree::new(child.id());
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let stderr_pipe = child.stderr.take().unwrap();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let errors = {
            // Keep the end of stderr for error messages. Read as bytes: it need not
            // be UTF-8, and a server whose stderr nobody reads can't go on.
            let stderr = stderr.clone();
            let mut pipe = stderr_pipe;
            tokio::spawn(async move {
                let mut chunk = [0; 4096];
                while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                    let mut s = stderr.lock().unwrap();
                    s.extend_from_slice(&chunk[..n]);
                    let over = s.len().saturating_sub(4000);
                    s.drain(..over);
                }
            })
        };
        {
            let (pending, alive, stdin) = (pending.clone(), alive.clone(), stdin.clone());
            tokio::spawn(async move {
                let mut stdout = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    if !matches!(stdout.read_until(b'\n', &mut line).await, Ok(1..)) {
                        break;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(String::from_utf8_lossy(&line).trim()) else { continue };
                    if msg.get("method").is_some() {
                        if msg.get("id").is_some() {
                            let _ = write_line(&stdin, &answer_server_request(&msg)).await;
                        }
                        continue; // notifications (logging, list_changed) are ignored
                    }
                    if let Some(id) = msg["id"].as_u64() {
                        if let Some(tx) = pending.lock().unwrap().remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                }
                alive.store(false, Ordering::Relaxed);
                // Why it stopped is on stderr, which may not be read yet.
                let _ = tokio::time::timeout(Duration::from_millis(500), errors).await;
                pending.lock().unwrap().clear(); // fails every waiting request
            });
        }
        Ok(Conn { transport: Transport::Stdio(Stdio_ { stdin, pending, alive, stderr, _tree: tree, _child: child }), next_id: AtomicU64::new(1), closed: AtomicBool::new(false) })
    }

    fn http(cfg: &ServerConfig) -> Result<Conn> {
        // The headers often hold a key: they don't follow a redirect to another host.
        let no_key = cfg.headers.is_empty();
        let same_host = reqwest::redirect::Policy::custom(move |a| {
            let to = a.url();
            let stay = no_key || a.previous().last().is_some_and(|from| from.origin() == to.origin() || from.host() == to.host() && to.scheme() == "https");
            if stay && a.previous().len() < 10 { a.follow() } else { a.stop() }
        });
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).redirect(same_host).build()?;
        Ok(Conn {
            transport: Transport::Http(Http {
                client,
                url: cfg.url.clone().unwrap_or_default().trim().to_string(),
                headers: cfg.headers.clone(),
                session: Mutex::new(None),
                version: Mutex::new(None),
            }),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        })
    }

    fn alive(&self) -> bool {
        match &self.transport {
            Transport::Stdio(s) => s.alive.load(Ordering::Relaxed),
            Transport::Http(_) => true,
        }
    }

    fn stderr_tail(&self) -> String {
        match &self.transport {
            Transport::Stdio(s) => {
                let t = String::from_utf8_lossy(&s.stderr.lock().unwrap()).into_owned();
                let lines: Vec<&str> = t.lines().collect();
                lines[lines.len().saturating_sub(6)..].join("\n")
            }
            Transport::Http(_) => String::new(),
        }
    }

    /// Send a request and wait for its result (or its JSON-RPC error).
    async fn request(&self, method: &str, params: Value, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let reply = match &self.transport {
            Transport::Stdio(s) => {
                if !s.alive.load(Ordering::Relaxed) {
                    bail!("the server has stopped{}", tail(&self.stderr_tail()));
                }
                let (tx, mut rx) = oneshot::channel();
                s.pending.lock().unwrap().insert(id, tx);
                // A server that stopped reading its input would hold the call for ever.
                let written = tokio::time::timeout(Duration::from_secs(60), write_line(&s.stdin, &msg)).await;
                if let Err(e) = written.unwrap_or_else(|_| Err(anyhow!("it doesn't read what it is sent"))) {
                    s.alive.store(false, Ordering::Relaxed); // half a line may be out: the next call starts it again
                    s.pending.lock().unwrap().remove(&id);
                    bail!("could not write to the server: {e}{}", tail(&self.stderr_tail()));
                }
                let deadline = Instant::now() + timeout;
                loop {
                    tokio::select! {
                        r = &mut rx => break r.map_err(|_| anyhow!("the server stopped{}", tail(&self.stderr_tail())))?,
                        _ = tokio::time::sleep(Duration::from_millis(200)) => {
                            let why = if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                                "interrupted".to_string()
                            } else if self.closed.load(Ordering::Relaxed) {
                                CLOSED.to_string()
                            } else if Instant::now() > deadline {
                                format!("no answer within {} s", timeout.as_secs())
                            } else {
                                continue;
                            };
                            s.pending.lock().unwrap().remove(&id);
                            let _ = self.notify("notifications/cancelled", json!({"requestId": id})).await;
                            bail!(why);
                        }
                    }
                }
            }
            Transport::Http(h) => {
                let fut = async {
                    match h.post(&msg, Some(id)).await {
                        // The server forgot the session, so it didn't run this: start a new one.
                        Err(e) if e.is::<SessionExpired>() => {
                            h.renew().await?;
                            h.post(&msg, Some(id)).await
                        }
                        r => r,
                    }
                };
                let why = tokio::select! {
                    r = tokio::time::timeout(timeout, fut) => match r {
                        Ok(r) => Ok(r?.ok_or_else(|| anyhow!("the server sent no response"))?),
                        Err(_) => Err(format!("no answer within {} s", timeout.as_secs())),
                    },
                    _ = wait_cancel(cancel) => Err("interrupted".to_string()),
                    _ = wait_cancel(Some(&self.closed)) => Err(CLOSED.to_string()),
                };
                match why {
                    Ok(reply) => reply,
                    Err(why) => {
                        // Closing the connection doesn't cancel: the server has to be told.
                        let told = self.notify("notifications/cancelled", json!({"requestId": id}));
                        let _ = tokio::time::timeout(Duration::from_secs(5), told).await;
                        bail!(why);
                    }
                }
            }
        };
        if let Some(e) = reply.get("error") {
            bail!("{}", e["message"].as_str().unwrap_or("error"));
        }
        Ok(reply["result"].clone())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        match &self.transport {
            Transport::Stdio(s) => write_line(&s.stdin, &msg).await,
            Transport::Http(h) => h.post(&msg, None).await.map(|_| ()),
        }
    }
}

fn tail(stderr: &str) -> String {
    if stderr.trim().is_empty() {
        String::new()
    } else {
        format!(":\n{}", stderr.trim())
    }
}

async fn wait_cancel(cancel: Option<&AtomicBool>) {
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return;
        }
    }
}

fn initialize_params() -> Value {
    json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "noesys", "version": env!("CARGO_PKG_VERSION")}})
}

/// HTTP 404 to a request with a session id: the server no longer knows it.
#[derive(Debug)]
struct SessionExpired;

impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the server's session expired")
    }
}

impl std::error::Error for SessionExpired {}

impl Http {
    /// Initialize again, for a new session.
    async fn renew(&self) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": initialize_params()});
        let reply = self.post(&msg, Some(0)).await?.ok_or_else(|| anyhow!("the server sent no response"))?;
        *self.version.lock().unwrap() = reply["result"]["protocolVersion"].as_str().map(str::to_string);
        self.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}), None).await?;
        Ok(())
    }

    /// POST one message. For a request, returns the response with `id`, read from
    /// a JSON body or from the SSE stream the server answers with.
    async fn post(&self, msg: &Value, id: Option<u64>) -> Result<Option<Value>> {
        let mut req = self.client.post(&self.url).header("Accept", "application/json, text/event-stream").json(msg);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let session = self.session.lock().unwrap().clone();
        if let Some(s) = &session {
            req = req.header("Mcp-Session-Id", s);
        }
        if let Some(v) = self.version.lock().unwrap().clone() {
            req = req.header("MCP-Protocol-Version", v);
        }
        let resp = req.send().await.context("could not reach the server")?;
        if let Some(s) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *self.session.lock().unwrap() = Some(s.to_string());
        }
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND && session.is_some() {
            *self.session.lock().unwrap() = None;
            *self.version.lock().unwrap() = None;
            return Err(SessionExpired.into());
        }
        if !status.is_success() {
            let hint = match status.as_u16() {
                401 | 403 => " (check the server's headers, e.g. an Authorization token)".to_string(),
                300..=399 => {
                    let to = resp.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("another server");
                    format!(" (it sends on to {to}; Noesys doesn't take the headers there: change the URL if you trust it)")
                }
                _ => String::new(),
            };
            let body = resp.text().await.unwrap_or_default();
            bail!("HTTP {status}{hint}: {}", body.chars().take(300).collect::<String>());
        }
        let Some(id) = id else { return Ok(None) };
        let is_sse = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("text/event-stream"));
        if !is_sse {
            let v: Value = resp.json().await.context("the server's answer is not JSON")?;
            // A batch answer is an array.
            let found = if let Value::Array(a) = &v { a.iter().find(|m| m["id"].as_u64() == Some(id)).cloned() } else { Some(v) };
            return Ok(found);
        }
        let mut stream = resp.bytes_stream();
        let (mut decoder, mut events, mut open) = (Decoder::default(), Vec::new(), true);
        while open {
            match stream.next().await {
                Some(chunk) => decoder.push(&chunk?, &mut events),
                None => {
                    decoder.flush(&mut events);
                    open = false;
                }
            }
            for event in events.drain(..) {
                if let Ok(m) = serde_json::from_str::<Value>(&event.data) {
                    if m["id"].as_u64() == Some(id) && m.get("method").is_none() {
                        return Ok(Some(m));
                    }
                    if m.get("method").is_some() && m.get("id").is_some() {
                        let answer = answer_server_request(&m);
                        let _ = Box::pin(self.post(&answer, None)).await;
                    }
                }
            }
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------- manager

#[derive(Clone, Serialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    #[serde(skip)]
    pub input_schema: Value,
    pub enabled: bool,
    /// The server says the tool doesn't change anything (annotations.readOnlyHint).
    pub read_only: bool,
}

#[derive(Clone, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Disabled,
    Connecting,
    Ready,
    Error,
}

struct ServerState {
    config: ServerConfig,
    status: Status,
    error: String,
    info: String,
    tools: Vec<McpTool>,
    conn: Option<Arc<Conn>>,
    /// New on every (re)connect, so a stale attempt doesn't overwrite a newer one.
    generation: u64,
}

/// Never used twice, so a start of a server removed and added again is stale too.
fn next_generation() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

const CLOSED: &str = "the server was turned off or restarted";

impl ServerState {
    fn close(&mut self) {
        if let Some(c) = self.conn.take() {
            c.closed.store(true, Ordering::Relaxed);
        }
    }
}

/// Removed or replaced.
impl Drop for ServerState {
    fn drop(&mut self) {
        self.close();
    }
}

fn servers() -> &'static Mutex<BTreeMap<String, ServerState>> {
    static S: OnceLock<Mutex<BTreeMap<String, ServerState>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(BTreeMap::new()))
}

static EXTRA_ENV: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Bring the running servers in line with mcp.json: start new or changed ones,
/// stop removed or turned-off ones. Needs a Tokio runtime.
pub fn sync(env: &BTreeMap<String, String>) {
    let _ = EXTRA_ENV.set(env.clone());
    // Locked before the file is read: who read it before a change must not undo that.
    let mut map = servers().lock().unwrap();
    let file = match load_config() {
        Ok(f) => f,
        Err(e) => {
            // Half-saved or mistyped: keep the servers as they are.
            eprintln!("MCP: {e:#}");
            return;
        }
    };
    map.retain(|name, _| file.servers.contains_key(name));
    for (name, cfg) in file.servers {
        let changed = map.get(&name).is_none_or(|s| s.config != cfg);
        if !changed {
            // Only the tool switches changed? Those apply without reconnecting.
            continue;
        }
        let only_tools = map.get(&name).is_some_and(|s| {
            let (mut a, mut b) = (s.config.clone(), cfg.clone());
            a.disabled_tools.clear();
            b.disabled_tools.clear();
            a == b && s.status == Status::Ready
        });
        if only_tools {
            let s = map.get_mut(&name).unwrap();
            for t in &mut s.tools {
                t.enabled = !cfg.disabled_tools.contains(&t.name);
            }
            s.config = cfg;
            continue;
        }
        let generation = next_generation();
        let status = if cfg.disabled { Status::Disabled } else { Status::Connecting };
        map.insert(name.clone(), ServerState { config: cfg.clone(), status: status.clone(), error: String::new(), info: String::new(), tools: Vec::new(), conn: None, generation });
        if status == Status::Connecting {
            tokio::spawn(connect(name, cfg, generation));
        }
    }
}

/// Reconnect one server.
pub fn restart(name: &str) {
    let mut map = servers().lock().unwrap();
    if let Some(s) = map.get_mut(name) {
        s.generation = next_generation();
        s.close();
        s.tools.clear();
        s.error.clear();
        if s.config.disabled {
            s.status = Status::Disabled;
        } else {
            s.status = Status::Connecting;
            tokio::spawn(connect(name.to_string(), s.config.clone(), s.generation));
        }
    }
}

async fn connect(name: String, cfg: ServerConfig, generation: u64) {
    // A server turned off or changed while it starts is stopped now, not when it has started.
    let superseded = async {
        while servers().lock().unwrap().get(&name).is_some_and(|s| s.generation == generation && s.status == Status::Connecting) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let result = tokio::select! {
        r = tokio::time::timeout(CONNECT_TIMEOUT, open(&cfg)) => r.unwrap_or_else(|_| Err(anyhow!("the server did not start within {} s", CONNECT_TIMEOUT.as_secs()))),
        _ = superseded => return,
    };
    let mut map = servers().lock().unwrap();
    let Some(s) = map.get_mut(&name) else { return };
    if s.generation != generation {
        return; // superseded
    }
    match result {
        Ok((conn, info, tools)) => {
            s.tools = tools.into_iter().map(|mut t| { t.enabled = !cfg.disabled_tools.contains(&t.name); t }).collect();
            s.info = info;
            s.conn = Some(conn);
            s.status = Status::Ready;
        }
        Err(e) => {
            s.error = format!("{e:#}");
            s.status = Status::Error;
        }
    }
}

async fn open(cfg: &ServerConfig) -> Result<(Arc<Conn>, String, Vec<McpTool>)> {
    cfg.check()?;
    let env = EXTRA_ENV.get().cloned().unwrap_or_default();
    let conn = Arc::new(if cfg.is_http() { Conn::http(cfg)? } else { Conn::spawn_stdio(cfg, &env)? });
    let init = conn
        .request(
            "initialize",
            initialize_params(),
            CONNECT_TIMEOUT,
            None,
        )
        .await
        .context("initialize failed")?;
    if let Transport::Http(h) = &conn.transport {
        *h.version.lock().unwrap() = init["protocolVersion"].as_str().map(str::to_string);
    }
    conn.notify("notifications/initialized", json!({})).await?;
    let info = {
        let si = &init["serverInfo"];
        let n = si["name"].as_str().unwrap_or("");
        let v = si["version"].as_str().unwrap_or("");
        format!("{n} {v}").trim().to_string()
    };
    let mut tools = Vec::new();
    if init["capabilities"].get("tools").is_some() || init["capabilities"].is_null() || init["capabilities"].as_object().is_some_and(|o| o.is_empty()) {
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let r = conn.request("tools/list", params, REQUEST_TIMEOUT, None).await.context("tools/list failed")?;
            for t in r["tools"].as_array().cloned().unwrap_or_default() {
                let Some(n) = t["name"].as_str() else { continue };
                let schema = input_schema(&t["inputSchema"]);
                tools.push(McpTool {
                    name: n.to_string(),
                    description: t["description"].as_str().unwrap_or("").to_string(),
                    input_schema: schema,
                    enabled: true,
                    read_only: t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false),
                });
            }
            cursor = r["nextCursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
    }
    Ok((conn, info, tools))
}

/// The tool's input schema as providers take it. One they refuse would fail
/// every request of a chat, not just this tool's calls: it must say
/// `"type": "object"`, without oneOf, allOf or anyOf at the top.
fn input_schema(given: &Value) -> Value {
    let mut schema = given.as_object().cloned().unwrap_or_default();
    let mut properties = schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
    for key in ["oneOf", "allOf", "anyOf"] {
        for choice in schema.remove(key).as_ref().and_then(Value::as_array).into_iter().flatten() {
            for (name, p) in choice["properties"].as_object().into_iter().flatten() {
                properties.entry(name.clone()).or_insert_with(|| p.clone());
            }
        }
    }
    schema.insert("type".into(), json!("object"));
    schema.insert("properties".into(), Value::Object(properties));
    Value::Object(schema)
}

/// Wait (up to `max`) for servers that are still starting, so a turn right after
/// startup gets their tools.
pub async fn wait_starting(max: Duration) {
    let until = Instant::now() + max;
    while Instant::now() < until {
        if !servers().lock().unwrap().values().any(|s| s.status == Status::Connecting) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Tool specs of the connected servers, for the model.
pub fn tool_specs() -> Vec<ToolSpec> {
    offered(&servers().lock().unwrap())
        .into_iter()
        .map(|(name, server, _, t)| {
            let desc: String = t.description.chars().take(1000).collect();
            ToolSpec { name, description: format!("[MCP server `{server}`] {desc}"), input_schema: t.input_schema.clone() }
        })
        .collect()
}

/// Every tool that can be called, under a name of its own: providers reject a list with the
/// same name twice, and long names are often the same once they are cut. The later one then
/// ends in a number made from its whole name.
fn offered(map: &BTreeMap<String, ServerState>) -> Vec<(String, &String, &ServerState, &McpTool)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (server, s) in map.iter().filter(|(_, s)| s.status == Status::Ready) {
        for t in s.tools.iter().filter(|t| t.enabled) {
            let mut name = full_name(server, &t.name);
            if !seen.insert(name.clone()) {
                let mut h = std::hash::DefaultHasher::new();
                std::hash::Hash::hash(&(server, &t.name), &mut h);
                name.truncate(55);
                name.push_str(&format!("_{:08x}", std::hash::Hasher::finish(&h) as u32));
                if !seen.insert(name.clone()) {
                    continue; // the server lists one tool twice
                }
            }
            out.push((name, server, s, t));
        }
    }
    out
}

/// A connected server offers this tool and it is turned on.
pub fn available(full: &str) -> bool {
    resolve(full).is_some()
}

/// The server and tool behind a name of `tool_specs`.
fn find<'a>(map: &'a BTreeMap<String, ServerState>, full: &str) -> Option<(&'a String, &'a ServerState, &'a McpTool)> {
    offered(map).into_iter().find(|(name, ..)| name == full).map(|(_, server, s, t)| (server, s, t))
}

pub fn is_read_only(full: &str) -> bool {
    find(&servers().lock().unwrap(), full).is_some_and(|(_, _, t)| t.read_only)
}

fn resolve(full: &str) -> Option<(String, String, Arc<Conn>)> {
    let map = servers().lock().unwrap();
    let (server, s, t) = find(&map, full)?;
    Some((server.clone(), t.name.clone(), s.conn.clone()?))
}

pub async fn call(full: &str, input: &Value, cancel: &AtomicBool) -> Result<ToolOutput> {
    let Some((server, tool, conn)) = resolve(full) else {
        bail!("the MCP tool `{full}` is not available (its server may be disconnected or turned off)");
    };
    if !conn.alive() {
        restart(&server);
        bail!("the MCP server `{server}` stopped; Noesys is restarting it, try again in a moment");
    }
    let args = if input.is_object() { input.clone() } else { json!({}) };
    let r = conn.request("tools/call", json!({"name": tool, "arguments": args}), CALL_TIMEOUT, Some(cancel)).await?;
    let mut out = render_result(&r);
    out.content = clip(&out.content, MAX_RESULT_CHARS);
    Ok(out)
}

/// Text and images for the model from a tools/call result.
fn render_result(r: &Value) -> ToolOutput {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    // Shows the image if it can; the text says what it is, or why it is missing.
    let mut show = |data: &Value| {
        let shown = if images.len() >= MAX_PER_RESULT {
            Err(anyhow!("only the first {MAX_PER_RESULT} images of a result are"))
        } else {
            let bytes = B64.decode(data.as_str().unwrap_or("")).map_err(|_| anyhow!("its data is not valid base64"));
            bytes.and_then(|b| crate::images::for_model(&b))
        };
        match shown {
            Ok((image, about)) => {
                images.push(image);
                format!("[image: {about}]")
            }
            Err(e) => format!("[image not shown: {e}]"),
        }
    };
    for c in r["content"].as_array().cloned().unwrap_or_default() {
        match c["type"].as_str().unwrap_or("") {
            "text" => parts.push(c["text"].as_str().unwrap_or("").to_string()),
            "image" => parts.push(show(&c["data"])),
            "audio" => {
                let kb = c["data"].as_str().map(|d| d.len() * 3 / 4 / 1024).unwrap_or(0);
                parts.push(format!("[{} {} ({kb} KB) not shown]", c["type"].as_str().unwrap_or(""), c["mimeType"].as_str().unwrap_or("")));
            }
            "resource" => {
                let res = &c["resource"];
                match res["text"].as_str() {
                    Some(t) => parts.push(format!("[resource {}]\n{t}", res["uri"].as_str().unwrap_or(""))),
                    None if res["blob"].is_string() && res["mimeType"].as_str().is_some_and(|t| crate::images::MEDIA_TYPES.contains(&t)) => {
                        parts.push(format!("[resource {}]\n{}", res["uri"].as_str().unwrap_or(""), show(&res["blob"])))
                    }
                    None => parts.push(format!("[binary resource {}]", res["uri"].as_str().unwrap_or(""))),
                }
            }
            "resource_link" => parts.push(format!("[link: {} {}]", c["name"].as_str().unwrap_or(""), c["uri"].as_str().unwrap_or(""))),
            _ => {}
        }
    }
    if parts.is_empty() {
        if let Some(sc) = r.get("structuredContent") {
            parts.push(serde_json::to_string_pretty(sc).unwrap_or_default());
        }
    }
    let text = if parts.is_empty() { "(no output)".to_string() } else { parts.join("\n") };
    ToolOutput { content: text, is_error: r["isError"].as_bool().unwrap_or(false), images }
}

/// One line for the transcript: the tool's first string argument.
pub fn summary_arg(input: &Value) -> String {
    input
        .as_object()
        .and_then(|o| o.values().find_map(|v| v.as_str().map(str::to_string)))
        .unwrap_or_else(|| {
            let s = input.to_string();
            if s == "{}" || s == "null" { String::new() } else { s }
        })
}

/// State of every configured server, for the UI and /mcp.
pub fn status() -> Vec<Value> {
    let map = servers().lock().unwrap();
    map.iter()
        .map(|(name, s)| {
            // A program that ended since: the next call of one of its tools restarts it.
            let dead = s.conn.as_ref().filter(|c| !c.alive());
            let error = dead.map(|c| format!("the server stopped{}", tail(&c.stderr_tail())));
            json!({
                "name": name,
                "config": s.config,
                "status": if dead.is_some() { &Status::Error } else { &s.status },
                "error": error.as_ref().unwrap_or(&s.error),
                "info": s.info,
                "tools": s.tools,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn a_batch_file_gets_its_arguments_as_written() {
        let dir = std::env::temp_dir().join(format!("noesys mcp {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("server.cmd");
        std::fs::write(&script, "@echo off\r\necho \"%~1\" \"%~2\"\r\n").unwrap();
        let args = ["C:\\My Documents".to_string(), "https://x/?a=1&b=2".to_string()];
        let out = command_for(script.to_str().unwrap(), &args, &|_| None).output().await.unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "\"C:\\My Documents\" \"https://x/?a=1&b=2\"", "{}", String::from_utf8_lossy(&out.stderr));
        let var = |n: &str| (n == "ME").then(|| "C:\\Me & You".to_string());
        assert_eq!(expand("%ME%\\docs, 100% %20of%20 %ME%", &var), "C:\\Me & You\\docs, 100% %20of%20 C:\\Me & You");
    }

    #[test]
    fn colliding_tool_names_mean_the_same_tool_everywhere() {
        let tool = |name: &str, read_only| McpTool { name: name.into(), description: String::new(), input_schema: json!({}), enabled: true, read_only };
        let state = |tools| ServerState { config: ServerConfig::default(), status: Status::Ready, error: String::new(), info: String::new(), tools, conn: None, generation: 1 };
        // "a.x" and "a_x" both become mcp__s__a_x; the first one (which writes) is the one that runs.
        let map = BTreeMap::from([("s".to_string(), state(vec![tool("a.x", false), tool("a_x", true)]))]);
        let (_, _, t) = find(&map, "mcp__s__a_x").unwrap();
        assert_eq!((t.name.as_str(), t.read_only), ("a.x", false));
        // The other one can be called too, and so can tools whose names are the same up to the cut.
        let names = |map: &BTreeMap<String, ServerState>| offered(map).into_iter().map(|(n, ..)| n).collect::<Vec<_>>();
        let two = names(&map);
        assert!(two.len() == 2 && two[1].starts_with("mcp__s__a_x_"), "{two:?}");
        assert_eq!(find(&map, &two[1]).unwrap().2.name, "a_x");
        let long = |end: &str| tool(&format!("{}{end}", "organization_project_".repeat(4)), true);
        let two = names(&BTreeMap::from([("s".to_string(), state(vec![long("members"), long("invites"), long("invites")]))]));
        assert!(two.len() == 2 && two[0] != two[1] && two.iter().all(|n| n.len() <= 64), "{two:?}");
    }

    #[test]
    fn schemas_providers_would_refuse() {
        assert_eq!(input_schema(&Value::Null), json!({"type": "object", "properties": {}}));
        let given = json!({"anyOf": [{"properties": {"a": {"type": "string"}}}, {"properties": {"b": {}}}], "$defs": {}});
        assert_eq!(input_schema(&given), json!({"type": "object", "properties": {"a": {"type": "string"}, "b": {}}, "$defs": {}}));
        let fine = json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]});
        assert_eq!(input_schema(&fine), fine);
    }

    #[test]
    fn names_and_results() {
        assert_eq!(full_name("my server", "read.file"), "mcp__my_server__read_file");
        assert!(full_name("x", &"y".repeat(100)).len() <= 64);
        let r = json!({"content": [{"type": "text", "text": "hi"}, {"type": "image", "data": "AAAA", "mimeType": "image/png"}], "isError": true});
        let out = render_result(&r);
        assert_eq!((out.content.as_str(), out.is_error), ("hi\n[image not shown: not a PNG, JPEG, GIF or WebP image]", true));
        assert!(out.images.is_empty());

        let png = B64.encode(crate::images::tests::png(20, 10));
        // The type a server claims can be wrong: the data decides.
        let image = json!({"type": "image", "data": png, "mimeType": "image/jpeg"});
        let blob = json!({"type": "resource", "resource": {"uri": "x://shot", "mimeType": "image/png", "blob": png}});
        let out = render_result(&json!({"content": [image, blob]}));
        assert_eq!(out.content, "[image: image/png, 20x10, 1 KB]\n[resource x://shot]\n[image: image/png, 20x10, 1 KB]");
        assert_eq!(out.images.iter().map(|i| (i.media_type.as_str(), &i.data)).collect::<Vec<_>>(), [("image/png", &png); 2]);
        let many = render_result(&json!({"content": vec![image; MAX_PER_RESULT + 1]}));
        assert_eq!((many.images.len(), many.content.matches("not shown").count()), (MAX_PER_RESULT, 1));
        let cfg: McpFile = serde_json::from_str(r#"{"mcpServers":{"a":{"command":"npx","args":["-y","x"],"foo":1},"b":{"type":"http","url":"https://x/mcp"}}}"#).unwrap();
        assert!(!cfg.servers["a"].is_http());
        assert!(cfg.servers["b"].is_http());
        assert_eq!(cfg.servers["a"].extra["foo"], 1);
    }
}
