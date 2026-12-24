//! The agent loop: call the routed model, run the tools it asks for, feed
//! results back, repeat until it ends its turn.
//!
//! Output goes through a `Sink` of `AgentEvent`s so the same loop drives the
//! terminal REPL and the web UI.

use crate::tools::{self, ToolCtx, ToolOutput};
use crate::types::{Block, Event, Message, Params, Request, Role, StopReason, ToolSpec, Usage};
use crate::ui;
use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Text { text: String },
    Thinking { text: String },
    /// One model call finished (the next text starts a new paragraph).
    StepEnd,
    ToolCall { id: String, name: String, summary: String, input: Value },
    ToolResult { id: String, name: String, content: String, is_error: bool },
    /// A tool call made by a sub-agent.
    SubTool { summary: String },
    /// Web UI only: the gate is waiting for an answer to approval `id`.
    Permission {
        id: String,
        tool: String,
        summary: String,
        /// All of what is being approved; `summary` is only its first line.
        detail: String,
        /// Why this call is special (a path outside the workspace...).
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// What "always allow" would cover; None when it isn't offered.
        #[serde(skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    /// Web UI only: approval `id` was answered (or timed out, or the turn stopped).
    PermissionResolved { id: String, allowed: bool },
    /// The reply streamed since the last step is void; the model starts it over.
    Restart,
    Notice { text: String },
}

pub type Sink = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// Takes the next message the user wrote while the reply was running: its text
/// and images.
pub type Inbox = Arc<dyn Fn() -> Option<(String, Vec<Block>)> + Send + Sync>;

/// Renders agent events to the terminal.
pub fn terminal_sink() -> Sink {
    // (in_thinking, started_text)
    let state = Mutex::new((false, false));
    Arc::new(move |ev| {
        let mut st = state.lock().unwrap();
        let end_thinking = |st: &mut (bool, bool)| {
            if st.0 {
                println!("{}", ui::RESET);
                st.0 = false;
            }
        };
        match ev {
            AgentEvent::Thinking { text } => {
                if !st.0 {
                    print!("\n{}✻ ", ui::DIM);
                    st.0 = true;
                }
                print!("{text}");
            }
            AgentEvent::Text { text } => {
                end_thinking(&mut st);
                if !st.1 {
                    print!("\n{}●{} ", ui::CYAN, ui::RESET);
                    st.1 = true;
                }
                print!("{text}");
            }
            AgentEvent::StepEnd => {
                end_thinking(&mut st);
                if st.1 {
                    println!();
                }
                st.1 = false;
            }
            AgentEvent::ToolCall { summary, .. } => {
                println!("{}●{} {}{summary}{}", ui::GREEN, ui::RESET, ui::BOLD, ui::RESET);
            }
            AgentEvent::ToolResult { name, content, is_error, .. } => {
                let color = if is_error { ui::RED } else { ui::DIM };
                let shown = if name == "TodoWrite" { content } else { ui::preview(&content, 6) };
                println!("{color}{}{}", ui::indent(&shown, "  ⎿ ", "    "), ui::RESET);
            }
            AgentEvent::SubTool { summary } => println!("  {}↳ {summary}{}", ui::DIM, ui::RESET),
            AgentEvent::Restart => {
                end_thinking(&mut st);
                println!("\n{}[the reply was cut off and starts over]{}", ui::YELLOW, ui::RESET);
                st.1 = false;
            }
            AgentEvent::Notice { text } => println!("{}[{text}]{}", ui::YELLOW, ui::RESET),
            AgentEvent::Permission { .. } | AgentEvent::PermissionResolved { .. } => {}
        }
        ui::flush();
    })
}

pub struct Agent {
    pub ctx: Arc<ToolCtx>,
    pub messages: Vec<Message>,
    /// Earlier replies in `messages` that changed files (web UI).
    pub turns: Vec<crate::changes::TurnMark>,
    /// How earlier replies came about when the chat's model is "climb" (web UI).
    pub climbs: Vec<crate::climb::Climb>,
    /// Index of the message the current reply answers.
    pub turn_start: usize,
    pub model: String,
    pub usage: Usage,
    /// The tokens of each call the current reply made to `model`.
    pub calls: Vec<Usage>,
    pub last_prompt_tokens: u64,
    /// Decode speed of the last turn's output, in tokens per second.
    pub last_tps: Option<f64>,
    pub sink: Sink,
    /// Asked between two steps for messages to add to the running turn (web UI).
    pub inbox: Option<Inbox>,
    /// Plain chat: no tools, general-assistant system prompt.
    pub chat_mode: bool,
    /// Generation parameters from the web UI settings.
    pub params: Params,
    /// System prompt the user set in the web UI (added to the built-in one).
    user_system: String,
    system: String,
    tools: Vec<ToolSpec>,
    /// The instructions and tools that the thinking in `messages` was made with.
    thinking_for: Option<u64>,
    sub_agent: bool,
    /// Chat mode: the model rejected tools once (the Memory tool), so send none.
    no_tools: bool,
}

