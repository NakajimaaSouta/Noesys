//! The agent loop: call the routed model, run the tools it asks for, feed
//! results back, repeat until it ends its turn.
//!
//! Output goes through a `Sink` of `AgentEvent`s so the same loop drives the
//! terminal REPL and the web UI.

use crate::notes::{self, Watch};
use crate::router::{Lineup, NoAnswer};
use crate::team::{self, Access, Asker, Member};
use crate::tools::{self, ToolCtx, ToolOutput};
use crate::types::{Block, Event, Message, Params, Request, Role, StopReason, ToolSpec, Usage};
use crate::ui;
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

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
    /// Web UI only: the model has a question, answered like an approval.
    Question {
        id: String,
        #[serde(flatten)]
        question: crate::permissions::Question,
    },
    /// Web UI only: approval or question `id` was answered (or timed out, or the turn stopped).
    PermissionResolved { id: String, allowed: bool },
    /// The reply streamed since the last step is void; the model starts it over.
    Restart,
    Notice { text: String },
    /// A sub-agent has gone on with another model. Its caller tells the user.
    Routing { text: String },
}

pub type Sink = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// Takes the next message the user wrote while the reply was running: its text
/// and images.
pub type Inbox = Arc<dyn Fn() -> Option<(String, Vec<Block>)> + Send + Sync>;

/// Saves the conversation as it is between two steps.
pub type Keep = Arc<dyn Fn(&Agent) + Send + Sync>;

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
            AgentEvent::Permission { .. } | AgentEvent::Question { .. } | AgentEvent::PermissionResolved { .. } | AgentEvent::Routing { .. } => {}
        }
        ui::flush();
    })
}

/// What every request of a turn begins with.
struct Prompt {
    system: String,
    tools: Vec<ToolSpec>,
}

pub struct Agent {
    pub ctx: Arc<ToolCtx>,
    pub messages: Vec<Message>,
    /// Earlier replies in `messages` that changed files (web UI).
    pub turns: Vec<crate::changes::TurnMark>,
    /// How earlier replies came about when the chat's model is "climb" (web UI).
    pub climbs: Vec<crate::climb::Climb>,
    /// What it was told about the other sessions of the project (web UI), and how far it has
    /// looked for more.
    pub told: Vec<crate::activity::Told>,
    looked: i64,
    /// Is the chat one of several sessions? Asked before every reply.
    session: bool,
    /// Index of the message the current reply answers.
    pub turn_start: usize,
    /// The model that was chosen for the chat. See `models` for who answers.
    pub model: String,
    /// The agent whose job this one does: the one the user chose for the chat, or the one
    /// that a chat's model called.
    pub role: Option<Member>,
    /// Who stands in for `model`; None: the backup models of the settings. With an empty
    /// list somebody else takes over when it fails, so it doesn't wait for a limit either.
    pub backups: Option<Vec<String>>,
    pub usage: Usage,
    /// The model and the tokens of each call the current reply made.
    pub calls: Vec<(String, Usage)>,
    pub last_prompt_tokens: u64,
    /// Decode speed of the last turn's output, in tokens per second.
    pub last_tps: Option<f64>,
    pub sink: Sink,
    /// Asked between two steps for messages to add to the running turn (web UI).
    pub inbox: Option<Inbox>,
    /// Called before every step: a turn can take hours, and Noesys can be closed or the
    /// computer can stop in the middle of it.
    pub keep: Option<Keep>,
    /// Climb runs the project's tests after the turn, so the model isn't asked to when it
    /// says too much.
    pub climbing: bool,
    /// Plain chat: no tools, general-assistant system prompt.
    pub chat_mode: bool,
    /// Generation parameters from the web UI settings.
    pub params: Params,
    /// System prompt the user set in the web UI (added to the built-in one).
    user_system: String,
    /// Made when it is needed, see `prompt`.
    prompt: OnceLock<Prompt>,
    /// The instructions and tools that the thinking in `messages` was made with.
    thinking_for: Option<u64>,
    sub_agent: bool,
    /// Chat mode: the model that rejected tools (Memory and Planner). It gets none.
    no_tools: Option<String>,
    /// Chat mode: a model that stands in rejected them, so this reply does without.
    toolless: bool,
    /// After a failed compaction: how full the context gets before the next try.
    compact_from: u64,
    /// What the user wrote for this turn, and while it runs.
    request: Vec<String>,
}

/// An agent's conversation at one moment.
pub struct Snapshot {
    messages: Vec<Message>,
    turns: Vec<crate::changes::TurnMark>,
    climbs: Vec<crate::climb::Climb>,
    told: Vec<crate::activity::Told>,
    last_prompt_tokens: u64,
    thinking_for: Option<u64>,
    read_files: tools::ReadFiles,
    todos: Vec<tools::Todo>,
}

/// Names of instruction files in a folder, the one that is made first.
pub const INSTRUCTION_FILES: [&str; 5] = ["NOESYS.md", "LUMEN.md", "AGENTS.md", "CLAUDE.md", "ORION.md"];

