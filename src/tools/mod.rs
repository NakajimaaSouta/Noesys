//! Built-in tools the model can call.

pub mod background;
mod fs;
mod locate;
pub mod net;
#[cfg_attr(not(windows), allow(dead_code))]
mod powershell;
mod repair;
pub mod search;
pub mod sessions;
mod shell;
mod syntax;
mod web;
mod webaudit;

pub use fs::{listing, whole};
pub use repair::{knows, mend_json, repair};
pub use shell::{kill_all, run_exact, ProcessTree};

use crate::activity::{self, Before};
use crate::changes::{self, Recorder};
use crate::checkpoint::Look;
use crate::config::Config;
use crate::journal::{self, Held, Kind, Run};
use crate::permissions::{real_path, Action, Decision, Permissions, Question};
use crate::router::Router;
use crate::types::{Image, ToolSpec};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use crate::agent::Sink;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: String, // pending | in_progress | completed
}

/// Shared, hot-swappable router (the web UI can edit connections).
pub type RouterHandle = Arc<RwLock<Arc<Router>>>;

/// A file as the model last saw it.
#[derive(Clone, Default)]
pub struct Seen {
    /// What it looked like when it was read, to see whether it has changed since. None when
    /// it doesn't count as read: Write and Edit must not change it then.
    read: Option<Option<Look>>,
    look: Option<Look>,
    /// When that was, on the journal's clock.
    tick: u64,
}

pub type ReadFiles = HashMap<PathBuf, Seen>;