/// An agent's conversation at one moment.
pub struct Snapshot {
    messages: Vec<Message>,
    turns: Vec<crate::changes::TurnMark>,
    climbs: Vec<crate::climb::Climb>,
    last_prompt_tokens: u64,
    thinking_for: Option<u64>,
    read_files: std::collections::HashSet<std::path::PathBuf>,
    todos: Vec<tools::Todo>,
}

/// Names of instruction files in a folder, the one that is made first.
pub const INSTRUCTION_FILES: [&str; 4] = ["LUMEN.md", "AGENTS.md", "CLAUDE.md", "ORION.md"];

/// The instruction files that count in `cwd`, the closest last.
pub fn instruction_files(cwd: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut found = Vec::new();
    let home = crate::config::home_dir();
    // LUMEN.md is the current name; ORION.md is read from installs before the rename.
    for name in ["LUMEN.md", "ORION.md"] {
        let p = home.join(name);
        if let Ok(t) = std::fs::read_to_string(&p) {
            found.push((p, t));
        }
    }
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse(); // outermost first, project-local last (highest priority)
    for d in dirs {
        for name in ["AGENTS.md", "LUMEN.md", "ORION.md", "CLAUDE.md"] {
            let p = d.join(name);
            if let Ok(t) = std::fs::read_to_string(&p) {
                found.push((p, t));
            }
        }
    }
    found
}