/// Windows PowerShell's `>` writes UTF-16, and old editors the encoding of the
/// system: better one odd letter than a file that is ignored without a word.
fn read_instructions(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(wide) => String::from_utf16_lossy(&wide.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// The instruction files that count in `cwd`, the closest last.
pub fn instruction_files(cwd: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut found = Vec::new();
    let home = crate::config::home_dir();
    // NOESYS.md is the current name; the others are from when the app was called Lumen and Orion.
    for name in ["NOESYS.md", "LUMEN.md", "ORION.md"] {
        let p = home.join(name);
        if let Ok(t) = read_instructions(&p) {
            found.push((p, t));
        }
    }
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse(); // outermost first, project-local last (highest priority)
    for d in dirs {
        for name in ["AGENTS.md", "NOESYS.md", "LUMEN.md", "ORION.md", "CLAUDE.md"] {
            let p = d.join(name);
            if let Ok(t) = read_instructions(&p) {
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

/// Who work can be handed to in this chat now.
fn helpers(ctx: &ToolCtx, role: Option<&Member>) -> Vec<Member> {
    let mut all = team::helpers(&ctx.config, role);
    if ctx.perms.planning() {
        all.retain(|m| m.tools == Access::Read);
    }
    all
}

const PLAN_FIRST: &str = "
# Plan first
The user wants to see a plan before anything is changed, so for now you can only read. Find out with your tools what you \
need to know, then end with the plan: what you will change and in which files, in which order, how you will check that it \
works, and what is uncertain. Keep it as short as the task allows, and ask when something decisive is unclear. The user \
starts the work when the plan is right, so don't ask whether to begin.
";

const ASKING: &str = "
# Questions
When the user has to decide something before you can go on well, and neither their words nor the project answer it, ask with \
AskUser and give the likely answers to choose from, the one you recommend first. Don't ask about what you can find out, what \
has a usual answer, or whether to go on; decide that yourself and say what you chose.
";

/// `helpers`: there are agents to hand work to. `plan`: nothing may be changed yet.
pub fn system_prompt(cwd: &Path, model: &str, sub_agent: bool, job: Option<&Member>, helpers: bool, plan: bool) -> String {
    let is_git = cwd.ancestors().any(|d| d.join(".git").exists());
    let date = chrono::Local::now().format("%Y-%m-%d");
    let access = if plan { Access::Read } else { job.map_or(Access::All, |j| j.tools) };
    let role = if sub_agent {
        "You are a sub-agent working for a coding agent. Complete the delegated task using your tools, \
         then reply with a concise, factual report: what you found, with file paths and line numbers. \
         Your final message is all the caller sees."
    } else {
        "You are Noesys, an autonomous software engineering agent. You help with coding tasks: reading and \
         explaining code, fixing bugs, implementing features, refactoring, running builds and tests, and using git."
    };
    let job = match job.filter(|j| !j.instructions.trim().is_empty()) {
        Some(j) if sub_agent => format!("\n\n# Your job\n{}", j.instructions.trim()),
        Some(j) => format!("\n\n# Your job\nThe user has chosen the agent `{}` for this conversation. {}", j.name, j.instructions.trim()),
        None => String::new(),
    };
    // It hears nothing about tools that it doesn't have.
    let mut how: Vec<&str> = match access {
        Access::All => vec![
            "Understand before changing: use Glob/Grep/Read to find the relevant code; read files before editing them.",
            "Do all of what was asked, and no more. Fix the cause of a problem, not only the place where it shows.",
            "What worked before must go on working: think of who else uses the code that you change, and of missing, empty and odd values.",
            "Make focused changes that match the surrounding style. Prefer Edit for existing files; don't create files you don't need.",
            "Verify your work: build, run tests or run the program when it is feasible, and fix what fails. \
             Run the tests after your last edit, as a command of their own without pipes or redirects (they hide the exit code, \
             and long output is shortened for you), and say that something passes only when you saw it pass.",
        ],
        Access::Run | Access::Read => vec!["Use Glob/Grep/Read to find the relevant code, and read it before you judge it."],
    };
    if access != Access::Read && crate::browser::for_agents() {
        how.push("After a change to a web page or app, open it with BrowserOpen and use it with BrowserAct as a visitor would, before you say that it works.");
    }
    if access == Access::Run {
        how.push(
            "Run tests as a command of their own without pipes or redirects (they hide the exit code, and long output is \
             shortened for you), and say that something passes only when you saw it pass.",
        );
    }
    if !sub_agent {
        how.push("`@path` or `@\"a path\"` in a message of the user is a file or folder of the project: look at it first.");
    }
    if !sub_agent && !plan {
        how.push("For multi-step work keep a task list with TodoWrite and keep it current.");
    }
    if helpers {
        how.push(team::HAND_OVER);
    }
    how.push("Go on until the task is done. A reply without a tool call ends your turn, so make the next call instead of announcing it.");
    how.push("When something fails twice, don't try small variations of it: read the error and the code it comes from again, and change your approach.");
    how.push("Run independent read-only tool calls in the same response when you can.");
    how.push("Never invent file contents, command output or APIs; check with tools.");
    if access != Access::Read {
        how.push(if sub_agent {
            "Be careful with destructive or outward-facing actions (deleting data, force-pushing, publishing, sending messages): \
             leave them to the caller unless your task explicitly asks for them."
        } else {
            "Be careful with destructive or outward-facing actions (deleting data, force-pushing, publishing, sending messages): \
             ask the user first unless they explicitly asked for it."
        });
    }
    how.push("If a tool call is denied, adapt; don't retry the same call unchanged.");
    let finish = match access {
        Access::All => "When you finish, say what you changed and how you verified it; say plainly if something failed or was skipped.",
        Access::Run | Access::Read => "Say plainly if something failed or was skipped.",
    };
    let test = crate::proof::suggest(None, cwd);
    let tests = if test.is_empty() || access == Access::Read { String::new() } else { format!("\n- Command that runs the project's tests: `{test}`") };
    let mut s = format!(
        "{role}{job}

# How to work
- {how}

# Communicating
- Be concise and direct. Use GitHub-flavoured Markdown; refer to code as `path:line`.
- {finish}

# Environment
- Working directory: {cwd}
- Git repository: {git}{tests}
- Platform: {os} ({arch}); shell for the Bash tool: {shell}
- Date: {date}
- Model: {model}
",
        how = how.join("\n- "),
        cwd = cwd.display(),
        git = if is_git { "yes" } else { "no" },
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        shell = tools::shell_name(),
    );
    if plan && !sub_agent {
        s.push_str(PLAN_FIRST);
    }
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
        Agent {
            ctx,
            messages: Vec::new(),
            turns: Vec::new(),
            climbs: Vec::new(),
            told: Vec::new(),
            looked: 0,
            session: false,
            turn_start: 0,
            model,
            role: None,
            backups: None,
            usage: Usage::default(),
            calls: Vec::new(),
            last_prompt_tokens: 0,
            last_tps: None,
            sink,
            inbox: None,
            keep: None,
            climbing: false,
            chat_mode: false,
            params: Params::default(),
            user_system: String::new(),
            prompt: OnceLock::new(),
            thinking_for: None,
            sub_agent,
            no_tools: None,
            toolless: false,
            compact_from: 0,
            request: Vec::new(),
        }
    }

    /// Who may give the next reply, the first choice in front.
    pub fn models(&self) -> Vec<String> {
        let cfg = &self.ctx.config;
        team::in_line(cfg, self.role.as_ref(), &self.model, self.backups.as_ref().unwrap_or(&cfg.backup_models))
    }

    /// The model that answers as long as it can.
    pub fn first_model(&self) -> String {
        self.models().swap_remove(0)
    }

    fn lineup(&self) -> Result<Lineup> {
        let mut line = Lineup::new(&self.ctx.router(), &self.ctx.config, self.models().iter().map(String::as_str))?;
        line.patient = self.backups.as_ref().is_none_or(|b| !b.is_empty());
        Ok(line)
    }

    /// The model that would be asked now. It isn't the first one while that has nothing left.
    pub fn next_model(&self) -> String {
        match self.lineup() {
            Ok(line) => self.ctx.router().next(&line).to_string(),
            Err(_) => self.first_model(),
        }
    }

    /// What its requests begin with. It is made the first time it is asked for, and not before: for
    /// that the folder is read, which takes long when it is on a computer that doesn't answer.
    fn prompt(&self) -> &Prompt {
        self.prompt.get_or_init(|| tools::aside(|| self.make_prompt()))
    }

    /// Something that the prompt is made of is another one now.
    fn outdate_prompt(&mut self) {
        self.prompt.take();
    }

    fn make_prompt(&self) -> Prompt {
        let model = self.first_model();
        let (mut system, mut tools);
        if self.chat_mode {
            system = chat_system_prompt(&model);
            tools = Vec::new();
        } else {
            let helpers = if self.sub_agent { Vec::new() } else { helpers(&self.ctx, self.role.as_ref()) };
            system = system_prompt(&self.ctx.cwd, &model, self.sub_agent, self.role.as_ref(), !helpers.is_empty(), self.ctx.perms.planning());
            tools = tools::specs(self.sub_agent, &self.ctx.config.search);
            if !self.sub_agent && self.ctx.perms.can_ask() {
                tools.push(tools::question_spec());
                system.push_str(ASKING);
            }
            if !helpers.is_empty() {
                tools.push(team::tool_spec(&helpers));
            }
            if !self.sub_agent {
                // Skills the model may load by itself (the user runs any with /name).
                let section = crate::skills::prompt_section(&self.ctx.cwd);
                if !section.is_empty() {
                    system.push_str(&section);
                    tools.push(crate::skills::tool_spec());
                }
                // Tools of the connected MCP servers (~/.noesys/mcp.json).
                tools.extend(crate::mcp::tool_specs());
            }
        }
        if !self.sub_agent {
            let takes_tools = !(self.chat_mode && (self.toolless || self.no_tools.as_ref() == Some(&model)));
            // What Noesys remembers about the user, in every chat.
            let tool = crate::memory::tool_enabled() && takes_tools;
            system.push_str(&crate::memory::prompt_section(tool));
            if tool {
                tools.push(crate::memory::tool_spec());
            }
            // The user's tasks and events, looked up when they are needed.
            let access = crate::planner::access();
            if takes_tools && access != crate::planner::Access::Off {
                system.push_str(&crate::planner::prompt_section(access, crate::planner::reminds()));
                tools.push(crate::planner::tool_spec(access));
            }
            if self.session {
                system.push_str(&crate::activity::prompt_section(!self.chat_mode, takes_tools));
                if takes_tools {
                    tools.push(tools::sessions::tool_spec());
                }
            }
        }
        if let Some(role) = &self.role {
            tools.retain(|t| role.tools.allows(&t.name));
        }
        if self.ctx.perms.planning() {
            // The plan is in its reply; a task list would stay open until the work is done.
            tools.retain(|t| Access::Read.allows(&t.name) && t.name != "TodoWrite");
        }
        let custom = self.user_system.trim();
        if !custom.is_empty() {
            system.push_str("\n# Instructions from the user\nFollow these; they come from the user's settings and, when the chat is in a project, from that project.\n\n");
            system.push_str(custom);
            system.push('\n');
        }
        Prompt { system, tools }
    }

    /// Set the user's own system prompt (web UI settings); empty clears it.
    pub fn set_user_system(&mut self, s: &str) {
        if self.user_system != s {
            self.user_system = s.to_string();
            self.outdate_prompt();
        }
    }

    pub fn set_model(&mut self, model: String) {
        self.model = model;
        self.outdate_prompt();
    }

    /// Do the job of `role` from now on, with its models and tools; None: any, with the
    /// chat's model.
    pub fn set_role(&mut self, role: Option<Member>) {
        if self.role != role {
            self.role = role;
            self.outdate_prompt();
        }
    }

    pub fn set_chat_mode(&mut self, chat: bool) {
        self.chat_mode = chat;
        self.outdate_prompt();
    }

    fn emit(&self, ev: AgentEvent) {
        (self.sink)(ev)
    }

    /// News about the models, for the user. A sub-agent's report is not the place for it.
    fn tell(&self, text: String) {
        self.emit(if self.sub_agent { AgentEvent::Routing { text } } else { AgentEvent::Notice { text } })
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            messages: self.messages.clone(),
            turns: self.turns.clone(),
            climbs: self.climbs.clone(),
            told: self.told.clone(),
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
        self.told = s.told;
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
        let Prompt { system, tools } = self.prompt();
        system.hash(&mut h);
        for t in tools {
            (&t.name, &t.description, t.input_schema.to_string()).hash(&mut h);
        }
        let now = Some(h.finish());
        if self.thinking_for != now {
            drop_thinking(&mut self.messages);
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
        let Prompt { system, tools } = self.prompt();
        let tools: usize = tools.iter().map(|t| t.description.len() + t.input_schema.to_string().len()).sum();
        let estimate = message_tokens(&self.messages) + ((system.len() + tools) / 4) as u64;
        // The last call's own count, plus what was added since (tool results).
        let since = self.messages.iter().rposition(|m| m.role == Role::Assistant).map_or(0, |i| i + 1);
        let counted = match self.last_prompt_tokens {
            0 => 0,
            n => n + message_tokens(&self.messages[since..]),
        };
        estimate.max(counted)
    }

    /// From how many tokens on the conversation is summarised. That depends on the model
    /// that is asked next, which can be one with less room than the first choice.
    fn limit(&self, line: &Lineup) -> u64 {
        self.ctx.config.compact_at(self.ctx.router().next(line))
    }

    /// How many characters one of `count` results may have. A single long file would fill
    /// the context of a small model, which then reads it again after the summary, and again.
    fn room_for_result(&self, line: &Lineup, count: usize) -> usize {
        let window = self.ctx.config.context_window_for(self.ctx.router().next(line)) as usize;
        (window * 4 / (count * 5 / 2).max(7)).max(4_000)
    }

    /// `adding`: the tokens about to be added to the conversation.
    fn should_compact(&self, adding: u64, limit: u64) -> bool {
        self.messages.len() > 2
            && self.context_used() + adding > limit.max(self.compact_from)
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
             requests and goals, and word for word every instruction that still holds (above all what not to do), \
             key decisions, files read or changed (with paths and the names that matter in them), commands run and their \
             outcomes, errors and how they were resolved, and exactly what remains to be done next. \
             Be specific and complete; omit pleasantries.",
        );
        if let Some(f) = focus {
            ask.push_str(&format!("\nFocus especially on: {f}"));
        }
        close_tool_calls(&mut history, "(skipped)");
        // The replies say what mattered in them, and the task model may not see images.
        drop_tool_images(&mut history, 0, "left out of the summary");
        // This request has no tools, and Claude refuses thinking that had some.
        drop_thinking(&mut history);
        match history.last_mut() {
            Some(m) if m.role == Role::User => m.content.push(Block::Text { text: ask }),
            _ => history.push(Message::user_text(ask)),
        }
        // The task model writes the summary, unless only others have room for the whole
        // conversation. When it can't, one of them does: it may have no key or no credit
        // left, or not see the user's images.
        let (cfg, router, size) = (self.ctx.config.clone(), self.ctx.router(), self.context_used());
        let room = |model: &str| cfg.context_window_for(model).saturating_sub(cfg.max_tokens_for(model).min(8000) as u64);
        let mut writers: Vec<(String, String)> = Vec::new();
        for model in std::iter::once(cfg.fast_model().to_string()).chain(self.models()) {
            match router.canonical(&model) {
                Ok(target) if writers.iter().all(|(_, t)| *t != target) => writers.push((model, target)),
                _ => {}
            }
        }
        writers.sort_by_key(|(model, target)| (router.rests.of(target).is_some(), size.saturating_sub(room(model))));
        let mut summary = Err(anyhow!("none of the models can be used (Settings → Connections)"));
        for (i, (model, _)) in writers.iter().enumerate() {
            let next = writers.get(i + 1);
            summary = self.summarize(model, &history, room(model), next.is_none()).await;
            let (Err(e), Some((next, _))) = (&summary, next) else { break };
            if self.ctx.cancel.load(Ordering::Relaxed) || crate::spending::refusal().is_some() {
                break;
            }
            self.tell(format!("{e:#} - asking {next} for the summary"));
        }
        let summary = summary?;
        let recent = self.recent_files();
        self.messages = vec![
            Message::user_text(format!("{COMPACT_MARKER}\n\n{summary}{}", self.facts())),
            Message::assistant_text(COMPACTED),
        ];
        if !self.sub_agent {
            // It has seen none of them any more, and an edit from memory misses.
            self.ctx.read_files.lock().unwrap().clear();
        }
        self.show_again(recent);
        self.last_prompt_tokens = 0;
        self.compact_from = 0;
        // The replies these belong to are gone from the history.
        self.turns.clear();
        self.climbs.clear();
        self.turn_start = 0;
        self.looked = 0; // what it was told is gone as well
        Ok(())
    }

    /// In the middle of the work: the files it read, wrote or edited, the last one first.
    fn recent_files(&self) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        if self.messages.last().is_some_and(|m| m.role == Role::User) {
            let calls: Vec<_> = answered_calls(&self.messages).collect();
            for ((name, input), (_, _, result)) in calls.into_iter().rev() {
                let worked = matches!(result, Block::ToolResult { is_error: false, .. });
                let path = input["file_path"].as_str().filter(|_| worked && matches!(name, "Read" | "Write" | "Edit"));
                if let Some(path) = path.map(|p| self.ctx.resolve(p)).filter(|p| !files.contains(p)) {
                    files.push(path);
                }
            }
        }
        files
    }

    /// Put the files it worked on last behind the summary, as they are now. Otherwise it reads
    /// them all again, one by one, or edits them from memory. Only whole ones, in a tenth of
    /// the context at most.
    fn show_again(&mut self, files: Vec<std::path::PathBuf>) {
        let mut room = (self.ctx.config.context_window_for(&self.first_model()) * 4 / 10).min(60_000) as usize;
        let mut shown = String::new();
        for path in files.iter().take(5) {
            let Some(text) = tools::whole(&self.ctx, path, room) else { continue };
            room -= text.len();
            shown.push_str(&format!("\n\n## {}\n{text}", path.display()));
        }
        if let Some(Block::Text { text }) = self.messages[0].content.first_mut().filter(|_| !shown.is_empty()) {
            text.push_str("\n\n# The files you worked on last, as they are now (with line numbers; you need not read them again)");
            text.push_str(&shown);
        }
    }

    /// What a summary must not get wrong: added to it as it is.
    fn facts(&self) -> String {
        let mut s = String::new();
        let asked = self.request.join("\n\n");
        // After an answer the request is done.
        let working = self.messages.last().is_some_and(|m| m.role == Role::User);
        if working && !asked.trim().is_empty() {
            let window = self.ctx.config.context_window_for(&self.first_model()) as usize;
            s.push_str(&format!("\n\n# The user's last request, word for word\n{}", tools::clip(asked.trim(), (window / 2).min(6_000))));
        }
        let tasks = self.ctx.todos.lock().unwrap();
        if !self.sub_agent && tasks.iter().any(|t| t.status != "completed") {
            s.push_str(&format!("\n\n# The task list\n{}", tools::render_todos(&tasks)));
        }
        let mut files: Vec<String> = Vec::new();
        for (name, input, result) in answered_calls(&self.messages).map(|(call, result)| (call.0, call.1, result)) {
            let path = input["file_path"].as_str().filter(|_| matches!(name, "Write" | "Edit" | "GenerateImage"));
            let worked = matches!(result.2, Block::ToolResult { is_error: false, .. });
            if let Some(path) = path.filter(|p| worked && !files.iter().any(|f| f == p)) {
                files.push(path.to_string());
            }
        }
        if !files.is_empty() {
            let more = files.len().saturating_sub(50);
            files.truncate(50);
            s.push_str(&format!("\n\n# Files written or edited since the last summary\n- {}", files.join("\n- ")));
            if more > 0 {
                s.push_str(&format!("\n- and {more} more"));
            }
        }
        s
    }

    /// Shorten the results that tools gave long ago. They are most of a long conversation,
    /// and the model has used them by now. True when that frees enough to go on without a
    /// summary, which costs a request and loses more.
    fn shorten_old_results(&mut self, adding: u64, limit: u64) -> bool {
        let last = self.messages.len().saturating_sub(1);
        let (mut newer, mut freed, mut old) = (0, 0, Vec::new());
        for (i, m) in self.messages.iter().enumerate().rev() {
            for (j, b) in m.content.iter().enumerate().rev() {
                let Block::ToolResult { content, .. } = b else { continue };
                // The newest stay, up to 40 % of the limit (a token has about 4 characters).
                newer += content.len() as u64;
                if i < last && newer > limit * 4 * 2 / 5 && content.len() > 2 * OLD_RESULT {
                    freed += (content.len() - OLD_RESULT) as u64;
                    old.push((i, j));
                }
            }
        }
        // At least a quarter: each time the provider's cache of the conversation is lost.
        // And enough, or the summary would be made without them.
        if freed / 4 < limit / 4 || self.context_used() + adding >= limit + freed / 4 {
            return false;
        }
        // A file that it has not in front of it any more must be read before it is changed.
        let (mut gone, mut there) = (Vec::new(), Vec::new());
        for ((name, input), (i, j, _)) in answered_calls(&self.messages) {
            if let Some(path) = input["file_path"].as_str().filter(|_| matches!(name, "Read" | "Write")) {
                if name == "Read" && old.contains(&(i, j)) { &mut gone } else { &mut there }.push(self.ctx.resolve(path));
            }
        }
        gone.iter().filter(|p| !there.contains(p)).for_each(|p| self.ctx.forget_read(p));
        for (i, j) in old {
            if let Block::ToolResult { content, .. } = &mut self.messages[i].content[j] {
                *content = tools::clip(content, OLD_RESULT) + "\n[Shortened to save context. Make the call again if you need all of it.]";
            }
        }
        // Claude refuses thinking when a message before it has changed.
        drop_thinking(&mut self.messages);
        self.last_prompt_tokens = 0; // was counted with all of it
        true
    }

    /// What `model` answers to `history`, which ends with the request for a summary.
    /// `last`: nobody else is left to ask, so a limit that ends soon is waited for.
    async fn summarize(&mut self, model: &str, history: &[Message], room: u64, last: bool) -> Result<String> {
        let mut history = history.to_vec();
        let system = &self.prompt().system;
        let mut room = room.saturating_sub((system.len() / 4) as u64);
        let router = self.ctx.router();
        let mut line = Lineup::new(&router, &self.ctx.config, [model])?;
        line.patient = last;
        shorten_results(&mut history, room);
        let c = loop {
            let req = Request { system, messages: &history, tools: &[], max_tokens: 8000, params: None, cache: false };
            let result = router.ask(&mut line, &req, &mut |_| {}, &self.ctx.cancel).await;
            let size = message_tokens(&history);
            match result {
                // It has less room than the settings say.
                Err(e) if e.downcast_ref::<NoAnswer>().is_some_and(NoAnswer::too_long) => {
                    room = room.min(size) / 2;
                    shorten_results(&mut history, room);
                    if message_tokens(&history) == size {
                        return Err(e);
                    }
                    line.changed();
                }
                result => break result?,
            }
        };
        self.usage.add(&c.usage);
        // What was written until then must not replace the conversation.
        if matches!(c.stop, StopReason::Refusal(_)) {
            bail!("the model declined to write the summary");
        }
        let mut summary: String = c
            .blocks
            .iter()
            .filter_map(|b| if let Block::Text { text } = b { Some(text.as_str()) } else { None })
            .collect::<Vec<_>>()
            .join("\n");
        if summary.trim().is_empty() {
            bail!("compaction produced an empty summary");
        }
        if matches!(c.stop, StopReason::MaxTokens) {
            summary.push_str("\n\n[The summary was too long and ends here.]");
        }
        Ok(summary)
    }

    /// Run one user turn to completion. Returns the final assistant text.
    pub async fn run_turn(&mut self, input: String) -> Result<String> {
        self.run_turn_with(input, Vec::new()).await
    }

    /// Compact when the context is nearly full. A failure is not the end of the
    /// turn (the next request may still fit), a Stop is.
    async fn compact_if_needed(&mut self, adding: u64, limit: u64) -> Result<bool> {
        if !self.should_compact(adding, limit) {
            return Ok(false);
        }
        if self.shorten_old_results(adding, limit) {
            self.tell("older results of tools were shortened to save context".into());
            return Ok(false);
        }
        match self.compact(None).await {
            Ok(()) => Ok(true),
            Err(_) if self.ctx.cancel.load(Ordering::Relaxed) => bail!("interrupted"),
            Err(e) => {
                // A try can cost the whole conversation, so not one at every step.
                self.compact_from = self.context_used() + adding + limit / 20;
                self.emit(AgentEvent::Notice { text: format!("could not compact the conversation: {e:#}") });
                Ok(false)
            }
        }
    }

    /// Compact because those who are left to answer have too little room, except for what
    /// the user has just written: the last `new` blocks. False when that didn't work.
    async fn make_room(&mut self, new: usize) -> Result<bool> {
        let Some(last) = self.messages.last_mut() else { return Ok(false) };
        let kept = last.content.split_off(last.content.len().saturating_sub(new));
        if last.content.is_empty() {
            self.messages.pop();
        }
        let worked = if self.messages.is_empty() { Ok(false) } else { self.compact(None).await.map(|_| true) };
        if !kept.is_empty() {
            self.push_user(kept);
        } else if matches!(worked, Ok(true)) {
            self.push_user(vec![Block::Text { text: "Continue the task where you left off.".into() }]);
        }
        if matches!(worked, Ok(true)) && new > 0 {
            self.turn_start = self.messages.len() - 1;
        }
        match worked {
            Err(_) if self.ctx.cancel.load(Ordering::Relaxed) => bail!("interrupted"),
            Err(e) => {
                self.emit(AgentEvent::Notice { text: format!("could not compact the conversation: {e:#}") });
                Ok(false)
            }
            worked => worked,
        }
    }

    /// Like `run_turn`, with attached images (`Block::Image`) sent before the text.
    ///
    /// The caller clears `ctx.cancel` before the turn: clearing it here would
    /// lose a Stop that arrives while the turn is being set up.
    pub async fn run_turn_with(&mut self, input: String, images: Vec<Block>) -> Result<String> {
        self.last_tps = None;
        self.calls.clear();
        self.compact_from = 0;
        self.toolless = false;
        self.turn_start = self.messages.len();
        if !self.sub_agent {
            self.ctx.planned.lock().unwrap().clear();
            *self.ctx.asker.lock().unwrap() = Asker { role: self.role.clone(), models: self.models() };
            // MCP servers still starting (e.g. right after launch) get a moment.
            tokio::select! {
                _ = crate::mcp::wait_starting(std::time::Duration::from_secs(15)) => {}
                _ = wait_cancel(&self.ctx.cancel) => {}
            }
            self.session = crate::activity::is_session(&self.ctx.chat);
            self.outdate_prompt(); // skills and memory files may have been added since the last turn
        }
        self.drop_outdated_thinking();
        // `/name args` runs a skill: its instructions travel with the user's text.
        let skill = match crate::skills::expand(&self.ctx.cwd, &input) {
            Some(r) => Some(r?),
            None => None,
        };
        let asked = input.clone();
        let mut message = Message { role: Role::User, content: user_blocks(input, images, skill) };
        let mut router = self.ctx.router();
        let mut line = match self.lineup() {
            Ok(line) => line,
            Err(e) => {
                self.push_user(message.content);
                self.turn_start = self.messages.len() - 1;
                return Err(e);
            }
        };
        self.request.clear(); // the one before it is done
        let compacted = self.compact_if_needed(message_tokens(std::slice::from_ref(&message)), self.limit(&line)).await;
        self.request.push(asked);
        if self.session && compacted.is_ok() {
            let news = crate::activity::news(&self.ctx, &mut self.told, &self.messages, &mut self.looked);
            message.content.splice(0..0, news.map(|text| Block::Text { text }));
        }
        // How many blocks of the last message are new.
        let mut new = message.content.len();
        // An earlier turn that got no answer left its message open; this one joins it.
        let open = self.messages.last().filter(|m| m.role == Role::User).map_or(0, |m| m.content.len());
        self.push_user(message.content);
        self.turn_start = self.messages.len() - 1;
        compacted?; // stopped: the message stays in the history all the same
        let max_steps = self.ctx.config.max_steps;
        let mut final_text = String::new();
        let mut watch = Watch::default();
        let (mut kept, mut took) = (std::time::Instant::now(), std::time::Duration::ZERO);

        for step in 0..max_steps {
            // The user can change the connections while this runs.
            let now = self.ctx.router();
            if !Arc::ptr_eq(&now, &router) {
                (router, line) = (now, self.lineup()?);
            }
            if step > 0 {
                // What the user wrote meanwhile goes along with the results. It is taken
                // here, where an answer follows, and kept out of a summary of the rest.
                let mut added = Message { role: Role::User, content: Vec::new() };
                let mut asked = Vec::new();
                while let Some((text, images)) = self.inbox.as_ref().and_then(|next| next()) {
                    asked.push(text.clone());
                    let skill = crate::skills::expand(&self.ctx.cwd, &text).and_then(|r| {
                        r.map_err(|e| self.emit(AgentEvent::Notice { text: format!("{e:#}") })).ok()
                    });
                    added.content.extend(user_blocks(text, images, skill));
                }
                new = added.content.len();
                // The pending tool results get summarised too.
                let compacted = self.compact_if_needed(message_tokens(std::slice::from_ref(&added)), self.limit(&line)).await;
                self.request.extend(asked);
                if !added.content.is_empty() {
                    self.push_user(added.content);
                } else if matches!(compacted, Ok(true)) {
                    self.push_user(vec![Block::Text { text: "Continue the task where you left off.".into() }]);
                }
                compacted?; // stopped: what was added stays in the history all the same
            }
            // A chat with many pictures is a big file: this may take a twentieth of the time.
            if let Some(keep) = self.keep.clone().filter(|_| step == 0 || kept.elapsed() >= took * 20) {
                let begun = std::time::Instant::now();
                keep(self);
                (kept, took) = (std::time::Instant::now(), begun.elapsed());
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
                    if let Event::Notice(n) = ev {
                        sink(AgentEvent::Routing { text: n.to_string() });
                    }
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
            let call_start = std::time::Instant::now();
            // The conversation without the images of tools, once a model has refused those.
            let mut without: Option<Vec<Message>> = None;
            let mut made_room = false;
            let result = loop {
                line.size = self.context_used();
                // No room, although summarising was tried or can't help: it has to do as it is.
                line.regardless = made_room || line.size > self.limit(&line);
                let messages = without.as_ref().unwrap_or(&self.messages);
                let Prompt { system, tools } = self.prompt();
                let optional_tools = self.chat_mode && !tools.is_empty();
                let optional_images = without.is_none() && has_tool_images(messages);
                let thinking = has_thinking(messages);
                // The first choice goes on without them rather than leave the work to another
                // model, which may cost more.
                line.fixable = Box::new(move |first, target, error| {
                    thinking && refuses_thinking(error)
                        || optional_tools && refuses_tools(error)
                        || first && optional_images && refuses_images(error, &[target.to_string()])
                });
                let req = Request {
                    system,
                    messages,
                    tools,
                    max_tokens: self.ctx.config.max_tokens,
                    params: if self.params.is_empty() { None } else { Some(&self.params) },
                    cache: true,
                };
                let e = match router.ask(&mut line, &req, &mut on, &self.ctx.cancel).await {
                    Ok(c) => break Ok(c),
                    Err(e) => e,
                };
                let Some(said) = e.downcast_ref::<NoAnswer>().filter(|_| !self.ctx.cancel.load(Ordering::Relaxed)) else { break Err(e) };
                let words = said.words();
                // Without this it would be refused in every later turn too. It can name the tools.
                if thinking && refuses_thinking(&words) {
                    drop_thinking(&mut self.messages);
                    line.changed();
                    continue;
                }
                // Chat mode only offers Memory and Planner; a model without tool support gets none.
                if optional_tools && refuses_tools(&words) {
                    if said.0.iter().any(|(target, _)| router.canonical(&self.first_model()).is_ok_and(|m| m == *target)) {
                        self.no_tools = Some(self.first_model());
                    }
                    self.toolless = true;
                    self.outdate_prompt(); // without the tool and its instructions
                    line.changed();
                    continue;
                }
                // A model that can't see images refuses every request that holds one. The
                // user didn't choose to send those of tools, so go on without them.
                if optional_images && refuses_images(&words, &line.models().map(String::from).collect::<Vec<_>>()) {
                    let mut messages = self.messages.clone();
                    drop_tool_images(&mut messages, 0, "the model could not be shown images");
                    without = Some(messages);
                    self.tell("the model did not accept the images from tools; going on without them".into());
                    line.changed();
                    continue;
                }
                if said.too_long() && !made_room {
                    made_room = true;
                    // The size is an estimate: when it can't be made smaller, ask all the same.
                    let unasked = line.passed_over(said);
                    if self.make_room(new).await? {
                        without = None;
                        line.changed();
                        continue;
                    }
                    if unasked {
                        continue;
                    }
                }
                break Err(e);
            };
            if let (Ok(_), Some(messages)) = (&result, without) {
                self.messages = messages;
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
            // Claude names itself with a date, and prices can be set for an alias.
            let first = self.first_model();
            let same = |m: &str| crate::climb::undated(m) == crate::climb::undated(&completion.served_by);
            let by = if router.canonical(&first).is_ok_and(|m| same(&m)) { first } else { completion.served_by.clone() };
            self.calls.push((by, completion.usage));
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

            let cut = matches!(completion.stop, StopReason::MaxTokens);
            let says = |b: &Block| match b {
                Block::Text { text } => !text.trim().is_empty(),
                b => matches!(b, Block::ToolUse { .. }),
            };
            if !completion.blocks.iter().any(says) && !matches!(completion.stop, StopReason::Refusal(_)) {
                // Nothing to keep: an empty assistant message breaks later requests.
                let why = if cut { "response hit max_tokens" } else { "the model returned an empty reply" };
                if let Some(note) = watch.empty().filter(|_| step + 1 < max_steps) {
                    self.tell(format!("{why}; asking again"));
                    // The user's own message is only sent again.
                    if let Some(Block::ToolResult { content, .. }) = self.messages.last_mut().and_then(|m| m.content.last_mut()) {
                        content.push_str(&note);
                    }
                    continue;
                }
                self.emit(AgentEvent::Notice { text: why.into() });
                return Ok(final_text);
            }
            let mut msg = Message { role: Role::Assistant, content: completion.blocks };
            let mut corrected = false;
            msg.content.retain_mut(|b| match b {
                Block::ToolUse { name, input, .. } => {
                    let was = (name.clone(), input.clone());
                    tools::repair(&self.prompt().tools, name, input);
                    corrected |= was.0 != *name || was.1 != *input;
                    true
                }
                // Claude also thinks between two calls, and doesn't take that back after
                // a call that is another one now.
                Block::Opaque { value, .. } => !corrected || !value["type"].as_str().is_some_and(|t| t.ends_with("thinking")),
                _ => true,
            });
            let text = msg.text();
            if !text.trim().is_empty() && !matches!(completion.stop, StopReason::Refusal(_)) {
                final_text = text;
            }
            let calls = msg.tool_uses();
            self.messages.push(msg);

            match &completion.stop {
                StopReason::Refusal(cat) => {
                    // As long as it is there, Claude declines the messages after it as well.
                    // In the web UI the user can edit it; the terminal has no way back.
                    let forget = step == 0 && self.inbox.is_none() && !self.sub_agent;
                    self.emit(AgentEvent::Notice {
                        text: format!(
                            "The model declined this request{}{}",
                            if cat.is_empty() { String::new() } else { format!(" (category: {cat})") },
                            if forget { "; it is no longer part of the conversation" } else { "" }
                        ),
                    });
                    // A refused turn can't be continued; drop it from history.
                    self.messages.pop();
                    if let Some(asked) = self.messages.last_mut().filter(|_| forget) {
                        asked.content.truncate(open);
                        if open == 0 {
                            self.messages.pop();
                        }
                    }
                    return Ok(final_text);
                }
                _ => {}
            }
            if calls.is_empty() {
                if let Some(note) = self.unfinished(&mut watch, cut).filter(|_| step + 1 < max_steps) {
                    self.tell(note.notice());
                    self.push_user(vec![Block::Text { text: note.text() }]);
                    continue;
                }
                if cut {
                    self.emit(AgentEvent::Notice { text: "response hit max_tokens".into() });
                }
                return Ok(watch.ending(final_text));
            }

            // The limit can end a reply in the middle of its last call.
            let half = |input: &Value| input.get("__invalid_json").is_some() || input.as_object().is_some_and(|o| o.is_empty());
            let cut = cut && calls.last().is_some_and(|(_, _, input)| half(input));
            if cut {
                self.emit(AgentEvent::Notice { text: "response hit max_tokens".into() });
            }
            let count = calls.len();
            let room = self.room_for_result(&line, count);
            let mut circles = false;
            let mut results = Vec::new();
            for (i, (id, name, input)) in calls.into_iter().enumerate() {
                if self.ctx.cancel.load(Ordering::Relaxed) {
                    results.push(Block::ToolResult { tool_use_id: id, content: INTERRUPTED.into(), is_error: true, images: Vec::new() });
                    continue;
                }
                let summary = tools::summarize(&name, &input);
                self.emit(AgentEvent::ToolCall { id: id.clone(), name: name.clone(), summary, input: input.clone() });
                let not_run = if cut && i + 1 == count {
                    Some("not run: your reply reached its length limit (max_tokens) in the middle of this call. The same call would be cut off again, so do it in smaller parts, for example a long file with several calls.".to_string())
                } else if !self.chat_mode && self.ctx.perms.planning() && !Access::Read.allows(&name) {
                    Some(crate::permissions::ONLY_A_PLAN.into())
                } else if !self.prompt().tools.iter().any(|t| t.name == name) {
                    // A model can name tools it wasn't given (Bash in a plain chat, Agent in a sub-agent).
                    let names: Vec<&str> = self.prompt().tools.iter().take(100).map(|t| t.name.as_str()).collect();
                    let there = if names.is_empty() { "It has no tools.".into() } else { format!("Its tools are: {}.", names.join(", ")) };
                    Some(format!("the tool `{name}` is not available in this conversation. {there}"))
                } else {
                    None
                };
                let begun = std::time::Instant::now();
                let mut out = if let Some(why) = not_run {
                    ToolOutput::err(why)
                } else if self.climbing && name == "AskUser" {
                    // Climb works alone, and each of its attempts would ask again.
                    ToolOutput::ok("Nobody answers questions during Climb. Choose what is most sensible yourself, and say what you chose.")
                } else {
                    self.ctx.room.store(room, Ordering::Relaxed); // a sub-agent before may have had less
                    // Race the tool against Stop: a long command or fetch is abandoned
                    // (and the process killed) instead of holding the turn hostage.
                    tokio::select! {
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
                    }
                };
                let (note, end) = watch.saw(step, &name, &input, &out, begun.elapsed());
                circles |= end;
                out.content.push_str(&note);
                if i + 1 == count {
                    let tasks = self.ctx.todos.lock().unwrap().clone();
                    out.content.push_str(&watch.remind(step, &self.request.join("\n\n"), &tasks).unwrap_or_default());
                }
                // Nobody would notice a server that broke meanwhile.
                if let Some(news) = Some(&self.ctx.background).filter(|_| !self.sub_agent).and_then(|b| b.news()) {
                    out.content.push_str(&news);
                }
                // What another session did meanwhile, or a note.
                if self.session && i + 1 == count {
                    if let Some(news) = crate::activity::more_news(&self.ctx, &mut self.told, &self.messages, &mut self.looked) {
                        out.content.push_str(&news);
                    }
                }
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
            if circles {
                self.emit(AgentEvent::Notice { text: "stopped: the model made the same call over and over, always with the same result".into() });
                return Ok(final_text);
            }
        }
        self.emit(AgentEvent::Notice { text: format!("stopped after {max_steps} steps") });
        Ok(final_text)
    }

    /// The reply at the end of the history has no tool call. Something that speaks against
    /// the work being done? `cut`: it reached the length limit.
    fn unfinished(&self, watch: &mut Watch, cut: bool) -> Option<notes::Note> {
        if self.chat_mode {
            return None; // it only talks
        }
        let text = self.messages.last().map(Message::text).unwrap_or_default();
        if cut {
            return watch.cut(&text);
        }
        let plan = self.ctx.perms.planning();
        if plan && !self.sub_agent && text.lines().filter(|l| !l.trim().is_empty()).count() > 2 {
            return None; // a plan may end with what comes next; a line or two are none yet
        }
        if plan || self.sub_agent {
            return watch.early(&text, &[], None, "");
        }
        let tasks = self.ctx.todos.lock().unwrap().clone();
        let proof = self.ctx.changes.lock().unwrap().as_ref().filter(|_| !self.climbing).and_then(|r| r.evidence(&text)).map(|(proof, _)| proof);
        watch.early(&text, &tasks, proof.as_ref(), &crate::proof::suggest(proof.as_ref(), &self.ctx.cwd))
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

/// The calls in `messages`, name and input, each with its result: the message and the
/// block where it is.
#[allow(clippy::type_complexity)]
fn answered_calls(messages: &[Message]) -> impl Iterator<Item = ((&str, &Value), (usize, usize, &Block))> {
    messages.windows(2).enumerate().flat_map(|(i, pair)| {
        pair[0].content.iter().filter_map(move |b| {
            let Block::ToolUse { id, name, input } = b else { return None };
            // Some servers reuse ids, so only the next message can have the answer.
            let mut results = pair[1].content.iter().enumerate();
            let (j, result) = results.find(|(_, r)| matches!(r, Block::ToolResult { tool_use_id, .. } if tool_use_id == id))?;
            Some(((name.as_str(), input), (i + 1, j, result)))
        })
    })
}

/// What stays of an old result: this many characters of its start and end.
const OLD_RESULT: usize = 400;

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
        drop_thinking(messages);
    }
    dropped
}

/// Leave out what the models thought. What they said makes sense without it.
fn drop_thinking(messages: &mut [Message]) {
    for m in messages {
        m.content.retain(|b| !matches!(b, Block::Opaque { .. }));
    }
}

fn has_thinking(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.content).any(|b| matches!(b, Block::Opaque { .. }))
}

fn has_tool_images(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.content).any(|b| matches!(b, Block::ToolResult { images, .. } if !images.is_empty()))
}

fn refuses_tools(error: &str) -> bool {
    error.to_lowercase().contains("tool")
}

/// Does Claude not take its thinking back? It doesn't when anything before it has changed.
fn refuses_thinking(error: &str) -> bool {
    error.contains("thinking") && ["signature", "different conversation", "cannot be modified"].iter().any(|w| error.contains(w))
}

/// Does this error of a provider say that it doesn't take images? `asked`: the
/// models it can be about. A name like "llama-3.2-vision" is in every error.
fn refuses_images(error: &str, asked: &[String]) -> bool {
    // The last two: servers that only know messages of plain text.
    let signs = ["image", "vision", "multimodal", "multi-modal", "modalit", "expected a string", "must be a string"];
    let mut e = error.to_lowercase();
    for part in asked.iter().flat_map(|name| name.split('/')) {
        let part = part.split(':').next().unwrap_or(part).to_lowercase();
        if signs.iter().any(|w| part.contains(w)) {
            e = e.replace(&part, "");
        }
    }
    // Not the end of another word: "provisioned".
    signs.iter().any(|w| e.match_indices(w).any(|(i, _)| *w != "vision" || !e[..i].ends_with(char::is_alphabetic)))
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

/// Stands after a summary, as if the model had said it.
pub const COMPACTED: &str = "Understood. I have the context from the summary and will continue from there.";
pub const COMPACT_MARKER: &str = "[This conversation was compacted. Summary of everything before this point:]";

/// Entry point for the Agent tool. Boxed to break the async recursion
/// (agent -> tool -> sub-agent -> tool ...).
pub fn run_sub_agent(ctx: Arc<ToolCtx>, input: Value, parent: Sink) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send>> {
    Box::pin(async move {
        let prompt = input["prompt"].as_str().unwrap_or("").to_string();
        if prompt.is_empty() {
            bail!("missing `prompt`");
        }
        let asker = ctx.asker.lock().unwrap().clone();
        let named = input["agent"].as_str().map(str::trim).filter(|n| !n.is_empty());
        let who = team::choose(helpers(&ctx, asker.role.as_ref()), named).map_err(|e| anyhow!(e))?;
        // What went wrong (declined, cut off, no steps left): without it the last
        // words so far look like the finished report.
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let notes_in = notes.clone();
        let name = who.name.clone();
        // Forward only the sub-agent's tool calls, compactly.
        // Approval requests must reach the user too.
        let sink: Sink = Arc::new(move |ev| match ev {
            AgentEvent::ToolCall { summary, .. } => parent(AgentEvent::SubTool { summary }),
            AgentEvent::Notice { text } => notes_in.lock().unwrap().push(text),
            AgentEvent::Routing { text } => parent(AgentEvent::Notice { text: format!("{name}: {text}") }),
            ev @ (AgentEvent::Permission { .. } | AgentEvent::Question { .. } | AgentEvent::PermissionResolved { .. }) => parent(ev),
            _ => {}
        });
        let mut sub = Agent::new(ctx.clone(), ctx.config.fast_model().to_string(), true, sink);
        sub.backups = Some(asker.models);
        sub.set_role(Some(who.clone()));
        let report = sub.run_turn(prompt).await?;
        let mut report = if report.trim().is_empty() { "(sub-agent returned no text)".to_string() } else { report };
        for note in notes.lock().unwrap().iter() {
            report.push_str(&format!("\n\n[{note}]"));
        }
        // Who did it, when that isn't what the caller expects.
        let mut models: Vec<String> = sub.calls.iter().map(|(m, _)| m.clone()).collect();
        models.dedup();
        if named.is_some() || models != [sub.first_model()] {
            report.push_str(&format!("\n\n[{}: {}]", who.name, models.join(" → ")));
        }
        Ok(ToolOutput::ok(report))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_count_in_other_encodings_too() {
        let (_, dir) = tools::test_ctx("instructions");
        let wide: Vec<u8> = "\u{FEFF}Use tabs, schön".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(dir.join("NOESYS.md"), wide).unwrap();
        std::fs::write(dir.join("AGENTS.md"), b"Use tabs, sch\xf6n").unwrap();
        std::fs::write(dir.join("LUMEN.md"), "From before the rename").unwrap();
        let here = instruction_files(&dir).into_iter().filter(|(p, _)| p.starts_with(&dir));
        assert_eq!(here.map(|(_, t)| t).collect::<Vec<_>>(), ["Use tabs, sch\u{FFFD}n", "Use tabs, schön", "From before the rename"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn with_plan_first_it_can_only_read() {
        let (mut ctx, dir) = tools::test_ctx("plan");
        ctx.perms = Arc::new(crate::permissions::Permissions::new(&Default::default(), crate::permissions::Approver::Deny));
        ctx.perms.set_mode(crate::config::PermissionMode::Plan);
        let ctx = Arc::new(ctx);
        let sink: Sink = Arc::new(|_| {});
        let mut a = Agent::new(ctx.clone(), "a/m".into(), false, sink.clone());
        let has = |a: &Agent, name: &str| a.prompt().tools.iter().any(|t| t.name == name);
        assert!(["Read", "Grep", "WebFetch", "Agent"].iter().all(|t| has(&a, t)));
        assert!(!["Write", "Edit", "Bash", "BashOutput", "PortScan", "TodoWrite"].iter().any(|t| has(&a, t)));
        let system = &a.prompt().system;
        assert!(system.contains("# Plan first") && !system.contains("TodoWrite") && !system.contains("Make focused changes"));
        // Nor can those it hands work to.
        assert_eq!(helpers(&ctx, None).iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["explorer", "researcher"]);
        // The gate holds for calls that come all the same, whatever rules allow.
        let write = serde_json::json!({"file_path": "a.txt", "content": "x"});
        let out = tools::execute(&ctx, "Write", &write, &sink).await;
        assert!(out.is_error && out.content.contains("see a plan first") && !dir.join("a.txt").exists(), "{}", out.content);
        // Saying what comes next is what a plan does, but it has more than one line.
        let mut goes_on = |said: &str| {
            a.messages = vec![Message::user_text("do it"), Message::assistant_text(said)];
            a.unfinished(&mut Watch::default(), false).is_some()
        };
        assert!(goes_on("Let me look at the tests first."));
        assert!(!goes_on("1. `a.txt`: fix the sum\n2. `b.txt`: the same\n\nThen I will run the tests."));
        ctx.perms.set_mode(crate::config::PermissionMode::Bypass);
        a.outdate_prompt();
        assert!(has(&a, "Write") && has(&a, "TodoWrite") && !a.prompt().system.contains("# Plan first"));
        assert!(!tools::execute(&ctx, "Write", &write, &sink).await.is_error);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_chat_reads_its_folder_when_something_is_asked_of_it() {
        let (ctx, dir) = tools::test_ctx("lazy-prompt");
        let mut a = Agent::new(Arc::new(ctx), "a/m".into(), false, Arc::new(|_| {}));
        a.set_user_system("Be brief.");
        a.set_model("a/n".into());
        assert!(a.prompt.get().is_none(), "to open a chat must not wait for its folder");
        std::fs::write(dir.join("NOESYS.md"), "Say moo.").unwrap();
        let system = &a.prompt().system;
        assert!(["Say moo.", "Be brief.", "- Model: a/n\n"].iter().all(|t| system.contains(t)), "{system}");
        // It stays until something else counts.
        std::fs::write(dir.join("NOESYS.md"), "Say mew.").unwrap();
        a.set_user_system("Be brief.");
        assert!(a.prompt().system.contains("Say moo."));
        a.set_user_system("Be precise.");
        assert!(a.prompt().system.contains("Say mew.") && a.prompt().system.contains("Be precise."));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn thinking_goes_when_the_instructions_change() {
        let (ctx, dir) = tools::test_ctx("thinking");
        let mut a = Agent::new(Arc::new(ctx), "x/one".into(), false, Arc::new(|_| {}));
        a.drop_outdated_thinking();
        let think = Block::Opaque { provider: "x".into(), value: serde_json::json!({"type": "thinking"}) };
        a.messages = vec![Message::user_text("hi"), Message { role: Role::Assistant, content: vec![think, Block::Text { text: "ok".into() }] }];
        let blocks = |a: &Agent| a.messages[1].content.len();
        a.outdate_prompt();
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

    /// An agent whose model is a Claude server in this test: `answer` gets the body
    /// of a request and gives the status and the text of the reply. `settings` is
    /// added to its config. The retries are for a busy computer that drops a
    /// connection now and then; the errors of these tests are final.
    async fn with_claude(name: &str, settings: &str, answer: fn(&Value) -> (u16, String)) -> (Agent, std::path::PathBuf) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let (mut got, mut buf) = (Vec::new(), vec![0u8; 65536]);
                let body: Option<Value> = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let body = String::from_utf8_lossy(&got).split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok());
                    if n == 0 || body.is_some() {
                        break body;
                    }
                };
                let Some(body) = body else { continue }; // the connection was given up
                let (status, reply) = answer(&body);
                let head = format!("HTTP/1.1 {status} X\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", reply.len());
                let _ = s.write_all(format!("{head}{reply}").as_bytes()).await;
                let _ = s.shutdown().await;
            }
        });
        let (mut ctx, dir) = tools::test_ctx(name);
        let cfg: crate::config::Config = toml::from_str(&format!(
            "model = \"a/m\"\nretries = 3\n{settings}\n[providers.a]\nkind = \"anthropic\"\nbase_url = \"http://127.0.0.1:{port}\"\n"
        ))
        .unwrap();
        *ctx.router.write().unwrap() = Arc::new(crate::router::Router::from_config(&cfg).unwrap());
        ctx.config = Arc::new(cfg);
        (Agent::new(Arc::new(ctx), "a/m".into(), false, Arc::new(|_| {})), dir)
    }

    fn claude_says(text: &str, stop: &str) -> String {
        claude_sends(&[(serde_json::json!({"type": "text", "text": ""}), serde_json::json!({"type": "text_delta", "text": text}))], stop)
    }

    fn claude_calls(tool: &str, input: &str, stop: &str) -> String {
        let block = serde_json::json!({"type": "tool_use", "id": "t1", "name": tool, "input": {}});
        claude_sends(&[(block, serde_json::json!({"type": "input_json_delta", "partial_json": input}))], stop)
    }

    /// `blocks`: each with the piece that fills it.
    fn claude_sends(blocks: &[(Value, Value)], stop: &str) -> String {
        let mut events = vec![serde_json::json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}})];
        for (i, (block, delta)) in blocks.iter().enumerate() {
            events.push(serde_json::json!({"type": "content_block_start", "index": i, "content_block": block}));
            events.push(serde_json::json!({"type": "content_block_delta", "index": i, "delta": delta}));
            events.push(serde_json::json!({"type": "content_block_stop", "index": i}));
        }
        events.push(serde_json::json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 1}}));
        events.push(serde_json::json!({"type": "message_stop"}));
        events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect()
    }

    #[tokio::test]
    async fn a_chat_with_thinking_can_be_compacted() {
        // As Claude does: thinking is refused when the tools it had are missing.
        let (mut a, dir) = with_claude("compact-thinking", "", |body| {
            let empty = body["messages"].as_array().unwrap().iter().any(|m| m["content"].as_array().is_some_and(|c| c.is_empty()));
            match body.to_string().contains("\"type\":\"thinking\"") || empty {
                true => (400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"bound to a different conversation"}}"#.into()),
                false => (200, claude_says("We read a.txt.", "end_turn")),
            }
        })
        .await;
        let think = || Block::Opaque { provider: "a".into(), value: serde_json::json!({"type": "thinking", "thinking": "", "signature": "s"}) };
        let call = Block::ToolUse { id: "t".into(), name: "Read".into(), input: serde_json::json!({"file_path": "a.txt"}) };
        let result = Block::ToolResult { tool_use_id: "t".into(), content: "hello".into(), is_error: false, images: Vec::new() };
        a.messages = vec![
            Message::user_text("read a.txt"),
            Message { role: Role::Assistant, content: vec![think(), call] },
            Message { role: Role::User, content: vec![result] },
            Message { role: Role::Assistant, content: vec![think()] },
            Message::user_text("go on"),
        ];
        a.compact(None).await.unwrap();
        assert!(a.messages[0].text().contains("We read a.txt."));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What Claude notes in its thinking: all that was there before it. `before`: of the same reply.
    fn signed(body: &Value, messages: &[Value], before: &[Value]) -> Value {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut all = serde_json::json!([body["system"], body["tools"], messages, before]);
        // It says where to cache, and is no part of what was said.
        for b in all[2].as_array_mut().into_iter().flatten().filter_map(|m| m["content"].as_array_mut()).flatten() {
            b.as_object_mut().unwrap().remove("cache_control");
        }
        let mut h = DefaultHasher::new();
        all.to_string().hash(&mut h);
        h.finish().to_string().into()
    }

    /// Claude's answer to a request with thinking that had something else before it.
    fn refused_thinking(body: &Value) -> Option<(u16, String)> {
        let messages = body["messages"].as_array()?;
        let wrong = |(i, m): (usize, &Value)| {
            let blocks = m["content"].as_array().unwrap();
            blocks.iter().enumerate().any(|(j, b)| b["type"] == "thinking" && b["signature"] != signed(body, &messages[..i], &blocks[..j]))
        };
        let said = "messages.1.content.2: Invalid `signature` in `thinking` block. The block is bound to a different conversation: `tools` changed.";
        let error = serde_json::json!({"type": "error", "error": {"type": "invalid_request_error", "message": said}});
        messages.iter().enumerate().any(wrong).then(|| (400, error.to_string()))
    }

    #[tokio::test]
    async fn claude_gets_its_thinking_back_only_after_what_it_wrote_before_it() {
        // It thinks before each of two calls. The first one has another program's name for
        // the path, which is put right before it is run.
        let (mut a, dir) = with_claude("thinking-between", "max_steps = 4", |body| {
            let messages = body["messages"].as_array().unwrap();
            if let Some(no) = refused_thinking(body) {
                return no;
            }
            if messages.len() > 1 {
                let kept = body.to_string().matches("\"type\":\"thinking\"").count();
                return (200, claude_says(&format!("done, with {kept}"), "end_turn"));
            }
            let think = |before: &[Value]| serde_json::json!({"type": "thinking", "thinking": "", "signature": signed(body, messages, before)});
            let call = |id: &str, input: Value| serde_json::json!({"type": "tool_use", "id": id, "name": "Read", "input": input});
            let first = [think(&[]), call("t1", serde_json::json!({"path": "a.txt"}))];
            let all = [&first[..], &[think(&first), call("t2", serde_json::json!({"file_path": "b.txt"}))]].concat();
            let sent = all.into_iter().map(|mut b| {
                let piece = match b["type"] == "thinking" {
                    true => serde_json::json!({"type": "signature_delta", "signature": b["signature"].take()}),
                    false => serde_json::json!({"type": "input_json_delta", "partial_json": b["input"].take().to_string()}),
                };
                (b, piece)
            });
            (200, claude_sends(&sent.collect::<Vec<_>>(), "tool_use"))
        })
        .await;
        assert_eq!(a.run_turn("read them".into()).await.unwrap(), "done, with 1");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_chat_goes_on_when_claude_does_not_take_its_thinking_back() {
        let (mut a, dir) = with_claude("thinking-refused", "", |body| {
            let tools = body["tools"].as_array().map_or(0, Vec::len);
            refused_thinking(body).unwrap_or_else(|| (200, claude_says(&format!("ok, {tools}"), "end_turn")))
        })
        .await;
        for chat in [false, true] {
            a.set_chat_mode(chat);
            a.drop_outdated_thinking();
            let think = Block::Opaque { provider: "a".into(), value: serde_json::json!({"type": "thinking", "thinking": "", "signature": "of an older version"}) };
            a.messages = vec![Message::user_text("hi"), Message { role: Role::Assistant, content: vec![think, Block::Text { text: "hello".into() }] }];
            let said = a.run_turn("go on".into()).await.unwrap();
            assert_eq!(said, format!("ok, {}", a.prompt().tools.len()), "it can still use its tools");
            assert_eq!(a.messages[1].content.len(), 1, "it would be refused again each time");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_files_it_works_on_come_with_the_summary() {
        let (mut a, dir) = with_claude("compact-files", "", |_| (200, claude_says("We work on it.", "end_turn"))).await;
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("big.txt"), "x\n".repeat(100_000)).unwrap();
        let step = |name: &str, path: &str, is_error: bool| {
            let call = Block::ToolUse { id: "t".into(), name: name.into(), input: serde_json::json!({ "file_path": path }) };
            let result = Block::ToolResult { tool_use_id: "t".into(), content: "old".into(), is_error, images: Vec::new() };
            [Message { role: Role::Assistant, content: vec![call] }, Message { role: Role::User, content: vec![result] }]
        };
        let steps = [step("Read", "a.txt", false), step("Read", "big.txt", false), step("Read", "gone.txt", true), step("Edit", "a.txt", false)];
        a.messages = std::iter::once(Message::user_text("go")).chain(steps.into_iter().flatten()).collect();
        a.compact(None).await.unwrap();
        let said = a.messages[0].text();
        assert!(said.contains("We work on it.") && said.contains("     1\tone\n     2\ttwo\n"), "{said}");
        assert_eq!(said.matches("\n## ").count(), 1, "{said}");
        assert!(a.ctx.is_as_read(&dir.join("a.txt")) && !a.ctx.was_read(&dir.join("big.txt")));
        // After an answer the work is done.
        a.messages = vec![Message::user_text("go")];
        a.messages.extend(step("Read", "a.txt", false));
        a.messages.push(Message::assistant_text("done"));
        a.compact(None).await.unwrap();
        assert!(!a.messages[0].text().contains("two") && !a.ctx.was_read(&dir.join("a.txt")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_declined_summary_does_not_replace_the_conversation() {
        let (mut a, dir) = with_claude("compact-declined", "", |_| (200, claude_says("The user wanted", "refusal"))).await;
        a.messages = vec![Message::user_text("read a.txt"), Message::assistant_text("done")];
        let error = a.compact(None).await.err().map(|e| e.to_string()).unwrap_or_default();
        assert_eq!((a.messages[0].text().as_str(), a.messages.len()), ("read a.txt", 2));
        assert!(error.contains("declined"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_chats_model_writes_the_summary_when_the_task_model_cannot() {
        let (mut a, dir) = with_claude("compact-own", "fast_model = \"a/small\"", |body| match body["model"] == "small" {
            true => (404, "no such model".into()),
            false => (200, claude_says("We read a.txt.", "end_turn")),
        })
        .await;
        a.messages = vec![Message::user_text("read a.txt"), Message::assistant_text("done")];
        a.compact(None).await.unwrap();
        assert!(a.messages[0].text().contains("We read a.txt."));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn notices(a: &mut Agent) -> Arc<Mutex<Vec<String>>> {
        let all: Arc<Mutex<Vec<String>>> = Arc::default();
        let inner = all.clone();
        a.sink = Arc::new(move |ev| {
            if let AgentEvent::Notice { text } = ev {
                inner.lock().unwrap().push(text);
            }
        });
        all
    }

    #[tokio::test]
    async fn a_failed_compaction_is_not_tried_again_at_every_step() {
        let settings = "max_steps = 6\ncontext_windows = { \"a/m\" = 8000 }";
        let (mut a, dir) = with_claude("compact-fails", settings, |body| match body["tools"].is_array() {
            // Another call each time: notes about the same one would fill the context too.
            true => (200, claude_calls("LS", &format!(r#"{{"path": ".{}"}}"#, "/.".repeat(body["messages"].as_array().map_or(0, Vec::len))), "tool_use")),
            false => (400, "no".into()),
        })
        .await;
        let notices = notices(&mut a);
        a.run_turn("x".repeat(24_000)).await.unwrap();
        assert_eq!(notices.lock().unwrap().iter().filter(|n| n.starts_with("could not compact")).count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The user writes `text` while the turn runs. None once the agent took it.
    fn write_meanwhile(a: &mut Agent, text: &str) -> Arc<Mutex<Option<String>>> {
        let message = Arc::new(Mutex::new(Some(text.to_string())));
        let inner = message.clone();
        a.inbox = Some(Arc::new(move || inner.lock().unwrap().take().map(|text| (text, Vec::new()))));
        message
    }

    #[tokio::test]
    async fn a_message_is_added_only_when_a_step_follows() {
        let (mut a, dir) = with_claude("last-step", "max_steps = 1", |_| (200, claude_calls("LS", r#"{"path": "."}"#, "tool_use"))).await;
        let message = write_meanwhile(&mut a, "and this?");
        a.run_turn("look".into()).await.unwrap();
        assert!(message.lock().unwrap().is_some(), "nothing would have answered it");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_added_message_does_not_end_up_in_a_summary() {
        let (mut a, dir) = with_claude("inbox-compact", "context_windows = { \"a/m\" = 8000 }", |body| {
            match (body["tools"].is_array(), body["messages"].to_string().contains("We looked.")) {
                (false, _) => (200, claude_says("We looked.", "end_turn")),
                (true, false) => (200, claude_calls("LS", r#"{"path": "."}"#, "tool_use")),
                (true, true) => (200, claude_says("done", "end_turn")),
            }
        })
        .await;
        write_meanwhile(&mut a, "and this?");
        a.run_turn("x".repeat(24_000)).await.unwrap();
        let said: Vec<String> = a.messages.iter().map(Message::text).collect();
        assert!(said[0].contains("We looked."), "{said:?}");
        assert_eq!(said[2..], ["and this?", "done"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_call_cut_off_by_the_length_limit_is_not_run() {
        let (mut a, dir) = with_claude("cut-call", "", |body| {
            let messages = body["messages"].to_string();
            match (messages.contains("tool_result"), messages.contains("cut early")) {
                (true, _) => (200, claude_says("done", "end_turn")),
                (false, true) => (200, claude_calls("LS", "", "max_tokens")),
                (false, false) => (200, claude_calls("LS", r#"{"path": "."#, "max_tokens")),
            }
        })
        .await;
        let notices = notices(&mut a);
        for prompt in ["cut early", "cut late"] {
            a.messages.clear();
            a.run_turn(prompt.into()).await.unwrap();
            let Block::ToolResult { content, .. } = &a.messages[2].content[0] else { panic!("no result") };
            assert!(content.contains("max_tokens"), "{prompt}: {content}");
        }
        assert_eq!(notices.lock().unwrap().iter().filter(|n| *n == "response hit max_tokens").count(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_instructions_name_the_projects_tests() {
        let (_, dir) = tools::test_ctx("prompt-tests");
        assert!(!system_prompt(&dir, "a/m", false, None, false, false).contains("the project's tests"));
        std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        let s = system_prompt(&dir, "a/m", false, None, false, false);
        assert!(s.contains("\n- Command that runs the project's tests: `cargo test`\n- Platform: "), "{s}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The text of the last message in a request, which for a result is its content.
    fn asked_last(body: &Value) -> String {
        let last = body["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or_default();
        last["content"].as_array().into_iter().flatten().map(|b| b["text"].as_str().or(b["content"].as_str()).unwrap_or("").to_string()).collect::<Vec<_>>().join("\n")
    }

    #[tokio::test]
    async fn an_almost_right_call_runs_and_a_wrong_one_names_the_tools() {
        let (mut a, dir) = with_claude("almost", "", |body| {
            (200, match asked_last(body).as_str() {
                "go" => claude_calls("read_file", r#"{"path": "a.txt", "limit": "1"}"#, "tool_use"),
                said if said.contains("hello") => claude_calls("Fly", "{}", "tool_use"),
                _ => claude_says("Done.", "end_turn"),
            })
        })
        .await;
        std::fs::write(dir.join("a.txt"), "hello\nworld\n").unwrap();
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "Done.");
        let calls = a.messages[1].tool_uses();
        assert_eq!((calls[0].1.as_str(), &calls[0].2), ("Read", &serde_json::json!({"file_path": "a.txt", "limit": 1})));
        let said = |i: usize| serde_json::to_string(&a.messages[i].content).unwrap();
        assert!(said(2).contains("hello") && !said(2).contains("world"), "{}", said(2));
        assert!(said(4).contains("`Fly` is not available in this conversation. Its tools are: Read, Write,"), "{}", said(4));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_background_command_that_ended_is_told_with_the_next_result() {
        // It ends once the file `stop` is there, which the second call makes.
        const COMMAND: &str = if cfg!(windows) {
            "'up'; while (-not (Test-Path stop)) { Start-Sleep -Milliseconds 50 }; 'broken'; exit 3"
        } else {
            "echo up; while [ ! -e stop ]; do sleep 0.05; done; echo broken; exit 3"
        };
        let (mut a, dir) = with_claude("news", "", |body| {
            let said = asked_last(body);
            (200, match said.as_str() {
                "go" => claude_calls("Bash", &serde_json::json!({"command": COMMAND, "background": true}).to_string(), "tool_use"),
                _ if said.contains("as number 1") => claude_calls("Write", r#"{"file_path": "stop", "content": ""}"#, "tool_use"),
                _ if said.contains("[Background command 1 (`") => claude_says("It broke.", "end_turn"),
                _ => claude_calls("Bash", r#"{"command": "sleep 1"}"#, "tool_use"),
            })
        })
        .await;
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "It broke.");
        let told = serde_json::to_string(&a.messages[a.messages.len() - 2].content).unwrap();
        assert!(told.contains("exit code 3. The end of its output:]\\nup\\nbroken"), "{told}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_reply_that_only_says_what_comes_next_is_not_the_end() {
        let (mut a, dir) = with_claude("announced", "", |body| {
            let said = asked_last(body);
            (200, match said.as_str() {
                "go" => claude_says("I see. Let me list the files.", "end_turn"),
                _ if said.contains("[Note from Noesys, not from the user:") => claude_calls("LS", "{}", "tool_use"),
                _ => claude_says("Done.", "end_turn"),
            })
        })
        .await;
        let notices = notices(&mut a);
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "Done.");
        assert_eq!(a.messages.len(), 6);
        assert_eq!(*notices.lock().unwrap(), ["the last reply only said what comes next; asked the model to go on"]);
        // A chat without tools can only talk.
        a.messages.clear();
        a.set_chat_mode(true);
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "I see. Let me list the files.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn open_tasks_are_not_the_end() {
        let (mut a, dir) = with_claude("tasks", "", |body| {
            let said = asked_last(body);
            (200, match said.as_str() {
                "go" => claude_calls("TodoWrite", r#"{"todos": [{"content": "one", "status": "in_progress"}, "two"]}"#, "tool_use"),
                _ if said.contains("2 tasks of the list are still open") => claude_calls("TodoWrite", r#"{"todos": [{"content": "one", "status": "done"}]}"#, "tool_use"),
                _ if said.contains("[x] one") => claude_says("Now it is.", "end_turn"),
                _ => claude_says("All done!", "end_turn"),
            })
        })
        .await;
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "Now it is.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_empty_reply_is_asked_for_once_more() {
        use std::sync::atomic::AtomicUsize;
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let (mut a, dir) = with_claude("empty", "", |body| {
            let said = asked_last(body);
            (200, match said.as_str() {
                "once" if ASKED.fetch_add(1, Ordering::Relaxed) == 1 => claude_calls("LS", "{}", "tool_use"),
                "once" | "always" => claude_says("", "end_turn"),
                _ if said.contains("your last reply was empty") => claude_says("Here I am.", "end_turn"),
                _ => claude_says("\n", "end_turn"),
            })
        })
        .await;
        assert_eq!(a.run_turn("once".into()).await.unwrap(), "Here I am.");
        assert_eq!(a.messages.len(), 4, "nothing empty is kept");
        let notices = notices(&mut a);
        assert_eq!(a.run_turn("always".into()).await.unwrap(), "");
        assert_eq!(*notices.lock().unwrap(), ["the model returned an empty reply; asking again", "the model returned an empty reply"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_conversation_is_kept_before_every_step() {
        let (mut a, dir) = with_claude("keep", "", |body| {
            let wrote = body["messages"].to_string().contains("tool_result");
            (200, if wrote { claude_says("done", "end_turn") } else { claude_calls("Write", r#"{"file_path": "made.txt", "content": "1"}"#, "tool_use") })
        })
        .await;
        let kept: Arc<Mutex<Vec<usize>>> = Arc::default();
        let kept_in = kept.clone();
        a.keep = Some(Arc::new(move |a| kept_in.lock().unwrap().push(a.messages.len())));
        a.run_turn("go".into()).await.unwrap();
        // The request alone, and then with the call and its result.
        assert_eq!((kept.lock().unwrap().as_slice(), a.messages.len()), (&[1, 3][..], 4));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_model_that_goes_in_circles_is_stopped() {
        let (mut a, dir) = with_claude("circles", "", |_| (200, claude_calls("LS", "{}", "tool_use"))).await;
        let notices = notices(&mut a);
        a.run_turn("go".into()).await.unwrap();
        assert_eq!(a.messages.len(), 1 + 2 * 6);
        let result = |n: usize| serde_json::to_string(&a.messages[2 * n].content).unwrap();
        assert!(!result(2).contains("Note from Noesys") && result(3).contains("this same call 3 times"), "{}", result(3));
        assert!(notices.lock().unwrap()[0].contains("the same call over and over"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_model_named_after_vision_keeps_its_images() {
        let (mut a, dir) = with_claude("vision-name", "", |body| {
            let messages = body["messages"].to_string();
            match (messages.contains("\"image\""), messages.contains("be blind")) {
                (false, _) => (200, claude_says("ok", "end_turn")),
                (true, false) => (400, "the model is being provisioned".into()),
                (true, true) => (400, "llama-3.2-vision does not support image input".into()),
            }
        })
        .await;
        a.set_model("a/llama-3.2-vision:11b".into());
        let call = Block::ToolUse { id: "t".into(), name: "Read".into(), input: serde_json::json!({"file_path": "a.png"}) };
        a.messages = vec![
            Message::user_text("look"),
            Message { role: Role::Assistant, content: vec![call] },
            Message { role: Role::User, content: vec![shot("x")] },
            Message::assistant_text("a cat"),
        ];
        assert!(a.run_turn("and now?".into()).await.is_err(), "this error is not about images");
        assert_eq!(shown(&a.messages), ["x"]);
        a.run_turn("be blind".into()).await.unwrap();
        assert!(shown(&a.messages).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_sub_agents_report_says_that_it_was_cut_short() {
        let (a, dir) = with_claude("sub-agent-cut", "", |_| (200, claude_says("So far I found", "max_tokens"))).await;
        let out = run_sub_agent(a.ctx.clone(), serde_json::json!({"prompt": "look"}), Arc::new(|_| {})).await.unwrap();
        assert_eq!(out.content, "So far I found\n\n[response hit max_tokens]");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn no_credit() -> (u16, String) {
        (400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low"}}"#.into())
    }

    #[tokio::test]
    async fn a_task_goes_on_with_a_backup_when_the_credit_runs_out_in_the_middle() {
        let (mut a, dir) = with_claude("backup", "backup_models = [\"a/spare\"]", |body| {
            let begun = body["messages"].to_string().contains("tool_result");
            match (body["model"] == "m", begun) {
                (true, false) => (200, claude_calls("LS", r#"{"path": "."}"#, "tool_use")),
                (true, true) => no_credit(),
                // The other one gets all that was done so far.
                (false, true) => (200, claude_says("done", "end_turn")),
                (false, false) => (500, "it was asked too early".into()),
            }
        })
        .await;
        let notices = notices(&mut a);
        assert_eq!(a.run_turn("look".into()).await.unwrap(), "done");
        assert_eq!(*notices.lock().unwrap(), ["a/m is out of credit (Your credit balance is too low) - falling back to a/spare"]);
        assert_eq!(a.calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a/m", "a/spare"]);
        assert_eq!(a.model, "a/m", "the chat stays with the model that was chosen for it");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_agent_goes_on_with_the_models_behind_its_own() {
        let settings = "fast_model = \"a/small\"\n[agents.builder]\nmodels = [\"a/code\"]";
        let (mut a, dir) = with_claude("agent-backup", settings, |body| {
            let sub = body["system"].to_string().contains("You are a sub-agent");
            match body["model"] == "m" {
                // The chat's own model is the last in line.
                true if sub && body.to_string().contains("Make the change you are asked for") => (200, claude_says("I built it", "end_turn")),
                true if body["messages"].to_string().contains("I built it") => (200, claude_says("done", "end_turn")),
                true => (200, claude_calls("Agent", r#"{"agent": "builder", "description": "build", "prompt": "Build it"}"#, "tool_use")),
                false => no_credit(),
            }
        })
        .await;
        let notices = notices(&mut a);
        assert_eq!(a.run_turn("go".into()).await.unwrap(), "done");
        let Block::ToolResult { content, .. } = &a.messages[2].content[0] else { panic!("no result") };
        assert_eq!(content, "I built it\n\n[builder: a/m]");
        assert_eq!(
            *notices.lock().unwrap(),
            [
                "builder: a/code is out of credit (Your credit balance is too low) - falling back to a/small",
                "builder: a/small is out of credit (Your credit balance is too low) - falling back to a/m",
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_agent_that_answers_a_chat_has_its_own_models_and_tools() {
        let settings = "backup_models = [\"a/spare\"]\n[agents.advisor]\nmodels = [\"a/deep\", \"a/deeper\"]\n[agents.builder]\nenabled = true";
        let (mut a, dir) = with_claude("role", settings, |body| (200, claude_says(body["model"].as_str().unwrap(), "end_turn"))).await;
        let has = |a: &Agent, tool: &str| a.prompt().tools.iter().any(|t| t.name == tool);
        assert!(has(&a, "Edit") && has(&a, "Bash") && a.prompt().system.contains("Hand work to your agents"));
        a.set_role(team::find(&a.ctx.config, "advisor"));
        assert_eq!(a.models(), ["a/deep", "a/deeper", "a/m", "a/spare"]);
        assert!(!has(&a, "Edit") && !has(&a, "Bash") && has(&a, "Read") && has(&a, "TodoWrite"));
        let Prompt { system, tools } = a.prompt();
        assert!(system.contains("the agent `advisor`") && system.contains("Think the problem through") && system.contains("- Model: a/deep\n"));
        let agents = tools.iter().find(|t| t.name == "Agent").unwrap().input_schema["properties"]["agent"]["enum"].to_string();
        assert_eq!(agents, r#"["explorer","researcher"]"#, "not one that may do more");
        assert_eq!((a.run_turn("hi".into()).await.unwrap().as_str(), a.model.as_str()), ("deep", "a/m"));
        // Agents that it calls stay as limited as it is, and its models stand in for theirs.
        let ask = |input: Value| run_sub_agent(a.ctx.clone(), input, Arc::new(|_| {}));
        let no = ask(serde_json::json!({"agent": "builder", "prompt": "x"})).await.err().unwrap().to_string();
        assert_eq!(no, "there is no agent `builder` here; choose one of: explorer, researcher");
        assert_eq!(a.ctx.asker.lock().unwrap().models, ["a/deep", "a/deeper", "a/m", "a/spare"]);
        a.set_role(None);
        assert_eq!((a.first_model().as_str(), has(&a, "Edit")), ("a/m", true));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_conversation_is_shortened_for_a_stand_in_and_the_question_stays() {
        let settings = "backup_models = [\"a/spare\"]\ncontext_windows = { \"a/spare\" = 8000 }";
        let (mut a, dir) = with_claude("shorten", settings, |body| {
            let messages = body["messages"].to_string();
            match (body["model"] == "spare", body["tools"].is_array()) {
                (false, _) => no_credit(),
                (true, false) => (200, claude_says("We looked.", "end_turn")),
                (true, true) if messages.contains("xxxx") => (400, "it got the whole conversation".into()),
                (true, true) => (200, claude_says("done", "end_turn")),
            }
        })
        .await;
        a.messages = vec![Message::user_text("x".repeat(40_000)), Message::assistant_text("ok")];
        assert_eq!(a.run_turn("and now?".into()).await.unwrap(), "done");
        let said: Vec<String> = a.messages.iter().map(Message::text).collect();
        assert!(said[0].contains("We looked."), "{said:?}");
        assert_eq!((&said[2..], a.turn_start), (&["and now?".to_string(), "done".into()][..], 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_stand_in_that_seems_too_small_is_asked_when_nothing_can_be_shortened() {
        // The tools alone seem to take more than it holds, and there is nothing to summarise.
        let settings = "backup_models = [\"a/spare\"]\ncontext_windows = { \"a/spare\" = 2000 }";
        let (mut a, dir) = with_claude("small-backup", settings, |body| match body["model"] == "spare" {
            true if body["messages"].to_string().contains("too much") => (400, r#"{"error":{"message":"prompt is too long: 3000 tokens > 2000 maximum"}}"#.into()),
            true => (200, claude_says("done", "end_turn")),
            false => no_credit(),
        })
        .await;
        assert_eq!(a.run_turn("hi".into()).await.unwrap(), "done");
        assert_eq!(a.calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a/spare"], "and no summary was written");
        // When it really is too small, that is what the user gets to read.
        a.messages.clear();
        let e = a.run_turn("too much".into()).await.unwrap_err().to_string();
        assert!(e.contains("a/m is out of credit") && e.contains("3000 tokens > 2000 maximum"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_model_that_holds_less_than_the_settings_say_gets_a_summary() {
        let (mut a, dir) = with_claude("too-long", "", |body| {
            let long = body["messages"].to_string().len() > 20_000;
            match (long, body["tools"].is_array()) {
                (true, _) => (400, r#"{"error":{"message":"prompt is too long: 9000 tokens > 8000 maximum"}}"#.into()),
                (false, true) => (200, claude_says("done", "end_turn")),
                (false, false) => (200, claude_says("We read it.", "end_turn")),
            }
        })
        .await;
        let call = Block::ToolUse { id: "t".into(), name: "Read".into(), input: serde_json::json!({"file_path": "a.txt"}) };
        let result = Block::ToolResult { tool_use_id: "t".into(), content: "x".repeat(60_000), is_error: false, images: Vec::new() };
        let history = vec![
            Message::user_text("read a.txt"),
            Message { role: Role::Assistant, content: vec![call] },
            Message { role: Role::User, content: vec![result] },
            Message::assistant_text("I did"),
        ];
        a.messages = history.clone();
        assert_eq!(a.run_turn("and now?".into()).await.unwrap(), "done");
        assert!(a.messages[0].text().contains("We read it.") && a.messages[2].text() == "and now?");
        // Nothing is left to summarise: the message itself is too long.
        a.messages.clear();
        let e = a.run_turn("x".repeat(30_000)).await.unwrap_err();
        assert!(e.to_string().contains("prompt is too long"), "{e}");
        assert_eq!(a.messages.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_first_choice_goes_on_without_images_rather_than_a_backup_with_them() {
        let (mut a, dir) = with_claude("images-backup", "backup_models = [\"a/eyes\"]", |body| {
            match (body["model"] == "eyes", body["messages"].to_string().contains("\"image\"")) {
                (true, _) => (200, claude_says("I see", "end_turn")),
                (false, true) => (400, "this model does not support image input".into()),
                (false, false) => (200, claude_says("ok", "end_turn")),
            }
        })
        .await;
        let call = Block::ToolUse { id: "t".into(), name: "Read".into(), input: serde_json::json!({"file_path": "a.png"}) };
        a.messages = vec![Message::user_text("look"), Message { role: Role::Assistant, content: vec![call] }, Message { role: Role::User, content: vec![shot("x")] }, Message::assistant_text("done")];
        assert_eq!(a.run_turn("go on".into()).await.unwrap(), "ok");
        assert!(shown(&a.messages).is_empty());
        // The user's own image is what the question is about, so there the backup answers.
        let mine = vec![Block::Image { media_type: "image/png".into(), data: "x".into() }];
        assert_eq!(a.run_turn_with("what is this?".into(), mine).await.unwrap(), "I see");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_plain_chat_drops_its_tools_before_it_changes_models() {
        let (mut a, dir) = with_claude("chat-tools", "backup_models = [\"a/other\"]", |body| match (body["model"] == "m", body["tools"].is_array()) {
            (true, true) => (400, "m does not support tools".into()),
            (true, false) => (200, claude_says("ok", "end_turn")),
            (false, _) => (200, claude_says("not me", "end_turn")),
        })
        .await;
        a.set_chat_mode(true);
        assert!(!a.prompt().tools.is_empty(), "Memory and Planner");
        assert_eq!(a.run_turn("hi".into()).await.unwrap(), "ok");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_terminal_goes_on_without_a_declined_message() {
        let (mut a, dir) = with_claude("declined", "", |body| match body["messages"].to_string().contains("bad") {
            true => (200, claude_says("Let me", "refusal")),
            false => (200, claude_says("ok", "end_turn")),
        })
        .await;
        assert_eq!(a.run_turn("bad".into()).await.unwrap(), "", "the start of a declined reply is no answer");
        assert_eq!(a.run_turn("good".into()).await.unwrap(), "ok");
        a.inbox = Some(Arc::new(|| None));
        a.run_turn("bad".into()).await.unwrap();
        assert_eq!(a.messages.last().unwrap().text(), "bad", "the web UI shows it, to be edited");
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

    #[tokio::test]
    async fn old_results_are_shortened_before_the_conversation_is_summarised() {
        let (mut a, dir) = with_claude("shorten", "context_windows = { \"a/m\" = 20000 }", |body| match body["tools"].is_array() {
            true => (200, claude_says("done", "end_turn")),
            false => (400, "no summary is needed".into()),
        })
        .await;
        let call = |name: &str, input: Value, chars: usize| {
            let result = Block::ToolResult { tool_use_id: "t".into(), content: format!("start{}end", "-".repeat(chars)), is_error: false, images: Vec::new() };
            let think = Block::Opaque { provider: "a".into(), value: serde_json::json!({"type": "thinking", "thinking": "", "signature": "s"}) };
            let call = Block::ToolUse { id: "t".into(), name: name.into(), input };
            [Message { role: Role::Assistant, content: vec![think, call] }, Message { role: Role::User, content: vec![result] }]
        };
        let file = |name: &str| serde_json::json!({"file_path": name});
        a.messages = vec![Message::user_text("go")];
        for (name, input, chars) in [("Read", file("a"), 15_000), ("Read", file("b"), 15_000), ("LS", file("c"), 100), ("Read", file("b"), 9_000), ("Bash", file("d"), 9_000)] {
            a.messages.extend(call(name, input, chars));
        }
        for f in ["a", "b"] {
            std::fs::write(dir.join(f), "x").unwrap();
            a.ctx.mark_read(&dir.join(f));
        }
        a.messages.push(Message::assistant_text("So far."));
        a.run_turn("go on".into()).await.unwrap();
        let sizes: Vec<usize> = a.messages.iter().flat_map(|m| &m.content).filter_map(|b| if let Block::ToolResult { content, .. } = b { Some(content.len()) } else { None }).collect();
        assert!(sizes[0] < 700 && sizes[1] < 700 && sizes[2..] == [108, 9_008, 9_008], "{sizes:?}");
        let Block::ToolResult { content, .. } = &a.messages[2].content[0] else { panic!("no result") };
        assert!(content.starts_with("start---") && content.contains("---end\n[Shortened"), "{content}");
        assert!(!a.messages.iter().flat_map(|m| &m.content).any(|b| matches!(b, Block::Opaque { .. })));
        assert!(!a.ctx.was_read(&dir.join("a")) && a.ctx.was_read(&dir.join("b")), "it still sees the second look at b");
        // Little to gain: then a summary is better.
        assert!(!a.shorten_old_results(0, 12_000));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_summary_does_not_lose_what_was_asked() {
        let (mut a, dir) = with_claude("facts", "context_windows = { \"a/m\" = 8000 }", |body| {
            let messages = body["messages"].to_string();
            (200, match body["tools"].is_array() {
                false => claude_says("SUMMARY", "end_turn"),
                true if messages.contains("SUMMARY") => claude_says("done", "end_turn"),
                // Until the context is full. The instructions are not equally long on every system.
                true => claude_calls("Write", &format!(r#"{{"file_path": "made.txt", "content": "{:01$}"}}"#, messages.len(), 900), "tool_use"),
            })
        })
        .await;
        a.ctx = Arc::new(ToolCtx { config: a.ctx.config.clone(), router: a.ctx.router.clone(), todos: Mutex::new(vec![tools::Todo { content: "one more".into(), status: "pending".into() }]), ..tools::test_ctx("facts").0 });
        a.run_turn(format!("Keep the name FOO. {}", "x".repeat(7_000))).await.unwrap();
        let summary = a.messages[0].text();
        for part in ["SUMMARY\n\n#", "word for word\nKeep the name FOO. xxx", "# The task list\n[ ] one more", "- made.txt"] {
            assert!(summary.contains(part), "{part}: {summary}");
        }
        assert!(summary.contains("# The files you worked on last") && a.ctx.was_read(&dir.join("made.txt")), "it still sees that file: {summary}");
        a.compact(None).await.unwrap();
        assert!(!a.messages[0].text().contains("Keep the name FOO"), "that is done now");
        let _ = std::fs::remove_dir_all(dir);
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