pub struct ToolCtx {
    /// The id of the chat that works here; empty in the terminal.
    pub chat: String,
    pub cwd: PathBuf,
    pub config: Arc<Config>,
    pub router: RouterHandle,
    pub perms: Arc<Permissions>,
    pub cancel: Arc<AtomicBool>,
    /// The files the model has read, as they were then.
    pub read_files: Mutex<ReadFiles>,
    pub todos: Mutex<Vec<Todo>>,
    /// Records the running reply's file changes for "Revert" (web UI only).
    /// Lock it before a file (see journal.rs).
    pub changes: Mutex<Option<Recorder>>,
    /// What the running reply changed in the planner, for Climb to undo.
    pub planned: Mutex<Vec<crate::planner::Change>>,
    /// Who hands work to agents here.
    pub asker: Mutex<crate::team::Asker>,
    /// The commands that run on in the background.
    pub background: Arc<background::Background>,
    /// How many characters one result may have, so that it leaves room in the context of
    /// the model that asked. 0: not known.
    pub room: AtomicUsize,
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
    /// A tool changes `p`: what it finds out about the file from now on still counts when it
    /// writes.
    pub fn change(&self, p: &Path) -> Changing<'_> {
        let changes = self.changes.lock().unwrap();
        Changing { ctx: self, changes, file: self.still(p), kind: None }
    }
    /// No tool of another chat writes to `p` until the result is dropped. The terminal has
    /// only one chat.
    fn still(&self, p: &Path) -> Option<Held> {
        (!self.chat.is_empty()).then(|| journal::hold(p))
    }
    /// Undo what the running reply did so far, and return what couldn't be undone.
    pub fn roll_back(&self) -> Vec<String> {
        let undone = self.changes.lock().unwrap().as_mut().map(|r| (r.rollback(), r.news()));
        let (problems, news) = undone.unwrap_or_default();
        changes::tell(&self.chat, news);
        problems
    }
    /// Call right before a command or an MCP tool, which don't say what they write.
    /// Pass the result to `after_command`.
    async fn before_command(&self) -> Option<Arc<Run>> {
        let run = self.changes.lock().unwrap().as_ref()?.command_comes(&self.cwd); // nothing is recorded in the terminal
        let (cwd, cancel) = (self.cwd.clone(), self.cancel.clone());
        let taken = tokio::task::spawn_blocking(move || crate::checkpoint::take(&cwd, &cancel)).await;
        let mut changes = self.changes.lock().unwrap();
        let recorder = changes.as_mut()?;
        let folder = taken.map_err(anyhow::Error::from).and_then(|r| r).unwrap_or_else(|e| {
            recorder.problem(format!("What commands change in this folder can't be reverted: {e:#}"));
            None
        });
        Some(recorder.command_begins(run, folder))
    }

    /// When it is never called, because of a Stop, the recorder looks by itself.
    async fn after_command(&self, run: Option<Arc<Run>>) {
        let Some(run) = run else { return };
        let Some(folder) = run.folder.clone() else { return };
        let then = folder.clone();
        let found = tokio::task::spawn_blocking(move || then.changes()).await.map_err(anyhow::Error::from).and_then(|r| r);
        // Meanwhile that reply can have ended, and the next one begun.
        let news = self.changes.lock().unwrap().as_mut().filter(|r| r.id() == run.reply).map(|r| {
            r.command_ended(&folder, found);
            r.news()
        });
        changes::tell(&self.chat, news.unwrap_or_default());
    }

    /// How much to give the model at once: `most` characters, or what it has room for.
    pub fn at_once(&self, most: usize) -> usize {
        match self.room.load(Ordering::Relaxed) {
            0 => most,
            room => most.min(room),
        }
    }

    pub fn mark_read(&self, p: &Path) {
        self.see(p, true, (journal::tick(), journal::look(p)));
    }
    /// The model has seen the file, or that there is none, but it doesn't count as read: an
    /// image, a document or a part of a large file, which Write and Edit must not change.
    pub fn mark_seen(&self, p: &Path) {
        self.see(p, false, (journal::tick(), journal::look(p)));
    }
    /// `then`: when that was, and what it looked like.
    fn see(&self, p: &Path, read: bool, then: (u64, Option<Look>)) {
        let (tick, look) = then;
        let mut files = self.read_files.lock().unwrap();
        let seen = files.entry(real_path(p)).or_default();
        (seen.look, seen.tick) = (look, tick);
        if read {
            seen.read = Some(look);
        }
    }
    /// When the model last saw the file, and what it looked like then.
    pub fn last_seen(&self, p: &Path) -> Option<(u64, Option<Look>)> {
        self.read_files.lock().unwrap().get(&real_path(p)).map(|s| (s.tick, s.look))
    }
    pub fn forget_read(&self, p: &Path) {
        self.read_files.lock().unwrap().remove(&real_path(p));
    }
    pub fn was_read(&self, p: &Path) -> bool {
        self.read_files.lock().unwrap().get(&real_path(p)).is_some_and(|s| s.read.is_some())
    }
    /// Read, and nobody has written to it since.
    pub fn is_as_read(&self, p: &Path) -> bool {
        self.read_files.lock().unwrap().get(&real_path(p)).is_some_and(|s| s.read == Some(journal::look(p)))
    }
}

/// A file that a tool is changing. The tools of other chats don't get to it until this is
/// dropped, so nothing in between may wait for anything else.
pub struct Changing<'a> {
    ctx: &'a ToolCtx,
    changes: MutexGuard<'a, Option<Recorder>>,
    /// None in the terminal.
    file: Option<Held>,
    kind: Option<Kind>,
}

impl Changing<'_> {
    /// Does it still hold what the tool worked with?
    pub fn holds(&self, p: &Path, bytes: &[u8]) -> bool {
        self.file.is_none() || std::fs::read(p).is_ok_and(|now| now == bytes)
    }

    /// Write it, so that it can be reverted. `p` is the path it was made with.
    pub fn write(&mut self, p: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        let found = match self.changes.as_mut() {
            Some(r) => r.touch(p).with_context(|| format!("{} was left unchanged, because no copy for Revert could be kept", p.display()))?,
            None if self.file.is_some() => std::fs::read(p).ok(),
            None => None,
        };
        let write = || {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(p, bytes)
        };
        // A folder without files can go in between: another chat's revert removes those that it made.
        let gone = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { write() } else { Err(e) };
        write().or_else(gone)?;
        let Some(file) = &self.file else { return Ok(()) };
        let left = Some(bytes);
        let (tick, kind) = journal::wrote(&self.ctx.chat, file, changes::fingerprint(&found), changes::fingerprint(&left));
        if let Some(r) = self.changes.as_mut() {
            r.left(&file.path, &left, tick);
        }
        self.kind = kind;
        Ok(())
    }

    /// Lets go of the file, then tells the other sessions what happened to it.
    pub fn done(self) {
        let news = self.file.as_ref().zip(self.kind).map(|(file, kind)| (file.path.clone(), kind));
        let chat = &self.ctx.chat;
        drop((self.changes, self.file));
        changes::tell(chat, news.into_iter().collect());
    }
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