fn memory_files(cwd: &Path) -> String {
    instruction_files(cwd)
        .into_iter()
        .map(|(p, t)| format!("<memory path=\"{}\">\n{}\n</memory>", p.display(), t.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn chat_system_prompt(model: &str) -> String {
    format!(
        "You are a helpful, knowledgeable assistant. Answer clearly and accurately; use GitHub-flavoured \
         Markdown (headings, lists, tables, fenced code blocks with a language tag) when it helps. \
         Say so when you are unsure.\n\nDate: {}\nModel: {model}\n",
        chrono::Local::now().format("%Y-%m-%d")
    )
}

pub fn system_prompt(cwd: &Path, model: &str, sub_agent: bool) -> String {
    let is_git = cwd.ancestors().any(|d| d.join(".git").exists());
    let date = chrono::Local::now().format("%Y-%m-%d");
    let role = if sub_agent {
        "You are a sub-agent working for a coding agent. Complete the delegated task using your tools, \
         then reply with a concise, factual report: what you found, with file paths and line numbers. \
         Your final message is all the caller sees."
    } else {
        "You are Lumen, an autonomous software engineering agent. You help with coding tasks: reading and \
         explaining code, fixing bugs, implementing features, refactoring, running builds and tests, and using git."
    };
    let mut s = format!(
        "{role}

# How to work
- Understand before changing: use Glob/Grep/Read to find the relevant code; read files before editing them.
- Make focused changes that match the surrounding style. Prefer Edit for existing files; don't create files you don't need.
- Verify your work: build, run tests or run the program when it is feasible, and fix what fails. \
  Run the tests after your last edit, as a command of their own without pipes or redirects (they hide the exit code, \
  and long output is shortened for you), and say that something passes only when you saw it pass.
- For multi-step work keep a task list with TodoWrite and keep it current.
- Use the Agent tool to delegate broad searches so your own context stays focused.
- Run independent read-only tool calls in the same response when you can.
- Never invent file contents, command output or APIs; check with tools.
- Be careful with destructive or outward-facing actions (deleting data, force-pushing, publishing, sending messages): \
  ask the user first unless they explicitly asked for it.
- If a tool call is denied, adapt; don't retry the same call unchanged.

# Communicating
- Be concise and direct. Use GitHub-flavoured Markdown; refer to code as `path:line`.
- When you finish, say what you changed and how you verified it; say plainly if something failed or was skipped.

# Environment
- Working directory: {cwd}
- Git repository: {git}
- Platform: {os} ({arch}); shell for the Bash tool: {shell}
- Date: {date}
- Model: {model}
",
        cwd = cwd.display(),
        git = if is_git { "yes" } else { "no" },
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        shell = tools::shell_name(),
    );
    let mem = memory_files(cwd);
    if !mem.is_empty() {
        s.push_str("\n# Project instructions (memory files)\nFollow these instructions; they come from the user.\n\n");
        s.push_str(&mem);
        s.push('\n');
    }
    s
}

impl Agent {
    pub fn new(ctx: Arc<ToolCtx>, model: String, sub_agent: bool, sink: Sink) -> Self {
        let mut a = Agent {
            ctx,
            messages: Vec::new(),
            turns: Vec::new(),
            climbs: Vec::new(),
            turn_start: 0,
            model,
            usage: Usage::default(),
            calls: Vec::new(),
            last_prompt_tokens: 0,
            last_tps: None,
            sink,
            inbox: None,
            chat_mode: false,
            params: Params::default(),
            user_system: String::new(),
            system: String::new(),
            tools: Vec::new(),
            thinking_for: None,
            sub_agent,
            no_tools: false,
        };
        a.rebuild_prompt();
        a
    }

    fn rebuild_prompt(&mut self) {
        if self.chat_mode {
            self.system = chat_system_prompt(&self.model);
            self.tools = Vec::new();
        } else {
            self.system = system_prompt(&self.ctx.cwd, &self.model, self.sub_agent);
            self.tools = tools::specs(self.sub_agent, &self.ctx.config.search);
            if !self.sub_agent {
                // Skills the model may load by itself (the user runs any with /name).
                let section = crate::skills::prompt_section(&self.ctx.cwd);
                if !section.is_empty() {
                    self.system.push_str(&section);
                    self.tools.push(crate::skills::tool_spec());
                }
                // Tools of the connected MCP servers (~/.lumen/mcp.json).
                self.tools.extend(crate::mcp::tool_specs());
            }
        }
        if !self.sub_agent {
            // What Lumen remembers about the user, in every chat.
            let tool = crate::memory::tool_enabled() && !(self.chat_mode && self.no_tools);
            self.system.push_str(&crate::memory::prompt_section(tool));
            if tool {
                self.tools.push(crate::memory::tool_spec());
            }
        }
        let custom = self.user_system.trim();
        if !custom.is_empty() {
            self.system.push_str("\n# Instructions from the user\nFollow these; they come from the user's settings and, when the chat is in a project, from that project.\n\n");
            self.system.push_str(custom);
            self.system.push('\n');
        }
    }

    /// Set the user's own system prompt (web UI settings); empty clears it.
    pub fn set_user_system(&mut self, s: &str) {
        if self.user_system != s {
            self.user_system = s.to_string();
            self.rebuild_prompt();
        }
    }

    pub fn set_model(&mut self, model: String) {
        self.model = model;
        self.rebuild_prompt();
    }

    pub fn set_chat_mode(&mut self, chat: bool) {
        self.chat_mode = chat;
        self.rebuild_prompt();
    }

    fn emit(&self, ev: AgentEvent) {
        (self.sink)(ev)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            messages: self.messages.clone(),
            turns: self.turns.clone(),
            climbs: self.climbs.clone(),
            last_prompt_tokens: self.last_prompt_tokens,
            thinking_for: self.thinking_for,
            read_files: self.ctx.read_files.lock().unwrap().clone(),
            todos: self.ctx.todos.lock().unwrap().clone(),
        }
    }

    /// Forget everything since `s`, except the tokens used.
    pub fn restore(&mut self, s: Snapshot) {
        self.messages = s.messages;
        self.turns = s.turns;
        self.climbs = s.climbs;
        self.last_prompt_tokens = s.last_prompt_tokens;
        self.thinking_for = s.thinking_for;
        *self.ctx.read_files.lock().unwrap() = s.read_files;
        *self.ctx.todos.lock().unwrap() = s.todos;
    }

    /// Claude refuses thinking from earlier replies when the instructions or tools
    /// have changed since: another model, a new day, an edited memory file. The
    /// replies make sense without it, so leave it out then.
    fn drop_outdated_thinking(&mut self) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.system.hash(&mut h);
        for t in &self.tools {
            (&t.name, &t.description, t.input_schema.to_string()).hash(&mut h);
        }
        let now = Some(h.finish());
        if self.thinking_for != now {
            for m in &mut self.messages {
                m.content.retain(|b| !matches!(b, Block::Opaque { .. }));
            }
            self.thinking_for = now;
        }
    }

    fn push_user(&mut self, blocks: Vec<Block>) {
        match self.messages.last_mut() {
            Some(m) if m.role == Role::User => m.content.extend(blocks),
            _ => self.messages.push(Message { role: Role::User, content: blocks }),
        }
    }

    /// Roughly how much of the model's context the conversation takes, in tokens.
    pub fn context_used(&self) -> u64 {
        let tools: usize = self.tools.iter().map(|t| t.description.len() + t.input_schema.to_string().len()).sum();
        let estimate = message_tokens(&self.messages) + ((self.system.len() + tools) / 4) as u64;
        // The last call's own count, plus what was added since (tool results).
        let since = self.messages.iter().rposition(|m| m.role == Role::Assistant).map_or(0, |i| i + 1);
        let counted = match self.last_prompt_tokens {
            0 => 0,
            n => n + message_tokens(&self.messages[since..]),
        };
        estimate.max(counted)
    }

    /// `adding`: the tokens about to be added to the conversation.
    fn should_compact(&self, adding: u64) -> bool {
        let limit = self.ctx.config.compact_at(&self.model);
        self.messages.len() > 2
            && self.context_used() + adding > limit
            // Otherwise it's the instructions and tools that fill a small
            // context, and compacting before every step would not help.
            && message_tokens(&self.messages) > limit / 4
    }

    /// Replace the history with a model-written summary.
    pub async fn compact(&mut self, focus: Option<&str>) -> Result<()> {
        if self.messages.is_empty() {
            return Ok(());
        }
        if !self.sub_agent {
            self.emit(AgentEvent::Notice { text: "compacting conversation…".into() });
        }
        let mut history = self.messages.clone();
        let mut ask = String::from(
            "Summarize this conversation so far so that work can continue without it. Include: the user's \
             requests and goals, key decisions, files read or changed (with paths), commands run and their \
             outcomes, errors and how they were resolved, and exactly what remains to be done next. \
             Be specific and complete; omit pleasantries.",
        );
        if let Some(f) = focus {
            ask.push_str(&format!("\nFocus especially on: {f}"));
        }
        close_tool_calls(&mut history, "(skipped)");
        // The replies say what mattered in them, and the task model may not see images.
        drop_tool_images(&mut history, 0, "left out of the summary");
        match history.last_mut() {
            Some(m) if m.role == Role::User => m.content.push(Block::Text { text: ask }),
            _ => history.push(Message::user_text(ask)),
        }
        // The task model writes the summary, unless only the chat's own model has
        // room for the whole conversation.
        let cfg = &self.ctx.config;
        let room = |model: &str| cfg.context_window_for(model).saturating_sub(cfg.max_tokens_for(model).min(8000) as u64);
        let (fast, size) = (cfg.fast_model(), self.context_used());
        let model = if size <= room(fast) || room(fast) >= room(&self.model) { fast } else { &self.model }.to_string();
        shorten_results(&mut history, room(&model).saturating_sub((self.system.len() / 4) as u64));
        let max_tokens = cfg.max_tokens_for(&model).min(8000);
        let req = Request { system: &self.system, messages: &history, tools: &[], max_tokens, params: None, cache: false };
        let c = self.ctx.router().complete(&model, &req, &mut |_| {}, &self.ctx.cancel).await?;
        self.usage.add(&c.usage);
        let summary: String = c
            .blocks
            .iter()
            .filter_map(|b| if let Block::Text { text } = b { Some(text.as_str()) } else { None })
            .collect::<Vec<_>>()
            .join("\n");
        if summary.trim().is_empty() {
            bail!("compaction produced an empty summary");
        }
        self.messages = vec![
            Message::user_text(format!("{COMPACT_MARKER}\n\n{summary}")),
            Message::assistant_text("Understood. I have the context from the summary and will continue from there."),
        ];
        self.last_prompt_tokens = 0;
        // The replies these belong to are gone from the history.
        self.turns.clear();
        self.climbs.clear();
        self.turn_start = 0;
        Ok(())
    }

    /// Run one user turn to completion. Returns the final assistant text.
    pub async fn run_turn(&mut self, input: String) -> Result<String> {
        self.run_turn_with(input, Vec::new()).await
    }

    /// Compact when the context is nearly full. A failure is not the end of the
    /// turn (the next request may still fit), a Stop is.
    async fn compact_if_needed(&mut self, adding: u64) -> Result<bool> {
        if !self.should_compact(adding) {
            return Ok(false);
        }
        match self.compact(None).await {
            Ok(()) => Ok(true),
            Err(_) if self.ctx.cancel.load(Ordering::Relaxed) => bail!("interrupted"),
            Err(e) => {
                self.emit(AgentEvent::Notice { text: format!("could not compact the conversation: {e:#}") });
                Ok(false)
            }
        }
    }

    /// Like `run_turn`, with attached images (`Block::Image`) sent before the text.
    ///
    /// The caller clears `ctx.cancel` before the turn: clearing it here would
    /// lose a Stop that arrives while the turn is being set up.
    pub async fn run_turn_with(&mut self, input: String, images: Vec<Block>) -> Result<String> {
        self.last_tps = None;
        self.calls.clear();
        self.turn_start = self.messages.len();
        if !self.sub_agent {
            // MCP servers still starting (e.g. right after launch) get a moment.
            tokio::select! {
                _ = crate::mcp::wait_starting(std::time::Duration::from_secs(15)) => {}
                _ = wait_cancel(&self.ctx.cancel) => {}
            }
            self.rebuild_prompt(); // picks up skills and memory files added since the last turn
        }
        self.drop_outdated_thinking();
        // `/name args` runs a skill: its instructions travel with the user's text.
        let skill = match crate::skills::expand(&self.ctx.cwd, &input) {
            Some(r) => Some(r?),
            None => None,
        };
        let message = Message { role: Role::User, content: user_blocks(input, images, skill) };
        let compacted = self.compact_if_needed(message_tokens(std::slice::from_ref(&message))).await;
        self.push_user(message.content);
        self.turn_start = self.messages.len() - 1;
        compacted?; // stopped: the message stays in the history all the same
        let max_steps = self.ctx.config.max_steps;
        let mut final_text = String::new();

        for step in 0..max_steps {
            // Keep the pending tool results; they get summarised too.
            if step > 0 && self.compact_if_needed(0).await? {
                self.push_user(vec![Block::Text { text: "Continue the task where you left off.".into() }]);
            }
            let sink = self.sink.clone();
            // The text streamed so far, kept in the history when the call is cut short.
            let partial: Arc<Mutex<String>> = Arc::default();
            let partial_in = partial.clone();
            let quiet = self.sub_agent;
            // First streamed token of this call; the span to the end is the decode time.
            let first_token: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
            let first_token_in = first_token.clone();
            let mut on = move |ev: Event<'_>| {
                match &ev {
                    Event::Text(t) => partial_in.lock().unwrap().push_str(t),
                    Event::Restart => partial_in.lock().unwrap().clear(),
                    _ => {}
                }
                if quiet {
                    return;
                }
                match ev {
                    Event::Thinking(t) => {
                        let mut ft = first_token_in.lock().unwrap();
                        if ft.is_none() {
                            *ft = Some(std::time::Instant::now());
                        }
                        drop(ft);
                        sink(AgentEvent::Thinking { text: t.to_string() })
                    }
                    Event::Text(t) => {
                        let mut ft = first_token_in.lock().unwrap();
                        if ft.is_none() {
                            *ft = Some(std::time::Instant::now());
                        }
                        drop(ft);
                        sink(AgentEvent::Text { text: t.to_string() })
                    }
                    Event::Restart => {
                        *first_token_in.lock().unwrap() = None;
                        sink(AgentEvent::Restart)
                    }
                    Event::Notice(n) => sink(AgentEvent::Notice { text: n.to_string() }),
                    Event::ToolStart(_) => {}
                }
            };
            let req = Request {
                system: &self.system,
                messages: &self.messages,
                tools: &self.tools,
                max_tokens: self.ctx.config.max_tokens_for(&self.model),
                params: if self.params.is_empty() { None } else { Some(&self.params) },
                cache: true,
            };
            let router = self.ctx.router();
            let call_start = std::time::Instant::now();
            let mut result = router.complete(&self.model, &req, &mut on, &self.ctx.cancel).await;
            // Chat mode only offers the Memory tool; a model without tool support gets none.
            if let Err(e) = &result {
                if self.chat_mode && !self.tools.is_empty() && !self.ctx.cancel.load(Ordering::Relaxed) && format!("{e:#}").to_lowercase().contains("tool") {
                    self.no_tools = true;
                    self.rebuild_prompt(); // drops the tool and its instructions
                    let req = Request {
                        system: &self.system,
                        messages: &self.messages,
                        tools: &[],
                        max_tokens: self.ctx.config.max_tokens_for(&self.model),
                        params: if self.params.is_empty() { None } else { Some(&self.params) },
                        cache: true,
                    };
                    result = router.complete(&self.model, &req, &mut on, &self.ctx.cancel).await;
                }
            }
            // A model that can't see images refuses every request that holds one. The
            // user didn't choose to send those of tools, so go on without them.
            if let Err(e) = &result {
                let mut without = self.messages.clone();
                if !self.ctx.cancel.load(Ordering::Relaxed)
                    && refuses_images(&format!("{e:#}"))
                    && drop_tool_images(&mut without, 0, "the model could not be shown images")
                {
                    self.emit(AgentEvent::Notice { text: "the model did not accept the images from tools; going on without them".into() });
                    let req = Request {
                        system: &self.system,
                        messages: &without,
                        tools: &self.tools,
                        max_tokens: self.ctx.config.max_tokens_for(&self.model),
                        params: if self.params.is_empty() { None } else { Some(&self.params) },
                        cache: true,
                    };
                    result = router.complete(&self.model, &req, &mut on, &self.ctx.cancel).await;
                    if result.is_ok() {
                        self.messages = without;
                    }
                }
            }
            drop(on);
            if !quiet {
                self.emit(AgentEvent::StepEnd);
            }
            let completion = match result {
                Ok(c) => c,
                Err(e) => {
                    let text = std::mem::take(&mut *partial.lock().unwrap());
                    if !text.trim().is_empty() {
                        self.messages.push(Message::assistant_text(text));
                    }
                    if self.ctx.cancel.load(Ordering::Relaxed) {
                        bail!("interrupted");
                    }
                    return Err(e);
                }
            };
            self.usage.add(&completion.usage);
            self.calls.push(completion.usage);
            self.last_prompt_tokens = completion.usage.input_tokens + completion.usage.output_tokens;
            // Decode speed: output tokens over the time from the first streamed
            // token to the end of the call. When a server sends everything in
            // one burst the span is ~0, so the whole call time is used instead.
            if completion.usage.output_tokens > 0 {
                let secs = match *first_token.lock().unwrap() {
                    Some(start) if start.elapsed().as_secs_f64() >= 0.02 => start.elapsed().as_secs_f64(),
                    _ => call_start.elapsed().as_secs_f64(),
                };
                if secs >= 0.01 {
                    self.last_tps = Some(completion.usage.output_tokens as f64 / secs);
                }
            }

            if completion.blocks.is_empty() && !matches!(completion.stop, StopReason::Refusal(_)) {
                // Nothing to keep: an empty assistant message breaks later requests.
                self.emit(AgentEvent::Notice { text: "the model returned an empty reply".into() });
                return Ok(final_text);
            }
            let msg = Message { role: Role::Assistant, content: completion.blocks };
            let text = msg.text();
            if !text.is_empty() {
                final_text = text;
            }
            let calls = msg.tool_uses();
            self.messages.push(msg);

            match &completion.stop {
                StopReason::Refusal(cat) => {
                    self.emit(AgentEvent::Notice {
                        text: format!(
                            "The model declined this request{}",
                            if cat.is_empty() { String::new() } else { format!(" (category: {cat})") }
                        ),
                    });
                    // A refused turn can't be continued; drop it from history.
                    self.messages.pop();
                    return Ok(final_text);
                }
                StopReason::MaxTokens if calls.is_empty() => {
                    self.emit(AgentEvent::Notice { text: "response hit max_tokens".into() });
                    return Ok(final_text);
                }
                _ => {}
            }
            if calls.is_empty() {
                return Ok(final_text);
            }

            let mut results = Vec::new();
            for (id, name, input) in calls {
                if self.ctx.cancel.load(Ordering::Relaxed) {
                    results.push(Block::ToolResult { tool_use_id: id, content: INTERRUPTED.into(), is_error: true, images: Vec::new() });
                    continue;
                }
                let summary = tools::summarize(&name, &input);
                self.emit(AgentEvent::ToolCall { id: id.clone(), name: name.clone(), summary, input: input.clone() });
                // A model can name tools it wasn't given (Bash in a plain chat, Agent in a sub-agent).
                if !self.tools.iter().any(|t| t.name == name) {
                    let content = format!("the tool `{name}` is not available in this conversation");
                    self.emit(AgentEvent::ToolResult { id: id.clone(), name: name.clone(), content: content.clone(), is_error: true });
                    results.push(Block::ToolResult { tool_use_id: id, content, is_error: true, images: Vec::new() });
                    continue;
                }
                // Race the tool against Stop: a long command or fetch is abandoned
                // (and the process killed) instead of holding the turn hostage.
                let out: ToolOutput = tokio::select! {
                    out = tools::execute(&self.ctx, &name, &input, &self.sink) => out,
                    _ = wait_cancel(&self.ctx.cancel) => {
                        self.emit(AgentEvent::ToolResult {
                            id: id.clone(),
                            name: name.clone(),
                            content: INTERRUPTED.into(),
                            is_error: true,
                        });
                        results.push(Block::ToolResult { tool_use_id: id, content: INTERRUPTED.into(), is_error: true, images: Vec::new() });
                        continue;
                    }
                };
                self.emit(AgentEvent::ToolResult {
                    id: id.clone(),
                    name: name.clone(),
                    content: out.content.clone(),
                    is_error: out.is_error,
                });
                results.push(Block::ToolResult { tool_use_id: id, content: out.content, is_error: out.is_error, images: out.images });
            }
            self.push_user(results);
            limit_tool_images(&mut self.messages);
            if self.ctx.cancel.load(Ordering::Relaxed) {
                bail!("interrupted");
            }
            // What the user wrote meanwhile goes along with the results.
            while let Some((text, images)) = self.inbox.as_ref().and_then(|next| next()) {
                let skill = crate::skills::expand(&self.ctx.cwd, &text).and_then(|r| {
                    r.map_err(|e| self.emit(AgentEvent::Notice { text: format!("{e:#}") })).ok()
                });
                self.push_user(user_blocks(text, images, skill));
            }
        }
        self.emit(AgentEvent::Notice { text: format!("stopped after {max_steps} steps") });
        Ok(final_text)
    }

    /// Make the history valid after an interrupted turn.
    pub fn repair_after_interrupt(&mut self) {
        close_tool_calls(&mut self.messages, INTERRUPTED);
    }
}

