//! Built-in tools the model can call.

mod fs;
pub mod net;
pub mod search;
mod shell;
mod web;
mod webaudit;

pub use shell::{kill_all, run_exact, ProcessTree};

use crate::checkpoint::Checkpoint;
use crate::config::Config;
use crate::permissions::{Action, Decision, Permissions};
use crate::router::Router;
use crate::types::{Image, ToolSpec};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;
use crate::agent::Sink;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: String, // pending | in_progress | completed
}

/// Shared, hot-swappable router (the web UI can edit connections).
pub type RouterHandle = Arc<RwLock<Arc<Router>>>;

/// When a file was written and how long it was, to see whether it has changed since.
pub type ReadFiles = HashMap<PathBuf, (Option<SystemTime>, u64)>;

fn stamp(p: &Path) -> (Option<SystemTime>, u64) {
    std::fs::metadata(p).map(|m| (m.modified().ok(), m.len())).unwrap_or_default()
}

pub struct ToolCtx {
    pub cwd: PathBuf,
    pub config: Arc<Config>,
    pub router: RouterHandle,
    pub perms: Arc<Permissions>,
    pub cancel: Arc<AtomicBool>,
    /// The files the model has read, as they were then.
    pub read_files: Mutex<ReadFiles>,
    pub todos: Mutex<Vec<Todo>>,
    /// Records the running reply's file changes for "Revert" (web UI only).
    pub changes: Mutex<Option<crate::changes::Recorder>>,
    /// What the running reply changed in the planner, for Climb to undo.
    pub planned: Mutex<Vec<crate::planner::Change>>,
}

impl ToolCtx {
    pub fn router(&self) -> Arc<Router> {
        self.router.read().unwrap().clone()
    }
    pub fn resolve(&self, p: &str) -> PathBuf {
        let path = Path::new(p);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }
    /// Call right before a tool writes to `p`.
    pub fn before_change(&self, p: &Path) -> anyhow::Result<()> {
        match self.changes.lock().unwrap().as_mut() {
            Some(r) => r.touch(p).with_context(|| format!("{} was left unchanged, because no copy for Revert could be kept", p.display())),
            None => Ok(()),
        }
    }
    /// Call right before a command or an MCP tool, which don't say what they write.
    /// Pass the result to `after_command`.
    async fn before_command(&self) -> Option<Arc<Checkpoint>> {
        self.changes.lock().unwrap().as_ref()?; // nothing is recorded in the terminal
        let (cwd, cancel) = (self.cwd.clone(), self.cancel.clone());
        let taken = tokio::task::spawn_blocking(move || crate::checkpoint::take(&cwd, &cancel)).await;
        let mut changes = self.changes.lock().unwrap();
        let recorder = changes.as_mut()?;
        match taken.map_err(anyhow::Error::from).and_then(|r| r) {
            Ok(folder) => {
                recorder.command_starts(folder.clone()?);
                folder
            }
            Err(e) => {
                recorder.problem(format!("What commands change in this folder can't be reverted: {e:#}"));
                None
            }
        }
    }

    /// When it is never called, because of a Stop, the recorder looks by itself.
    async fn after_command(&self, folder: Option<Arc<Checkpoint>>) {
        let Some(folder) = folder else { return };
        let then = folder.clone();
        let found = tokio::task::spawn_blocking(move || then.changes()).await.map_err(anyhow::Error::from).and_then(|r| r);
        if let Some(r) = self.changes.lock().unwrap().as_mut() {
            r.command_ended(&folder, found);
        }
    }

    pub fn mark_read(&self, p: &Path) {
        self.read_files.lock().unwrap().insert(normalize(p), stamp(p));
    }
    pub fn was_read(&self, p: &Path) -> bool {
        self.read_files.lock().unwrap().contains_key(&normalize(p))
    }
    /// Read, and nobody has written to it since.
    pub fn is_as_read(&self, p: &Path) -> bool {
        self.read_files.lock().unwrap().get(&normalize(p)) == Some(&stamp(p))
    }
}

fn normalize(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    /// Shown to the model next to `content`.
    pub images: Vec<Image>,
}