/// What models get wrong in the shell of this machine.
fn shell_notes() -> String {
    let notes = if cfg!(windows) {
        " It is Windows PowerShell 5.1, which has no sed and no awk, and only simple forms of ls -la, head, tail, grep, touch and which. Write curl.exe for curl, Remove-Item -Recurse -Force for rm -rf, and a \
         here-string (@' and '@, each on a line of its own) for a heredoc."
    } else {
        ""
    };
    format!("The shell is {} on this machine; write commands in its syntax.{notes}", shell_name())
}

/// Only where somebody can answer.
pub fn question_spec() -> ToolSpec {
    spec("AskUser",
        "Ask the user one question and wait for the answer. They choose one of your options or write their own answer. Only for decisions that are theirs and that change what you do next.",
        json!({"type":"object","properties":{
            "question":{"type":"string","description":"One short, complete question in the user's language"},
            "options":{"type":"array","description":"2 to 4 different answers; the one you recommend first","items":{"type":"object","properties":{
                "label":{"type":"string","description":"The answer, 1 to 5 words"},
                "description":{"type":"string","description":"What it means, in a few words"}},
                "required":["label"],"additionalProperties":false}},
            "multiple":{"type":"boolean","description":"More than one can be chosen"}},
            "required":["question","options"],"additionalProperties":false}))
}

async fn ask_user(ctx: &ToolCtx, input: &Value, sink: &Sink) -> anyhow::Result<ToolOutput> {
    let q = Question::read(input).map_err(anyhow::Error::msg)?;
    if !ctx.perms.can_ask() {
        anyhow::bail!("nobody can answer now; choose what is most sensible yourself, and say what you chose");
    }
    Ok(ToolOutput::ok(match ctx.perms.ask(&q, sink, &ctx.cancel).await {
        Some(said) => format!("The user answered: {said}"),
        None => "The user skipped the question. Choose what is most sensible yourself, and say what you chose.".into(),
    }))
}