/// A message of the user: images first, then the text, then the skill it runs.
fn user_blocks(text: String, images: Vec<Block>, skill: Option<String>) -> Vec<Block> {
    let mut blocks = images;
    if !text.trim().is_empty() || blocks.is_empty() {
        blocks.push(Block::Text { text });
    }
    blocks.extend(skill.map(|text| Block::Text { text }));
    blocks
}

/// Rough size of `messages` in tokens.
fn message_tokens(messages: &[Message]) -> u64 {
    (messages.iter().map(Message::char_len).sum::<usize>() / 4) as u64
}

/// Cut long tool results in the middle until `history` fits in `room` tokens.
/// For the summary only: one big file can be more than a small model can read.
fn shorten_results(history: &mut [Message], room: u64) {
    for max in [20_000, 8_000, 3_000, 1_000, 300] {
        if message_tokens(history) <= room {
            return;
        }
        for b in history.iter_mut().flat_map(|m| &mut m.content) {
            if let Block::ToolResult { content, .. } = b {
                *content = tools::clip(content, max);
            }
        }
    }
}

/// Every request repeats the images of earlier tool results, and providers limit
/// how many and how much a request may hold (Anthropic: from 21 on, smaller ones).
const MAX_TOOL_IMAGES: usize = 16;
const MAX_TOOL_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// Past a limit, keep only the newest images, up to half of it: dropping one at
/// every step would make the provider's cache useless.
fn limit_tool_images(messages: &mut [Message]) {
    let sizes: Vec<usize> = messages
        .iter()
        .rev()
        .flat_map(|m| m.content.iter().rev())
        .filter_map(|b| if let Block::ToolResult { images, .. } = b { Some(images) } else { None })
        .flat_map(|images| images.iter().rev().map(|i| i.data.len()))
        .collect();
    if sizes.len() <= MAX_TOOL_IMAGES && sizes.iter().sum::<usize>() <= MAX_TOOL_IMAGE_BYTES {
        return;
    }
    let mut total = 0;
    let fit = sizes
        .iter()
        .take(MAX_TOOL_IMAGES / 2)
        .take_while(|n| {
            total += **n;
            total <= MAX_TOOL_IMAGE_BYTES / 2
        })
        .count();
    drop_tool_images(messages, fit, "too many images; get it again if you need it");
}