impl ToolOutput {
    pub fn ok(s: impl Into<String>) -> Self {
        ToolOutput { content: s.into(), is_error: false, images: Vec::new() }
    }
    pub fn err(s: impl Into<String>) -> Self {
        ToolOutput { content: s.into(), is_error: true, images: Vec::new() }
    }
}

fn spec(name: &str, description: &str, schema: Value) -> ToolSpec {
    ToolSpec { name: name.into(), description: description.into(), input_schema: schema }
}

pub fn shell_name() -> &'static str {
    if cfg!(windows) {
        "PowerShell"
    } else if shell::has_bash() {
        "bash"
    } else {
        "sh"
    }
}

/// Tool specs. `sub_agent` excludes Agent and TodoWrite (no nesting).
pub fn specs(sub_agent: bool, search: &search::SearchConfig) -> Vec<ToolSpec> {
    let mut v = vec![
        spec("Read",
            "Read a text file, or the text of a PDF or Word (.docx) file, or look at an image (PNG, JPEG, GIF, WebP). Text comes as lines prefixed with line numbers (cat -n style). Use offset/limit for large files. You must Read a file before you Edit or overwrite it.",
            json!({"type":"object","properties":{
                "file_path":{"type":"string","description":"Absolute or cwd-relative path"},
                "offset":{"type":"integer","description":"1-based line to start from"},
                "limit":{"type":"integer","description":"Max lines to return (default 2000)"}},
                "required":["file_path"],"additionalProperties":false})),
        spec("Write",
            "Create or overwrite a file with the given content. Existing files must be Read first. Prefer Edit for changes to existing files.",
            json!({"type":"object","properties":{
                "file_path":{"type":"string"},"content":{"type":"string"}},
                "required":["file_path","content"],"additionalProperties":false})),
        spec("Edit",
            "Replace an exact string in a file. old_string must match exactly once (including indentation) unless replace_all is true. Read the file first.",
            json!({"type":"object","properties":{
                "file_path":{"type":"string"},"old_string":{"type":"string"},
                "new_string":{"type":"string"},"replace_all":{"type":"boolean"}},
                "required":["file_path","old_string","new_string"],"additionalProperties":false})),
        spec("Glob",
            "Find files by glob pattern (e.g. \"**/*.rs\", \"src/**/mod.rs\"). Respects .gitignore. Results sorted by modification time, newest first.",
            json!({"type":"object","properties":{
                "pattern":{"type":"string"},"path":{"type":"string","description":"Directory to search (default cwd)"}},
                "required":["pattern"],"additionalProperties":false})),
        spec("Grep",
            "Search file contents with a regular expression (Rust regex syntax). Respects .gitignore. output_mode: files_with_matches (default), content (matching lines with line numbers), or count.",
            json!({"type":"object","properties":{
                "pattern":{"type":"string"},
                "path":{"type":"string","description":"File or directory (default cwd)"},
                "glob":{"type":"string","description":"Only search files matching this glob, e.g. \"*.rs\""},
                "output_mode":{"type":"string","enum":["files_with_matches","content","count"]},
                "case_insensitive":{"type":"boolean"},
                "context":{"type":"integer","description":"Lines of context around matches (content mode)"},
                "head_limit":{"type":"integer","description":"Max result lines (default 250)"}},
                "required":["pattern"],"additionalProperties":false})),
        spec("LS",
            "List a directory's entries (directories end with /).",
            json!({"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false})),
        spec("Bash",
            &format!("Run a shell command in the working directory and return stdout, stderr and the exit code. The shell is {} on this machine; write commands in its syntax. Use for builds, tests, git and package managers - not for reading or searching files (use Read/Grep/Glob). Default timeout 120000 ms, max 600000.", shell_name()),
            json!({"type":"object","properties":{
                "command":{"type":"string"},
                "description":{"type":"string","description":"5-10 word summary of what the command does"},
                "timeout_ms":{"type":"integer"}},
                "required":["command"],"additionalProperties":false})),
        spec("WebFetch",
            "Fetch a URL over HTTP(S) and return its text content (HTML is converted to plain text, truncated to ~50k characters).",
            json!({"type":"object","properties":{"url":{"type":"string"}},"required":["url"],"additionalProperties":false})),
        spec("PortScan",
            "Reconnaissance: scan a host (hostname or IP) for open TCP ports. Tries to connect to each port; open ports may come back with a service banner, and web ports with an HTTP status and page title. With no ports it scans a list of well-known ones (ssh, http, https, rdp, databases...). Ports can be numbers, ranges like \"8000-8100\" or names like \"ssh,http\". Use it as a first look at a server or service on the network; deeper probing (nmap, curl -v) goes through Bash.",
            json!({"type":"object","properties":{
                "host":{"type":"string","description":"Hostname or IP to scan, e.g. \"192.168.1.10\" or \"localhost\""},
                "ports":{"type":"string","description":"Optional: comma-separated ports, ranges or names (default: well-known ports)"},
                "timeout_ms":{"type":"integer","description":"Per-port timeout in ms (default 1500, max 10000)"}},
                "required":["host"],"additionalProperties":false})),
        spec("WebAudit",
            "Quick web application audit: checks security headers, probes common files and directories, tests for basic SQL injection and reflected XSS. This is reconnaissance, not a full scanner — it finds obvious misconfigurations and simple injection points. For deep testing use Bash with sqlmap, nikto, or a browser. Only audit sites you own or have permission to test.",
            json!({"type":"object","properties":{
                "url":{"type":"string","description":"Full URL to audit, e.g. \"http://example.com/login\""},
                "timeout_ms":{"type":"integer","description":"Timeout in ms (default 5000, max 30000)"}},
                "required":["url"],"additionalProperties":false})),
    ];
    // Only offered when web search is set up.
    if search.ready() {
        v.push(spec("WebSearch",
            "Search the web. Returns the title, URL and a short snippet of the best results. Use it for current information, documentation, error messages, or anything you are unsure about; read a promising page with WebFetch. The query goes to an outside service: leave out secrets and private data.",
            json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"],"additionalProperties":false})));
    }
    if !sub_agent {
        v.push(spec("TodoWrite",
            "Maintain a task list for multi-step work. Send the whole list each time; exactly one item should be in_progress while you work.",
            json!({"type":"object","properties":{"todos":{"type":"array","items":{"type":"object","properties":{
                "content":{"type":"string"},
                "status":{"type":"string","enum":["pending","in_progress","completed"]}},
                "required":["content","status"],"additionalProperties":false}}},
                "required":["todos"],"additionalProperties":false})));
        v.push(spec("Agent",
            "Delegate a self-contained research or search task to a sub-agent with its own context. It can read, search, fetch and run commands, and returns a written report. Use it for broad codebase exploration so your own context stays small. Give a complete, specific prompt.",
            json!({"type":"object","properties":{
                "description":{"type":"string","description":"3-5 word task name"},
                "prompt":{"type":"string"}},
                "required":["description","prompt"],"additionalProperties":false})));
        // Only offered when image generation is set up in the web UI settings.
        if crate::images::GenSettings::load().ready().is_ok() {
            v.push(spec("GenerateImage",
                "Generate an image from a text prompt with the configured image model and save it as a file (PNG unless the server returns another format). Use it for icons, illustrations, placeholder art and mockups the task needs. Describe subject, style, colours and composition in the prompt.",
                json!({"type":"object","properties":{
                    "prompt":{"type":"string","description":"Detailed description of the image"},
                    "file_path":{"type":"string","description":"Where to save it, e.g. assets/logo.png"},
                    "size":{"type":"string","description":"Optional, e.g. 1024x1024, 1536x1024, 1024x1536"}},
                    "required":["prompt","file_path"],"additionalProperties":false})));
        }
    }
    v
}

async fn generate_image(ctx: &ToolCtx, input: &Value) -> anyhow::Result<ToolOutput> {
    let prompt = input["prompt"].as_str().unwrap_or("");
    let file = input["file_path"].as_str().filter(|f| !f.trim().is_empty()).ok_or_else(|| anyhow::anyhow!("missing `file_path`"))?;
    let path = ctx.resolve(file);
    let settings = crate::images::GenSettings::load();
    let g = crate::images::generate(&ctx.router(), &settings, prompt, input["size"].as_str()).await?;
    ctx.before_change(&path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &g.bytes)?;
    let ext = crate::images::extension(g.media_type);
    let mut msg = format!("Saved a {} image ({} KB) to {}", ext.to_uppercase(), g.bytes.len() / 1024, path.display());
    let actual_ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if actual_ext != ext && !(ext == "jpg" && actual_ext == "jpeg") {
        msg.push_str(&format!("\nNote: the data is {ext}, but the file name ends in .{actual_ext}."));
    }
    if let Some(r) = g.revised_prompt {
        msg.push_str(&format!("\nPrompt used by the server: {r}"));
    }
    Ok(ToolOutput::ok(msg))
}

/// One-line human summary of a tool call, for the transcript.
pub fn summarize(name: &str, input: &Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let arg = match name {
        "Read" | "Write" | "Edit" | "GenerateImage" => s("file_path"),
        "Glob" | "Grep" => s("pattern"),
        "LS" => s("path"),
        "Bash" => s("command"),
        "WebFetch" => s("url"),
        "WebSearch" => s("query"),
        "PortScan" => format!("{} ports {}", s("host"), input["ports"].as_str().unwrap_or("(default)")),
        "WebAudit" => s("url"),
        "Agent" => s("description"),
        "Skill" => s("skill"),
        "Memory" => format!("{}: {}", s("action"), if input["text"].is_string() { s("text") } else { s("id") }),
        "Planner" => format!("{}: {}", s("action"), ["title", "id", "query", "from"].iter().map(|k| s(k)).find(|v| !v.is_empty()).unwrap_or_default()),
        n if n.starts_with("mcp__") => crate::mcp::summary_arg(input),
        "TodoWrite" => format!("{} items", input["todos"].as_array().map(|a| a.len()).unwrap_or(0)),
        _ => String::new(),
    };
    let arg: String = arg.lines().next().unwrap_or("").chars().take(120).collect();
    format!("{name}({arg})")
}

/// What permission rules match: the command, URL, query, file or folder.
fn subject<'a>(name: &str, input: &'a Value) -> &'a str {
    let key = match name {
        "Bash" => "command",
        "WebFetch" => "url",
        "WebSearch" => "query",
        "PortScan" => "host",
        "WebAudit" => "url",
        "Glob" | "Grep" | "LS" => "path",
        _ => "file_path",
    };
    input[key].as_str().unwrap_or("")
}

/// Everything an approval covers: the whole command, the file and its change.
/// `summarize` only shows the first line.
fn approval_detail(name: &str, input: &Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("");
    let prefixed = |text: &str, p: &str| text.lines().map(|l| format!("{p}{l}")).collect::<Vec<_>>().join("\n");
    match name {
        // Never shortened: what is cut off could be the part that matters.
        "Bash" | "WebFetch" | "WebSearch" | "PortScan" | "WebAudit" => subject(name, input).to_string(),
        "Write" => format!("{}\n\n{}", s("file_path"), clip(s("content"), 6_000)),
        "Edit" => format!(
            "{}{}\n\n{}\n{}",
            s("file_path"),
            if input["replace_all"].as_bool() == Some(true) { "  (every occurrence)" } else { "" },
            clip(&prefixed(s("old_string"), "- "), 3_000),
            clip(&prefixed(s("new_string"), "+ "), 3_000)
        ),
        "GenerateImage" => format!("{}\n\n{}", s("file_path"), clip(s("prompt"), 3_000)),
        n if n.starts_with("mcp__") => clip(&serde_json::to_string_pretty(input).unwrap_or_default(), 6_000),
        _ => subject(name, input).to_string(),
    }
}

pub async fn execute(ctx: &Arc<ToolCtx>, name: &str, input: &Value, sink: &Sink) -> ToolOutput {
    if let Some(raw) = input.get("__invalid_json") {
        return ToolOutput::err(format!(
            "INVALID_JSON: the tool input could not be parsed (it may have been truncated). Re-issue the call. Raw: {}",
            raw.as_str().unwrap_or("").chars().take(300).collect::<String>()
        ));
    }
    if name.starts_with("mcp__") && !crate::mcp::available(name) {
        // Don't ask the user about a tool that can't run anyway.
        return ToolOutput::err(format!("the MCP tool `{name}` is not available: its server is disconnected or turned off, or the tool is turned off in Settings → MCP"));
    }
    let (summary, detail) = (summarize(name, input), approval_detail(name, input));
    let subject = subject(name, input);
    let path = match name {
        "Read" | "Write" | "Edit" | "GenerateImage" => Some(ctx.resolve(subject)),
        "Glob" | "Grep" | "LS" if !subject.is_empty() => Some(ctx.resolve(subject)),
        _ => None,
    };
    let action = Action { tool: name, subject, summary: &summary, detail: &detail, path: path.as_deref(), cwd: &ctx.cwd };
    if let Decision::Deny(reason) = ctx.perms.check(&action, sink, &ctx.cancel).await {
        return ToolOutput::err(reason);
    }
    let result = match name {
        "Read" if path.as_deref().is_some_and(crate::documents::is_document) => fs::read_document(ctx, input).await,
        "Read" => fs::read(ctx, input),
        "Write" => fs::write(ctx, input),
        "Edit" => fs::edit(ctx, input),
        "Glob" => fs::glob(ctx, input),
        "Grep" => fs::grep(ctx, input),
        "LS" => fs::ls(ctx, input),
        "Bash" => shell::bash(ctx, input).await,
        "WebFetch" => web::fetch(ctx, input).await,
        "WebSearch" => search::run(ctx, input).await,
        "PortScan" => net::scan(ctx, input).await,
        "WebAudit" => webaudit::audit(ctx, input).await,
        "TodoWrite" => todo_write(ctx, input),
        "GenerateImage" => generate_image(ctx, input).await,
        "Skill" => crate::skills::run_tool(ctx, input),
        "Memory" => crate::memory::run_tool(input),
        "Planner" => crate::planner::run_tool(input, &ctx.planned),
        n if n.starts_with("mcp__") => {
            let folder = if crate::mcp::is_read_only(n) { None } else { ctx.before_command().await };
            let out = crate::mcp::call(n, input, &ctx.cancel).await;
            ctx.after_command(folder).await;
            out
        }
        "Agent" => crate::agent::run_sub_agent(ctx.clone(), input.clone(), sink.clone()).await,
        other => Err(anyhow::anyhow!("unknown tool `{other}`")),
    };
    match result {
        Ok(out) => out,
        Err(e) => ToolOutput::err(format!("{e:#}")),
    }
}

fn todo_write(ctx: &ToolCtx, input: &Value) -> anyhow::Result<ToolOutput> {
    let todos: Vec<Todo> = serde_json::from_value(input["todos"].clone())?;
    let rendered = render_todos(&todos);
    *ctx.todos.lock().unwrap() = todos;
    Ok(ToolOutput::ok(format!("Todo list updated:\n{rendered}")))
}

pub fn render_todos(todos: &[Todo]) -> String {
    todos
        .iter()
        .map(|t| {
            let mark = match t.status.as_str() {
                "completed" => "[x]",
                "in_progress" => "[>]",
                _ => "[ ]",
            };
            format!("{mark} {}", t.content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A context in a fresh temporary folder, with every permission granted.
#[cfg(test)]
pub(crate) fn test_ctx(name: &str) -> (ToolCtx, PathBuf) {
    let dir = std::env::temp_dir().join(format!("noesys-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config: Config = toml::from_str("model = \"a/m\"\n[permissions]\nmode = \"bypass\"").unwrap();
    let ctx = ToolCtx {
        cwd: dir.clone(),
        router: Arc::new(RwLock::new(Arc::new(Router::from_config(&config).unwrap()))),
        perms: Arc::new(Permissions::new(&config.permissions, crate::permissions::Approver::Deny)),
        config: Arc::new(config),
        cancel: Arc::new(AtomicBool::new(false)),
        read_files: Default::default(),
        todos: Default::default(),
        changes: Default::default(),
        planned: Default::default(),
    };
    (ctx, dir)
}

/// Truncate long output, keeping the head and the tail.
pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let head_end = floor_char(s, max * 2 / 3);
    let tail_start = ceil_char(s, s.len() - max / 3);
    format!(
        "{}\n\n… [{} characters truncated] …\n\n{}",
        &s[..head_end],
        tail_start - head_end,
        &s[tail_start..]
    )
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
fn ceil_char(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}