/// Tool specs. `sub_agent` excludes TodoWrite and GenerateImage.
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
            "Find files by glob pattern (e.g. \"**/*.rs\", \"src/**/mod.rs\"). Respects .gitignore and leaves out folders of packages and build output (node_modules, target...) unless the pattern or path names them. Results sorted by modification time, newest first.",
            json!({"type":"object","properties":{
                "pattern":{"type":"string"},"path":{"type":"string","description":"Directory to search (default cwd)"}},
                "required":["pattern"],"additionalProperties":false})),
        spec("Grep",
            "Search file contents with a regular expression (Rust regex syntax). Searches the same files as Glob. output_mode: files_with_matches (default), content (matching lines with line numbers), or count.",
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
            &format!("Run a shell command in the working directory and return stdout, stderr and the exit code. {} Use for builds, tests, git and package managers - not for reading or searching files (use Read/Grep/Glob). Every call starts a new shell in the working directory: a `cd` or a variable is gone in the next one. Nothing can be typed in, so use the flags that answer questions (--yes). After timeout_ms (default 120000, max 600000) it goes on in the background. Start what doesn't end by itself, like a server or a watcher, with background: true.", shell_notes()),
            json!({"type":"object","properties":{
                "command":{"type":"string"},
                "description":{"type":"string","description":"5-10 word summary of what the command does"},
                "timeout_ms":{"type":"integer"},
                "background":{"type":"boolean","description":"Let it run on and return at once, with a number for BashOutput"}},
                "required":["command"],"additionalProperties":false})),
        spec("BashOutput",
            "Read what a background command (Bash with background: true) has printed since you last looked, and see whether it still runs. Stop those you no longer need.",
            json!({"type":"object","properties":{
                "id":{"type":"integer","description":"The number that Bash returned"},
                "wait_ms":{"type":"integer","description":"Wait up to this long for it to end first (max 120000)"},
                "stop":{"type":"boolean","description":"End the command"}},
                "required":["id"],"additionalProperties":false})),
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
    // Only in the app's window, which has the browser.
    if crate::browser::for_agents() {
        v.extend(crate::browser::tool::specs());
    }
    if !sub_agent {
        if crate::terminal::for_agents() {
            v.push(crate::terminal::spec());
        }
        v.push(spec("TodoWrite",
            "Maintain a task list for multi-step work. Send the whole list each time; exactly one item should be in_progress while you work.",
            json!({"type":"object","properties":{"todos":{"type":"array","items":{"type":"object","properties":{
                "content":{"type":"string"},
                "status":{"type":"string","enum":["pending","in_progress","completed"]}},
                "required":["content","status"],"additionalProperties":false}}},
                "required":["todos"],"additionalProperties":false})));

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
    let replaced = put_picture(ctx, &path, &g.bytes)?;
    let ext = crate::images::extension(g.media_type);
    let mut msg = format!("Saved a {} image ({} KB) to {}", ext.to_uppercase(), g.bytes.len() / 1024, path.display());
    let actual_ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if actual_ext != ext && !(ext == "jpg" && actual_ext == "jpeg") {
        msg.push_str(&format!("\nNote: the data is {ext}, but the file name ends in .{actual_ext}."));
    }
    if let Some(r) = g.revised_prompt {
        msg.push_str(&format!("\nPrompt used by the server: {r}"));
    }
    if replaced {
        msg.push_str("\nNote: another chat had changed this file, and you hadn't seen that. Your picture has taken its place. Tell the user.");
    }
    Ok(ToolOutput::ok(msg))
}

/// Save a picture. True when it takes the place of what another chat did meanwhile: making one
/// takes a while, and nobody holds the file then. Revert brings that back.
pub(crate) fn put_picture(ctx: &ToolCtx, path: &Path, bytes: &[u8]) -> anyhow::Result<bool> {
    let mut target = ctx.change(path);
    let replaced = path.exists() && journal::by_others(ctx, path).iter().any(|t| t.unseen);
    target.write(path, bytes)?;
    let then = (journal::tick(), journal::look(path));
    target.done(); // the feed gets the clash, as long as this counts as unseen
    ctx.see(path, false, then);
    Ok(replaced)
}