/// Take the images out of tool results, except the `keep` newest, and say so in
/// their text. True if there were any.
fn drop_tool_images(messages: &mut [Message], mut keep: usize, why: &str) -> bool {
    let mut dropped = false;
    for b in messages.iter_mut().rev().flat_map(|m| m.content.iter_mut().rev()) {
        let Block::ToolResult { content, images, .. } = b else { continue };
        let gone = images.len().saturating_sub(keep);
        keep -= images.len() - gone;
        if gone > 0 {
            images.drain(..gone);
            content.push_str(&format!("\n[{gone} image(s) no longer shown: {why}]"));
            dropped = true;
        }
    }
    if dropped {
        // Claude refuses thinking when a message before it has changed.
        for m in messages {
            m.content.retain(|b| !matches!(b, Block::Opaque { .. }));
        }
    }
    dropped
}

/// Does this error of a provider say that it doesn't take images?
fn refuses_images(error: &str) -> bool {
    let e = error.to_lowercase();
    // The last two: servers that only know messages of plain text.
    ["image", "vision", "multimodal", "multi-modal", "modalit", "expected a string", "must be a string"].iter().any(|w| e.contains(w))
}

/// Answer tool calls left open at the end with `note`, so the history is valid.
fn close_tool_calls(messages: &mut Vec<Message>, note: &str) {
    let Some(last) = messages.last().filter(|m| m.role == Role::Assistant) else { return };
    let results: Vec<Block> =
        last.tool_uses().into_iter().map(|(id, _, _)| Block::ToolResult { tool_use_id: id, content: note.into(), is_error: true, images: Vec::new() }).collect();
    if !results.is_empty() {
        messages.push(Message { role: Role::User, content: results });
    }
}

