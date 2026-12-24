//! MCP (Model Context Protocol) client. Lumen connects to the servers listed in
//! ~/.lumen/mcp.json (the `mcpServers` format of Claude Desktop and Claude Code)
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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
    serde_json::from_str(&text).with_context(|| format!("{} is not valid; fix it first", p.display()))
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
    stderr: Arc<Mutex<String>>,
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

/// Find the program on Windows, where `npx` is really `npx.cmd`.
fn command_for(program: &str, args: &[String]) -> Command {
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
        if let Some(r) = resolved {
            let ext = r.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "cmd" || ext == "bat" {
                let mut c = Command::new("cmd.exe");
                c.arg("/D").arg("/C").arg(&r).args(args);
                return c;
            }
            let mut c = Command::new(r);
            c.args(args);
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
        let mut cmd = command_for(program, &cfg.args);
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
        let stderr = Arc::new(Mutex::new(String::new()));
        {
            // Keep the end of stderr for error messages.
            let stderr = stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr_pipe).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let mut s = stderr.lock().unwrap();
                    s.push_str(&l);
                    s.push('\n');
                    if s.len() > 4000 {
                        let cut = s.len() - 3000;
                        let cut = (cut..s.len()).find(|&i| s.is_char_boundary(i)).unwrap_or(0);
                        s.drain(..cut);
                    }
                }
            });
        }
        {
            let (pending, alive, stdin) = (pending.clone(), alive.clone(), stdin.clone());
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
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
                pending.lock().unwrap().clear(); // fails every waiting request
            });
        }
        Ok(Conn { transport: Transport::Stdio(Stdio_ { stdin, pending, alive, stderr, _tree: tree, _child: child }), next_id: AtomicU64::new(1) })
    }

    fn http(cfg: &ServerConfig) -> Result<Conn> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build()?;
        Ok(Conn {
            transport: Transport::Http(Http {
                client,
                url: cfg.url.clone().unwrap_or_default().trim().to_string(),
                headers: cfg.headers.clone(),
                session: Mutex::new(None),
                version: Mutex::new(None),
            }),
            next_id: AtomicU64::new(1),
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
                let t = s.stderr.lock().unwrap();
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
                if let Err(e) = write_line(&s.stdin, &msg).await {
                    s.pending.lock().unwrap().remove(&id);
                    bail!("could not write to the server: {e}{}", tail(&self.stderr_tail()));
                }
                let deadline = Instant::now() + timeout;
                loop {
                    tokio::select! {
                        r = &mut rx => break r.map_err(|_| anyhow!("the server stopped{}", tail(&self.stderr_tail())))?,
                        _ = tokio::time::sleep(Duration::from_millis(200)) => {
                            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                                s.pending.lock().unwrap().remove(&id);
                                let _ = write_line(&s.stdin, &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId": id}})).await;
                                bail!("interrupted");
                            }
                            if Instant::now() > deadline {
                                s.pending.lock().unwrap().remove(&id);
                                bail!("no answer within {} s", timeout.as_secs());
                            }
                        }
                    }
                }
            }
            Transport::Http(h) => {
                let fut = h.post(&msg, Some(id));
                tokio::select! {
                    r = tokio::time::timeout(timeout, fut) => r.map_err(|_| anyhow!("no answer within {} s", timeout.as_secs()))??
                        .ok_or_else(|| anyhow!("the server sent no response"))?,
                    _ = wait_cancel(cancel) => bail!("interrupted"),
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

impl Http {
    /// POST one message. For a request, returns the response with `id`, read from
    /// a JSON body or from the SSE stream the server answers with.
    async fn post(&self, msg: &Value, id: Option<u64>) -> Result<Option<Value>> {
        let mut req = self.client.post(&self.url).header("Accept", "application/json, text/event-stream").json(msg);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let Some(s) = self.session.lock().unwrap().clone() {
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
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let hint = if status.as_u16() == 401 || status.as_u16() == 403 { " (check the server's headers, e.g. an Authorization token)" } else { "" };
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
    /// Bumped on every (re)connect, so a stale attempt doesn't overwrite a newer one.
    generation: u64,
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
    let file = match load_config() {
        Ok(f) => f,
        Err(e) => {
            // Half-saved or mistyped: keep the servers as they are.
            eprintln!("MCP: {e:#}");
            return;
        }
    };
    let mut map = servers().lock().unwrap();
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
        let generation = map.get(&name).map(|s| s.generation + 1).unwrap_or(1);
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
        s.generation += 1;
        s.conn = None;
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
    let result = tokio::time::timeout(CONNECT_TIMEOUT, open(&cfg)).await.unwrap_or_else(|_| Err(anyhow!("the server did not start within {} s", CONNECT_TIMEOUT.as_secs())));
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
            json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "lumen", "version": env!("CARGO_PKG_VERSION")}}),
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
                let mut schema = t["inputSchema"].clone();
                if !schema.is_object() {
                    schema = json!({"type": "object", "properties": {}});
                }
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
    let map = servers().lock().unwrap();
    let mut out = Vec::new();
    for (server, s) in map.iter() {
        if s.status != Status::Ready {
            continue;
        }
        for t in s.tools.iter().filter(|t| t.enabled) {
            let desc: String = t.description.chars().take(1000).collect();
            let name = full_name(server, &t.name);
            if out.iter().any(|o: &ToolSpec| o.name == name) {
                continue; // providers reject a list with the same name twice
            }
            out.push(ToolSpec {
                name,
                description: format!("[MCP server `{server}`] {desc}"),
                input_schema: t.input_schema.clone(),
            });
        }
    }
    out
}

/// A connected server offers this tool and it is turned on.
pub fn available(full: &str) -> bool {
    resolve(full).is_some()
}

/// The server and tool behind `mcp__server__tool`. Two tools can end up with the
/// same name; everything that asks about it must mean the same one.
fn find<'a>(map: &'a BTreeMap<String, ServerState>, full: &str) -> Option<(&'a String, &'a ServerState, &'a McpTool)> {
    map.iter()
        .filter(|(_, s)| s.status == Status::Ready)
        .find_map(|(server, s)| s.tools.iter().find(|t| t.enabled && full_name(server, &t.name) == full).map(|t| (server, s, t)))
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
        bail!("the MCP server `{server}` stopped; Lumen is restarting it, try again in a moment");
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
            json!({
                "name": name,
                "config": s.config,
                "status": s.status,
                "error": s.error,
                "info": s.info,
                "tools": s.tools,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colliding_tool_names_mean_the_same_tool_everywhere() {
        let tool = |name: &str, read_only| McpTool { name: name.into(), description: String::new(), input_schema: json!({}), enabled: true, read_only };
        let state = |tools| ServerState { config: ServerConfig::default(), status: Status::Ready, error: String::new(), info: String::new(), tools, conn: None, generation: 1 };
        // "a.x" and "a_x" both become mcp__s__a_x; the first one (which writes) is the one that runs.
        let map = BTreeMap::from([("s".to_string(), state(vec![tool("a.x", false), tool("a_x", true)]))]);
        let (_, _, t) = find(&map, "mcp__s__a_x").unwrap();
        assert_eq!((t.name.as_str(), t.read_only), ("a.x", false));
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