/// One-line human summary of a tool call, for the transcript.
pub fn summarize(name: &str, input: &Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let arg = match name {
        "Read" | "Write" | "Edit" | "GenerateImage" => s("file_path"),
        "Glob" | "Grep" => s("pattern"),
        "LS" => s("path"),
        "Bash" => s("command"),
        "BashOutput" => format!("{}{}", input["id"].as_u64().map_or(s("id"), |n| n.to_string()), if input["stop"].as_bool() == Some(true) { ", stop" } else { "" }),
        "WebFetch" => s("url"),
        "WebSearch" => s("query"),
        "PortScan" => format!("{} ports {}", s("host"), input["ports"].as_str().unwrap_or("(default)")),
        "WebAudit" => s("url"),
        "BrowserOpen" | "BrowserRead" | "BrowserAct" => crate::browser::tool::summary(name, input),
        "TerminalRead" => input["terminal"].as_u64().map(|n| n.to_string()).unwrap_or_default(),
        "Agent" => match input["agent"].as_str().map(str::trim).filter(|a| !a.is_empty()) {
            Some(agent) => format!("{agent}: {}", s("description")),
            None => s("description"),
        },
        "Skill" => s("skill"),
        "Memory" => format!("{}: {}", s("action"), if input["text"].is_string() { s("text") } else { s("id") }),
        "Planner" => format!("{}: {}", s("action"), ["title", "id", "query", "from"].iter().map(|k| s(k)).find(|v| !v.is_empty()).unwrap_or_default()),
        "Sessions" => format!("{}: {}", s("action"), if input["text"].is_string() { s("text") } else { s("session") }).trim_end_matches([':', ' ']).to_string(),
        n if n.starts_with("mcp__") => crate::mcp::summary_arg(input),
        "AskUser" => s("question"),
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
        "Bash" if input["background"].as_bool() == Some(true) => format!("{}\n\n(It runs on in the background until it ends or is stopped.)", s("command")),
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

/// Do something that can take long without an `await`: search a large folder, or look for one on a
/// computer that doesn't answer, which takes 20 seconds. Whatever else this thread has to do goes
/// on in another one meanwhile; otherwise a few of these at once stop the whole app.
pub fn aside<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(work),
        _ => work(), // most unit tests have one thread only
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
    let about = match name {
        "TerminalRead" => Some(crate::terminal::about(input)),
        n if crate::browser::tool::is_tool(n) => Some(crate::browser::tool::about(&ctx.chat, &ctx.cwd, n, input)),
        _ => None,
    };
    let about = match about.transpose() {
        Ok(about) => about,
        Err(e) => return ToolOutput::err(format!("{e:#}")),
    };
    let (summary, detail) = (summarize(name, input), about.as_ref().map_or_else(|| approval_detail(name, input), |a| a.detail.clone()));
    let subject = about.as_ref().map_or_else(|| subject(name, input), |a| &a.subject);
    let path = match name {
        "Read" | "Write" | "Edit" | "GenerateImage" => Some(ctx.resolve(subject)),
        "Glob" | "Grep" | "LS" if !subject.is_empty() => Some(ctx.resolve(subject)),
        _ => None,
    };
    // Before the user is asked about it: another session may have changed the file.
    let mut warning = None;
    if let Some(path) = path.as_deref().filter(|_| matches!(name, "Write" | "Edit" | "GenerateImage")) {
        match aside(|| activity::before_write(&ctx.chat, path, &journal::by_others(ctx, path))) {
            Before::Go => {}
            Before::Warn(w) => warning = Some(w),
            Before::Stop(why) => return ToolOutput::err(why),
        }
    }
    let note = warning.as_deref().or(about.as_ref().and_then(|a| a.note.as_deref()));
    let site = about.as_ref().and_then(|a| a.site.as_deref());
    let action = Action { tool: name, subject, summary: &summary, detail: &detail, path: path.as_deref(), cwd: &ctx.cwd, site, note };
    if let Decision::Deny(reason) = ctx.perms.check(&action, sink, &ctx.cancel).await {
        return ToolOutput::err(reason);
    }
    let files = |run: fn(&ToolCtx, &Value) -> anyhow::Result<ToolOutput>| aside(|| run(ctx, input));
    let written = path.as_deref().filter(|_| matches!(name, "Write" | "Edit")).and_then(|p| aside(|| syntax::Checked::new(p)));
    let result = match name {
        "Read" if path.as_deref().is_some_and(|p| aside(|| crate::documents::is_document(p))) => fs::read_document(ctx, input).await,
        "Read" => files(fs::read),
        "Write" => files(fs::write),
        "Edit" => files(fs::edit),
        "Glob" => files(fs::glob),
        "Grep" => files(fs::grep),
        "LS" => files(fs::ls),
        "Bash" if input["background"].as_bool() == Some(true) => background::start(ctx, input).await,
        "Bash" => shell::bash(ctx, input).await,
        "BashOutput" => background::output(ctx, input).await,
        "WebFetch" => web::fetch(ctx, input).await,
        "WebSearch" => search::run(ctx, input).await,
        "PortScan" => net::scan(ctx, input).await,
        "WebAudit" => webaudit::audit(ctx, input).await,
        // With what was approved: by now the user may have another tab or terminal in front.
        n if crate::browser::tool::is_tool(n) => crate::browser::tool::run(ctx, n, input, about.as_ref()).await,
        "TerminalRead" => crate::terminal::read(input, about.as_ref()),
        "TodoWrite" => todo_write(ctx, input),
        "GenerateImage" => generate_image(ctx, input).await,
        "Skill" => crate::skills::run_tool(ctx, input),
        "Memory" => crate::memory::run_tool(input),
        "Planner" => crate::planner::run_tool(input, &ctx.planned),
        "Sessions" => sessions::run(ctx, input),
        "AskUser" => ask_user(ctx, input, sink).await,
        n if n.starts_with("mcp__") => {
            let run = if crate::mcp::is_read_only(n) { None } else { ctx.before_command().await };
            let out = crate::mcp::call(n, input, &ctx.cancel).await;
            ctx.after_command(run).await;
            out
        }
        "Agent" => crate::agent::run_sub_agent(ctx.clone(), input.clone(), sink.clone()).await,
        other => Err(anyhow::anyhow!("unknown tool `{other}`")),
    };
    let mut out = result.unwrap_or_else(|e| ToolOutput::err(format!("{e:#}")));
    if let Some(written) = written.filter(|_| !out.is_error) {
        out.content.push_str(&written.note().await.unwrap_or_default());
    }
    if let Some(w) = warning.filter(|_| !out.is_error) {
        out.content.push_str(&format!("\n\n{w}"));
    }
    // Read ends with a whole line, and says how to go on.
    if name != "Read" {
        out.content = clip(&out.content, ctx.at_once(usize::MAX));
    }
    out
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
        chat: name.to_string(),
        cwd: dir.clone(),
        router: Arc::new(RwLock::new(Arc::new(Router::from_config(&config).unwrap()))),
        perms: Arc::new(Permissions::new(&config.permissions, crate::permissions::Approver::Deny)),
        config: Arc::new(config),
        cancel: Arc::new(AtomicBool::new(false)),
        read_files: Default::default(),
        todos: Default::default(),
        changes: Default::default(),
        planned: Default::default(),
        asker: Default::default(),
        background: Default::default(),
        room: Default::default(),
    };
    (ctx, dir)
}