const INTERRUPTED: &str = "Interrupted by user";

/// Resolve once the turn is cancelled (polled, so a tool can be raced against it).
pub async fn wait_cancel(cancel: &std::sync::atomic::AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

pub const COMPACT_MARKER: &str = "[This conversation was compacted. Summary of everything before this point:]";

/// Entry point for the Agent tool. Boxed to break the async recursion
/// (agent -> tool -> sub-agent -> tool ...).
pub fn run_sub_agent(ctx: Arc<ToolCtx>, input: Value, parent: Sink) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send>> {
    Box::pin(async move {
        let prompt = input["prompt"].as_str().unwrap_or("").to_string();
        if prompt.is_empty() {
            bail!("missing `prompt`");
        }
        let model = ctx.config.fast_model().to_string();
        // Forward only the sub-agent's tool calls, compactly.
        // Approval requests must reach the user too.
        let sink: Sink = Arc::new(move |ev| match ev {
            AgentEvent::ToolCall { summary, .. } => parent(AgentEvent::SubTool { summary }),
            ev @ (AgentEvent::Permission { .. } | AgentEvent::PermissionResolved { .. }) => parent(ev),
            _ => {}
        });
        let mut sub = Agent::new(ctx.clone(), model, true, sink);
        let report = sub.run_turn(prompt).await?;
        let report = if report.trim().is_empty() { "(sub-agent returned no text)".to_string() } else { report };
        Ok(ToolOutput::ok(report))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_goes_when_the_instructions_change() {
        let (ctx, dir) = tools::test_ctx("thinking");
        let mut a = Agent::new(Arc::new(ctx), "x/one".into(), false, Arc::new(|_| {}));
        a.drop_outdated_thinking();
        let think = Block::Opaque { provider: "x".into(), value: serde_json::json!({"type": "thinking"}) };
        a.messages = vec![Message::user_text("hi"), Message { role: Role::Assistant, content: vec![think, Block::Text { text: "ok".into() }] }];
        let blocks = |a: &Agent| a.messages[1].content.len();
        a.rebuild_prompt();
        a.drop_outdated_thinking();
        assert_eq!(blocks(&a), 2, "nothing changed");
        let before = a.snapshot();
        a.set_model("x/two".into());
        a.drop_outdated_thinking();
        assert_eq!(blocks(&a), 1);
        a.restore(before);
        a.set_model("x/one".into());
        a.drop_outdated_thinking();
        assert_eq!(blocks(&a), 2, "back to the model that thought it");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn shot(data: &str) -> Block {
        let image = crate::types::Image { media_type: "image/png".into(), data: data.into() };
        Block::ToolResult { tool_use_id: "t".into(), content: "shot".into(), is_error: false, images: vec![image] }
    }

    fn shown(messages: &[Message]) -> Vec<String> {
        let blocks = messages.iter().flat_map(|m| &m.content);
        blocks.flat_map(|b| if let Block::ToolResult { images, .. } = b { images.iter().map(|i| i.data.clone()).collect() } else { vec![] }).collect()
    }

    #[test]
    fn only_the_newest_tool_images_are_kept() {
        let think = Block::Opaque { provider: "x".into(), value: serde_json::json!({"type": "thinking"}) };
        let mut h: Vec<Message> = (0..MAX_TOOL_IMAGES).map(|i| Message { role: Role::User, content: vec![shot(&i.to_string())] }).collect();
        h.push(Message { role: Role::Assistant, content: vec![think, Block::Text { text: "ok".into() }] });
        limit_tool_images(&mut h);
        assert_eq!((shown(&h).len(), h[MAX_TOOL_IMAGES].content.len()), (MAX_TOOL_IMAGES, 2), "within the limit: left alone");
        h.push(Message { role: Role::User, content: vec![shot("new"), shot("newest")] });
        limit_tool_images(&mut h);
        assert_eq!(shown(&h), ["10", "11", "12", "13", "14", "15", "new", "newest"]);
        assert!(matches!(&h[0].content[0], Block::ToolResult { content, .. } if content.contains("no longer shown")));
        assert_eq!(h[MAX_TOOL_IMAGES].content.len(), 1, "the thinking was about what is gone");

        let big = "x".repeat(MAX_TOOL_IMAGE_BYTES / 3);
        let mut h = vec![Message { role: Role::User, content: vec![shot(&big), shot(&big), shot(&big), shot("small")] }];
        limit_tool_images(&mut h);
        assert_eq!(shown(&h).iter().map(String::len).collect::<Vec<_>>(), [big.len(), 5]);
    }

    #[test]
    fn long_results_are_cut_only_as_far_as_needed() {
        let result = |n: usize| Message {
            role: Role::User,
            content: vec![Block::ToolResult { tool_use_id: "t".into(), content: "x".repeat(n), is_error: false, images: Vec::new() }],
        };
        let mut h = vec![Message::user_text("keep me"), result(100_000), result(500)];
        shorten_results(&mut h, 100_000);
        assert_eq!(h[1].char_len(), 100_032, "it fits: left alone");
        shorten_results(&mut h, 3_000);
        assert!(message_tokens(&h) <= 3_000 && h[1].char_len() > 5_000);
        assert_eq!((h[0].text().as_str(), h[2].char_len()), ("keep me", 532));
    }
}