/// Two chats that work in one folder, "<name>-a" and "<name>-b", each in the middle of a
/// reply. Their records are beside that folder. Returns it with the one to delete.
#[cfg(test)]
pub(crate) fn test_chats(name: &str) -> ([Arc<ToolCtx>; 2], PathBuf, PathBuf) {
    let (_, dir) = test_ctx(&format!("{name}-chats"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chats = ["a", "b"].map(|c| {
        let (mut ctx, own) = test_ctx(&format!("{name}-{c}"));
        let _ = std::fs::remove_dir_all(own);
        ctx.cwd = ws.clone();
        *ctx.changes.lock().unwrap() = Some(Recorder::new(&dir.join(&ctx.chat)));
        Arc::new(ctx)
    });
    (chats, ws, dir)
}

/// The reply of a chat from `test_chats` ends: the files it changed, with a "*" when shared.
#[cfg(test)]
pub(crate) fn test_end(ctx: &ToolCtx, dir: &Path) -> Vec<String> {
    let r = ctx.changes.lock().unwrap().take().unwrap();
    let id = r.finish("").0.unwrap_or_default();
    let files = changes::view(&dir.join(&ctx.chat), &id, &ctx.cwd).map(|v| v.files).unwrap_or_default();
    let mut names: Vec<_> = files.iter().map(|f| format!("{} {}{}", f.kind, f.path, if f.shared { "*" } else { "" })).collect();
    names.sort();
    names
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn long_work_leaves_the_other_tasks_their_turn() {
        // One thread for everything, as on a computer with one core.
        let busy = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let ((begun, has_begun), (other, other_came)) = (channel(), channel());
        let work = busy.spawn(async move {
            aside(|| {
                begun.send(()).unwrap();
                other_came.recv_timeout(Duration::from_secs(20)).is_ok()
            })
        });
        has_begun.recv().unwrap();
        busy.spawn(async move { other.send(()) });
        assert!(busy.block_on(work).unwrap(), "nothing else went on meanwhile");
        // Where there is nobody to go on, it is simply done.
        let alone = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_eq!((alone.block_on(async { aside(|| 1) }), aside(|| 2)), (1, 2));
    }
}
