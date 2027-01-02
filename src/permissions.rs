//! Permission gate for side-effecting tools.
//!
//! Rules look like `Tool` or `Tool(pattern)` where `pattern` is a `*`
//! wildcard matched against the tool's primary argument (command, path, url).
//!
//! File tools are scoped to the workspace: a path that really lies outside it
//! (after `..`, symlinks and junctions) needs the user's approval in every mode
//! but `bypass`, reads included.

use crate::agent::{AgentEvent, Sink};
use crate::config::{plain_path, PermissionMode, PermissionsConfig};
use crate::team::Access;
use crate::tools::aside;
use crate::ui;
use regex::Regex;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Class {
    ReadOnly,
    Edit,
    Exec,
}

/// Why the mode `Plan` stops a call, for the model.
pub const ONLY_A_PLAN: &str = "the user wants to see a plan first, so nothing can be changed or run yet. Go on with reading, then write the plan";

pub fn class_of(tool: &str) -> Class {
    match tool {
        "Write" | "Edit" | "GenerateImage" => Class::Edit,
        "Bash" | "WebFetch" | "WebSearch" | "PortScan" | "WebAudit" | "BrowserOpen" | "BrowserTab" | "BrowserAct" | "TerminalRead" => Class::Exec,
        // MCP tools can do anything, unless the server marks them read-only.
        t if t.starts_with("mcp__") => {
            if crate::mcp::is_read_only(t) {
                Class::ReadOnly
            } else {
                Class::Exec
            }
        }
        _ => Class::ReadOnly,
    }
}

pub enum Decision {
    Allow,
    Deny(String),
}

/// The user's reply to an approval request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    /// Allow, and don't ask again for the same thing in this chat.
    Always,
    /// Deny, optionally telling the model what to do instead.
    Deny(Option<String>),
    /// What the user said to a question of the model (see `ask`).
    Said(String),
}

impl Answer {
    /// Only an explicit yes allows: an empty or unknown answer is a no.
    pub fn parse(answer: &str, feedback: Option<&str>) -> Answer {
        let said = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => Answer::Allow,
            "a" | "always" => Answer::Always,
            "n" | "no" | "" => Answer::Deny(feedback.and_then(said)),
            "said" => feedback.and_then(said).map_or(Answer::Deny(None), Answer::Said),
            _ => Answer::Deny(said(answer)),
        }
    }
}

/// Pending web approvals: id -> channel the HTTP handler answers on.
pub type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Answer>>>>;

/// A question of the model, with answers to choose from.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Question {
    pub question: String,
    pub options: Vec<Choice>,
    /// More than one may be chosen.
    pub multiple: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

impl Question {
    /// As the model wrote it; some write the choices as plain text.
    pub fn read(input: &serde_json::Value) -> Result<Question, String> {
        let text = |v: &serde_json::Value| v.as_str().unwrap_or("").trim().to_string();
        let question = text(&input["question"]);
        if question.is_empty() {
            return Err("`question` is empty".into());
        }
        let mut options: Vec<Choice> = Vec::new();
        for o in input["options"].as_array().into_iter().flatten() {
            let label = if o.is_string() { text(o) } else { text(&o["label"]) };
            if !label.is_empty() && !options.iter().any(|x| x.label == label) {
                options.push(Choice { label, description: text(&o["description"]) });
            }
        }
        if options.len() > 6 {
            return Err("give at most 6 options; the user can also write an answer of their own".into());
        }
        Ok(Question { question, options, multiple: input["multiple"].as_bool() == Some(true) })
    }

    /// What was typed in the terminal: numbers stand for the choices.
    fn chosen(&self, said: &str) -> Option<String> {
        let said = said.trim();
        let numbers: Option<Vec<&str>> = said
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(|n| n.parse::<usize>().ok().and_then(|n| self.options.get(n.checked_sub(1)?)).map(|o| o.label.as_str()))
            .collect();
        match numbers {
            _ if said.is_empty() => None,
            Some(n) if n.len() == 1 || self.multiple => Some(n.join(", ")),
            _ => Some(said.to_string()),
        }
    }
}

pub enum Approver {
    /// Prompt on stdin.
    Terminal,
    /// Nobody to ask: deny.
    Deny,
    /// Emit a Permission event and wait for POST /api/approvals/:id.
    Web(PendingMap),
}

const WEB_APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// One tool call, as the gate sees it.
pub struct Action<'a> {
    pub tool: &'a str,
    /// What rules match against: the command, URL or path as the model wrote it.
    pub subject: &'a str,
    /// One line for the transcript.
    pub summary: &'a str,
    /// Everything the user is asked to approve (the whole command, the change...).
    pub detail: &'a str,
    /// The file or folder a file tool touches, resolved against `cwd`.
    pub path: Option<&'a Path>,
    pub cwd: &'a Path,
    /// In the browser: where. "Always" is for this site only.
    pub site: Option<&'a str>,
    /// What else the user should know before they decide.
    pub note: Option<&'a str>,
}

/// Something the user allowed with "always", for this chat only.
#[derive(Clone, PartialEq, Eq)]
enum Grant {
    /// A tool, inside the workspace, or in the browser "BrowserAct on example.com".
    Tool(String),
    /// A tool in one folder outside the workspace.
    Folder { tool: String, dir: PathBuf },
}

pub struct Permissions {
    pub mode: Mutex<PermissionMode>,
    /// Rules from the config file; never mutated.
    allow: Vec<String>,
    deny: Vec<String>,
    grants: Arc<Mutex<Vec<Grant>>>,
    approver: Approver,
}

// ---------------------------------------------------------------- rules

/// Characters that end a command and start another one (or redirect it). An
/// allow rule's `*` never matches them, so `Bash(git diff*)` doesn't also allow
/// `git diff; Remove-Item ...`.
fn is_shell_control(c: char) -> bool {
    matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '`' | '\n' | '\r')
}

/// Simple glob: '*' matches any run of characters that `star_ok` accepts.
fn wildcard(pattern: &str, text: &str, fold_case: bool, star_ok: impl Fn(char) -> bool) -> bool {
    let fold = |s: &str| if fold_case { s.to_lowercase() } else { s.to_string() };
    let p: Vec<char> = fold(pattern).chars().collect();
    let t: Vec<char> = fold(text).chars().collect();
    // reach[i]: the pattern so far matches the first i characters of the text.
    let mut reach = vec![false; t.len() + 1];
    reach[0] = true;
    for pc in p {
        if pc == '*' {
            for i in 1..=t.len() {
                reach[i] = reach[i] || (reach[i - 1] && star_ok(t[i - 1]));
            }
        } else {
            for i in (1..=t.len()).rev() {
                reach[i] = reach[i - 1] && t[i - 1] == pc;
            }
            reach[0] = false;
        }
    }
    reach[t.len()]
}

/// `Tool(pattern)` -> (tool, Some(pattern)); `Tool` -> (tool, None).
fn split_rule(rule: &str) -> (&str, Option<&str>) {
    match rule.trim().split_once('(') {
        Some((name, rest)) => (name.trim(), Some(rest.strip_suffix(')').unwrap_or(rest))),
        None => (rule.trim(), None),
    }
}

fn is_path_tool(tool: &str) -> bool {
    matches!(tool, "Read" | "Write" | "Edit" | "GenerateImage" | "Glob" | "Grep" | "LS")
}

fn slashes(p: &Path) -> String {
    plain_path(p).to_string_lossy().replace('\\', "/")
}

/// Windows paths and PowerShell commands don't care about case.
const FOLD_CASE: bool = cfg!(windows);

fn command_allowed(pattern: &str, command: &str) -> bool {
    let command = command.trim();
    if !wildcard(pattern, command, FOLD_CASE, |c| !is_shell_control(c)) {
        return false;
    }
    let Some((head, _)) = pattern.split_once('*') else { return true };
    // `git diff*` means the command `git diff`, not `git difftool`.
    let next = command.chars().nth(head.chars().count());
    if head.ends_with(|c: char| c.is_alphanumeric()) && next.is_some_and(|c| c.is_alphanumeric()) {
        return false;
    }
    // git's --output writes a file from otherwise read-only commands.
    let bare: String = command.to_lowercase().chars().filter(|c| !matches!(c, '"' | '\'')).collect();
    // In bash also `--o\utput` and `--o$x"utput"` are that option.
    let hidden = !cfg!(windows) && command.contains(['\\', '$']);
    !(bare.starts_with("git ") && (hidden || bare.contains("--out")) && !pattern.contains("--out"))
}

/// The commands of a chain, each with the operator in front of it. None when it isn't
/// certain where one ends: then the chain is only what a rule for all of it allows.
fn commands(line: &str) -> Option<Vec<(&'static str, String)>> {
    // Both streams in one, or errors thrown away: that changes no file.
    static HARMLESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|\s)2>(?:&1|\s?/dev/null|\s?\$null)(\s|[;|&]|$)").expect("valid pattern"));
    let line = HARMLESS.replace_all(line.trim(), "$1$2");
    // PowerShell takes these for quotes too, and in bash `\` hides one.
    let odd = |c: char| matches!(c, '\u{2018}'..='\u{201F}' | '`') || !cfg!(windows) && c == '\\';
    if line.contains(odd) {
        return None;
    }
    let (mut all, mut op, mut cur, mut quote) = (Vec::new(), "", String::new(), None);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let next = match c {
            '"' | '\'' => {
                match quote {
                    None => quote = Some(c),
                    Some(q) if q == c => quote = None,
                    _ => {}
                }
                None
            }
            '&' if chars.next_if_eq(&'&').is_some() => Some("&&"),
            '|' => Some(if chars.next_if_eq(&'|').is_some() { "||" } else { "|" }),
            ';' | '\n' | '\r' => Some(";"),
            _ => None,
        };
        match next {
            None => cur.push(c),
            Some(_) if quote.is_some() => return None,
            Some(next) => {
                all.push((op, std::mem::take(&mut cur).trim().to_string()));
                op = next;
            }
        }
    }
    all.push((op, cur.trim().to_string()));
    all.retain(|(op, c)| *op != ";" || !c.is_empty()); // an empty line
    quote.is_none().then_some(all)
}

/// A command that only shows what the agent may see anyway, or shortens what another one
/// prints. `dir`: where it runs, which `cd` changes; never out of the workspace.
fn only_looks(op: &str, command: &str, dir: &mut PathBuf, cwd: &Path) -> bool {
    static SHORTENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^(?:(?:head|tail)(?: -n)?(?: -?\d+)?|select(?:-object)? -(?:first|last) \d+|out-string|(?:grep|findstr|select-string)(?: -[a-z]+)* (?:"[^"$]*"|'[^']*'|[\w.-]+))$"#).expect("valid pattern")
    });
    if op == "|" {
        return SHORTENS.is_match(command);
    }
    let (name, rest) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
    // No variables, no other drives (`env:` is one), no network.
    let plain = |s: &str| !s.contains(|c: char| is_shell_control(c) || matches!(c, '$' | '~' | '*' | '?' | '[' | '@' | '%' | '#' | ','));
    let inside = |p: &Path| asked_path(p, cwd).starts_with(real_path(cwd));
    match name.to_lowercase().as_str() {
        "pwd" | "get-location" => rest.is_empty(),
        "echo" | "write-output" => plain(rest),
        "cd" | "set-location" => {
            let to = rest.trim().trim_matches(['"', '\'']);
            if to.is_empty() || to.starts_with('-') || to.contains(['"', '\'']) || !plain(to) || !inside(&dir.join(to)) || !dir.join(to).is_dir() {
                return false;
            }
            *dir = dir.join(to);
            true
        }
        "ls" | "dir" | "get-childitem" => rest.split_whitespace().all(|arg| {
            let flag = arg.strip_prefix('-').is_some_and(|a| a.chars().all(|c| c.is_ascii_alphanumeric()));
            flag || plain(arg) && !arg.contains([':', '"', '\'']) && !arg.starts_with(['-', '/', '\\']) && inside(&dir.join(arg))
        }),
        _ => false,
    }
}

/// Is each command of the line allowed, by one of `rules` or because it only looks?
fn chain_allowed(rules: &[String], line: &str, cwd: &Path) -> bool {
    let Some(all) = commands(line) else { return false };
    let patterns: Vec<&str> = rules.iter().filter_map(|r| split_rule(r).1.filter(|_| split_rule(r).0 == "Bash")).collect();
    let mut dir = cwd.to_path_buf();
    // Words between other commands are fine; on their own they are a command like any other.
    let echoes = |c: &str| matches!(c.split_whitespace().next(), Some("echo" | "Write-Output"));
    all.iter().any(|(_, c)| !echoes(c))
        && all.iter().all(|(op, c)| only_looks(op, c, &mut dir, cwd) || !c.is_empty() && patterns.iter().any(|p| command_allowed(p, c)))
}

/// The paths a rule may be written against, for one target.
struct Target {
    /// Inside the workspace: relative to it.
    rel: Option<String>,
    abs: Vec<String>,
}

fn target(path: &Path, cwd: &Path) -> Target {
    let (real, root) = (asked_path(path, cwd), real_path(cwd));
    let rel = real.strip_prefix(&root).ok().map(slashes);
    let mut abs = vec![slashes(&real)];
    // Also as the workspace is written, when it is reached through a link.
    if let Some(r) = &rel {
        abs.push(slashes(&cwd.join(r)));
    }
    Target { rel, abs }
}

fn path_pattern(pattern: &str) -> String {
    let p = pattern.replace('\\', "/");
    p.strip_prefix("./").map(str::to_string).unwrap_or(p)
}

fn allow_hits(rule: &str, a: &Action) -> bool {
    let (name, pattern) = split_rule(rule);
    if name != a.tool {
        return false;
    }
    let Some(pattern) = pattern else { return true };
    match (a.tool, a.path) {
        ("Bash", _) => command_allowed(pattern, a.subject),
        (_, Some(path)) => {
            let (p, t) = (path_pattern(pattern), target(path, a.cwd));
            t.rel.iter().chain(&t.abs).any(|s| wildcard(&p, s, FOLD_CASE, |_| true))
        }
        _ => wildcard(pattern, a.subject, false, |_| true),
    }
}

/// Does an allow rule name a path outside the workspace? A bare `Edit` or a
/// relative pattern only speaks about the workspace itself.
fn allow_hits_outside(rule: &str, a: &Action) -> bool {
    split_rule(rule).1.is_some() && allow_hits(rule, a)
}

/// Deny rules match in every way the target can be written, and each command of
/// a chain on its own.
fn deny_hits(rule: &str, a: &Action) -> bool {
    let (name, pattern) = split_rule(rule);
    if name != a.tool {
        return false;
    }
    let Some(pattern) = pattern else { return true };
    let any = |p: &str, s: &str| wildcard(p, s, FOLD_CASE, |_| true);
    match (a.tool, a.path) {
        ("Bash", _) => any(pattern, a.subject) || a.subject.split(is_shell_control).any(|part| any(pattern, part.trim())),
        (_, Some(path)) => {
            let (p, t) = (path_pattern(pattern), target(path, a.cwd));
            let written = path_pattern(a.subject);
            let hit = t.rel.iter().chain(&t.abs).chain([&written]).any(|s| any(&p, s));
            hit
        }
        _ => any(pattern, a.subject),
    }
}

// ---------------------------------------------------------------- workspace

/// Where `p` really points: `..` removed, links followed, and the part that
/// doesn't exist yet kept as written.
pub fn real_path(p: &Path) -> PathBuf {
    #[cfg(test)]
    tests::LOOKED.with_borrow_mut(|l| l.push(p.to_path_buf()));
    fn walk(p: &Path, depth: u8) -> PathBuf {
        // On Windows this is what the OS does with the path before opening it.
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let mut real = PathBuf::new();
        for c in abs.components() {
            match c {
                Component::ParentDir => {
                    real.pop();
                }
                Component::CurDir => {}
                Component::Prefix(_) | Component::RootDir => real.push(c),
                Component::Normal(_) => {
                    let parent = real.clone();
                    real.push(c);
                    if let Ok(r) = std::fs::canonicalize(&real) {
                        real = r;
                    } else if let (Ok(to), true) = (std::fs::read_link(&real), depth > 0) {
                        // A dangling link: writing to it creates its target.
                        real = walk(&parent.join(to), depth - 1);
                    }
                }
            }
        }
        std::fs::canonicalize(&real).unwrap_or(real)
    }
    walk(p, 8)
}

/// The server and the share of a path like `\\server\share\file`; None for one on a disk.
fn share(p: &Path) -> Option<String> {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let Some(Component::Prefix(at)) = abs.components().next() else { return None };
    match at.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(Path::new(server).join(share).to_string_lossy().to_lowercase()),
        // `\\.\UNC\server\share` and `\\?\GLOBALROOT\Device\Mup\server\share` lead there as well.
        _ => Some(abs.to_string_lossy().to_lowercase()).filter(|s| [r"\unc\", r"\mup\", "redirector"].iter().any(|n| s.contains(n))),
    }
}

pub fn on_network(p: &Path) -> bool {
    share(p).is_some()
}

/// Is `p` on another computer, and not where the user's workspace or their own data is? Only to
/// look whether there is such a file, Windows signs in there, and the name can come from a page
/// that the assistant has read. So that has to wait until the user said yes. It can also take
/// half a minute.
pub fn is_far(p: &Path, cwd: &Path) -> bool {
    let of = |own: &Path| share(own).or_else(|| share(&real_path(own)));
    share(p).is_some_and(|at| ![of(cwd), of(&crate::config::home_dir())].contains(&Some(at)))
}

/// `real_path`, for as long as the user wasn't asked: what is far only has the name that was given.
pub fn asked_path(p: &Path, cwd: &Path) -> PathBuf {
    if is_far(p, cwd) { named(p) } else { real_path(p) }
}

/// Where a folder is that the user chose to work in: it was written down by its real path then.
/// To look again takes 20 seconds when it is on a computer that is switched off, so there the
/// name has to do. Not for what is allowed: see `guarded`.
pub fn folder_path(p: &Path) -> PathBuf {
    if on_network(p) { named(p) } else { real_path(p) }
}

/// A path as `real_path` writes it, without a look at what is there.
fn named(p: &Path) -> PathBuf {
    let mut named = PathBuf::new();
    for c in std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).components() {
        match c {
            Component::ParentDir => drop(named.pop()),
            Component::CurDir => {}
            _ => named.push(c),
        }
    }
    match named.to_string_lossy().strip_prefix(r"\\").filter(|rest| !rest.starts_with(['?', '.'])) {
        Some(rest) => format!(r"\\?\UNC\{rest}").into(),
        None => named,
    }
}

/// Why a path needs approval of its own, if it does.
#[derive(Debug, PartialEq, Eq)]
enum Guarded {
    /// Not in the workspace, or in Noesys's own data folder (keys, MCP servers).
    Outside(PathBuf),
    /// The project's Noesys settings, which hold the permission rules.
    Settings,
}

fn guarded(path: &Path, cwd: &Path, edit: bool) -> Option<Guarded> {
    let (real, root) = (asked_path(path, cwd), real_path(cwd));
    let home = real_path(&crate::config::home_dir());
    let inside = real.starts_with(&root) && (!real.starts_with(&home) || root.starts_with(&home));
    if !inside {
        // Skills the user turned on may be read: their instructions point at files next to them.
        if !edit && crate::skills::list(cwd).iter().any(|s| s.enabled && real.starts_with(real_path(&s.dir))) {
            return None;
        }
        return Some(Guarded::Outside(real));
    }
    let is = |p: Option<&Path>, names: &[&str]| p.and_then(|p| p.file_name()).and_then(|n| n.to_str()).is_some_and(|n| names.iter().any(|x| n.eq_ignore_ascii_case(x)));
    if edit && is(Some(&real), &["config.toml"]) && is(real.parent(), &[".noesys", ".lumen", ".orion"]) {
        return Some(Guarded::Settings);
    }
    None
}

/// The folder an "always" outside the workspace covers.
fn grant_folder(tool: &str, real: &Path) -> PathBuf {
    if matches!(tool, "Glob" | "Grep" | "LS") {
        real.to_path_buf()
    } else {
        real.parent().unwrap_or(real).to_path_buf()
    }
}

// ---------------------------------------------------------------- the gate

pub fn parse_mode(s: &str) -> Option<PermissionMode> {
    match s {
        "plan" => Some(PermissionMode::Plan),
        "ask" => Some(PermissionMode::Ask),
        "accept-edits" => Some(PermissionMode::AcceptEdits),
        "bypass" => Some(PermissionMode::Bypass),
        _ => None,
    }
}

pub fn mode_name(m: &PermissionMode) -> &'static str {
    match m {
        PermissionMode::Plan => "plan",
        PermissionMode::Ask => "ask",
        PermissionMode::AcceptEdits => "accept-edits",
        PermissionMode::Bypass => "bypass",
    }
}

/// Takes a web request off the pending list and tells every open page it is
/// over, also when the turn is stopped and the wait is simply dropped.
struct PendingRequest<'a> {
    id: String,
    pending: &'a PendingMap,
    sink: &'a Sink,
    allowed: bool,
}

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        (self.sink)(AgentEvent::PermissionResolved { id: self.id.clone(), allowed: self.allowed });
    }
}

impl Permissions {
    pub fn new(cfg: &PermissionsConfig, approver: Approver) -> Self {
        Permissions {
            mode: Mutex::new(cfg.mode.clone()),
            allow: cfg.allow.clone(),
            deny: cfg.deny.clone(),
            grants: Arc::new(Mutex::new(Vec::new())),
            approver,
        }
    }

    /// The same chat after the config file changed: new rules, same mode and grants.
    pub fn with_rules(&self, cfg: &PermissionsConfig, approver: Approver) -> Self {
        let mut p = Permissions::new(cfg, approver);
        p.mode = Mutex::new(self.mode.lock().unwrap().clone());
        p.grants = self.grants.clone();
        p
    }

    pub fn set_mode(&self, m: PermissionMode) {
        *self.mode.lock().unwrap() = m;
    }

    /// Does the user want to see a plan before anything is changed?
    pub fn planning(&self) -> bool {
        *self.mode.lock().unwrap() == PermissionMode::Plan
    }

    fn granted(&self, tool: &str, guard: &Option<Guarded>) -> bool {
        let grants = self.grants.lock().unwrap();
        match guard {
            None => grants.contains(&Grant::Tool(tool.to_string())),
            Some(Guarded::Outside(real)) => {
                let want = grant_folder(tool, real);
                grants.iter().any(|g| match g {
                    Grant::Folder { tool: t, dir } if t == tool => {
                        if matches!(tool, "Glob" | "Grep" | "LS") { want.starts_with(dir) } else { want == *dir }
                    }
                    _ => false,
                })
            }
            Some(Guarded::Settings) => false,
        }
    }

    fn apply(&self, tool: &str, guard: &Option<Guarded>, answer: Answer) -> Decision {
        match answer {
            Answer::Allow => Decision::Allow,
            Answer::Always => {
                let grant = match guard {
                    None => Some(Grant::Tool(tool.to_string())),
                    Some(Guarded::Outside(real)) => Some(Grant::Folder { tool: tool.to_string(), dir: grant_folder(tool, real) }),
                    Some(Guarded::Settings) => None, // asked every time
                };
                let mut list = self.grants.lock().unwrap();
                if let Some(g) = grant.filter(|g| !list.contains(g)) {
                    list.push(g);
                }
                Decision::Allow
            }
            Answer::Deny(None) => Decision::Deny("The user denied this action.".into()),
            Answer::Deny(Some(why)) | Answer::Said(why) => Decision::Deny(format!("The user denied this action and said: {why}")),
        }
    }

    /// Is there somebody who can answer a question?
    pub fn can_ask(&self) -> bool {
        !matches!(self.approver, Approver::Deny)
    }

    /// Put a question of the model to the user. None: they skipped it, or stopped the reply.
    /// It waits as long as it takes.
    pub async fn ask(&self, q: &Question, sink: &Sink, cancel: &AtomicBool) -> Option<String> {
        match &self.approver {
            Approver::Deny => None,
            Approver::Terminal => {
                println!("\n{}{}{}", ui::BOLD, q.question, ui::RESET);
                for (k, o) in q.options.iter().enumerate() {
                    let more = if o.description.is_empty() { String::new() } else { format!("  {}{}{}", ui::DIM, o.description, ui::RESET) };
                    println!("  {}. {}{more}", k + 1, o.label);
                }
                let how = if q.options.is_empty() { "your answer" } else if q.multiple { "numbers, or your own answer" } else { "a number, or your own answer" };
                let said = ui::read_line(format!("  {}{how}; Enter skips{} > ", ui::DIM, ui::RESET)).await?;
                q.chosen(&said)
            }
            Approver::Web(pending) => {
                let id = crate::providers::new_id("ask");
                let (tx, mut rx) = oneshot::channel::<Answer>();
                pending.lock().unwrap().insert(id.clone(), tx);
                let mut request = PendingRequest { id: id.clone(), pending, sink, allowed: false };
                sink(AgentEvent::Question { id, question: q.clone() });
                loop {
                    tokio::select! {
                        r = &mut rx => return match r {
                            Ok(Answer::Said(s)) => { request.allowed = true; Some(s) }
                            _ => None,
                        },
                        _ = tokio::time::sleep(Duration::from_millis(300)) => {
                            if cancel.load(Ordering::Relaxed) {
                                return None;
                            }
                        }
                    }
                }
            }
        }
    }

    pub async fn check(&self, a: &Action<'_>, sink: &Sink, cancel: &AtomicBool) -> Decision {
        let denied = |a: &Action<'_>| self.deny.iter().any(|r| deny_hits(r, a)).then(|| Decision::Deny(format!("{} is denied by a permissions.deny rule", a.tool)));
        if let Some(no) = aside(|| denied(a)) {
            return no;
        }
        let said = self.judge(a, sink, cancel).await;
        // Only now may another computer be asked where the path really leads.
        match a.path.filter(|p| matches!(said, Decision::Allow) && !self.deny.is_empty() && is_far(p, a.cwd)) {
            Some(path) => aside(|| denied(&Action { path: Some(&real_path(path)), ..*a })).unwrap_or(said),
            None => said,
        }
    }

    async fn judge(&self, a: &Action<'_>, sink: &Sink, cancel: &AtomicBool) -> Decision {
        let tool = a.tool;
        let class = class_of(tool);
        let mode = self.mode.lock().unwrap().clone();
        if mode == PermissionMode::Plan && !Access::Read.allows(tool) {
            return Decision::Deny(ONLY_A_PLAN.into());
        }
        if mode == PermissionMode::Bypass {
            return Decision::Allow;
        }
        let guard = a.path.filter(|_| is_path_tool(tool)).and_then(|p| aside(|| guarded(p, a.cwd, class == Class::Edit)));
        if guard.is_none() && (class == Class::ReadOnly || (mode == PermissionMode::AcceptEdits && class == Class::Edit)) {
            return Decision::Allow;
        }
        let by_rule = match &guard {
            None => self.allow.iter().any(|r| allow_hits(r, a)) || tool == "Bash" && chain_allowed(&self.allow, a.subject, a.cwd),
            Some(Guarded::Outside(_)) => self.allow.iter().any(|r| allow_hits_outside(r, a)),
            Some(Guarded::Settings) => false,
        };
        let whole = a.site.map_or_else(|| tool.to_string(), |site| format!("{tool} on {site}"));
        // Who may use a site may open it.
        let more = a.site.filter(|_| tool == "BrowserOpen").map(|site| format!("BrowserAct on {site}"));
        if by_rule || self.granted(&whole, &guard) || more.is_some_and(|m| self.granted(&m, &guard)) {
            return Decision::Allow;
        }
        let note = match &guard {
            None => None,
            Some(Guarded::Outside(real)) => Some(format!("Outside the workspace: {}", plain_path(real).display())),
            Some(Guarded::Settings) => Some("This file holds Noesys's permission settings for the project.".to_string()),
        };
        let note = match (note, a.note) {
            (Some(n), Some(more)) => Some(format!("{n}\n{more}")),
            (n, more) => n.or(more.map(str::to_string)),
        };
        let scope = match &guard {
            None => Some(whole.clone()),
            Some(Guarded::Outside(real)) => Some(format!("{tool} in {}", plain_path(&grant_folder(tool, real)).display())),
            Some(Guarded::Settings) => None,
        };
        match &self.approver {
            Approver::Deny => Decision::Deny(format!(
                "{tool} needs approval but noesys is running non-interactively{}; \
                 allow it with --permission-mode or a permissions.allow rule",
                note.map(|n| format!(" ({n})")).unwrap_or_default()
            )),
            Approver::Terminal => {
                println!("\n{}{}Permission needed{} {}", ui::BOLD, ui::YELLOW, ui::RESET, a.summary);
                if let Some(n) = &note {
                    println!("  {}{n}{}", ui::YELLOW, ui::RESET);
                }
                if a.detail != a.subject || a.detail.lines().nth(1).is_some() || a.detail.chars().count() > 120 {
                    println!("{}", ui::indent(a.detail, "  | ", "  | "));
                }
                let always = scope.as_ref().map(|s| format!("  [a]lways allow {s} this session")).unwrap_or_default();
                let answer = loop {
                    match ui::read_line(format!("  {}[y]es{always}  [n]o (or type feedback){} > ", ui::DIM, ui::RESET)).await {
                        None => break Answer::Deny(None), // end of input
                        // A stray Enter decides nothing.
                        Some(s) if s.trim().is_empty() && !cancel.load(Ordering::Relaxed) => continue,
                        Some(s) => break Answer::parse(&s, None),
                    }
                };
                self.apply(&whole, &guard, answer)
            }
            Approver::Web(pending) => {
                let id = crate::providers::new_id("perm");
                let (tx, mut rx) = oneshot::channel::<Answer>();
                pending.lock().unwrap().insert(id.clone(), tx);
                let mut request = PendingRequest { id: id.clone(), pending, sink, allowed: false };
                sink(AgentEvent::Permission {
                    id,
                    tool: tool.to_string(),
                    summary: a.summary.to_string(),
                    detail: a.detail.to_string(),
                    note,
                    scope,
                });
                let deadline = Instant::now() + WEB_APPROVAL_TIMEOUT;
                let answer = loop {
                    tokio::select! {
                        r = &mut rx => break r.unwrap_or(Answer::Deny(None)),
                        _ = tokio::time::sleep(Duration::from_millis(300)) => {
                            if cancel.load(Ordering::Relaxed) || Instant::now() > deadline {
                                break Answer::Deny(None);
                            }
                        }
                    }
                };
                let decision = self.apply(&whole, &guard, answer);
                request.allowed = matches!(decision, Decision::Allow);
                decision
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Where `real_path` has looked.
        pub(super) static LOOKED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// What was looked for on other computers since the last time.
    #[cfg(windows)]
    fn looked_far() -> Vec<PathBuf> {
        LOOKED.take().into_iter().filter(|p| on_network(p)).collect()
    }

    fn act<'a>(tool: &'a str, subject: &'a str, path: Option<&'a Path>, cwd: &'a Path) -> Action<'a> {
        Action { tool, subject, summary: subject, detail: subject, path, cwd, site: None, note: None }
    }

    fn bash(rule: &str, cmd: &str) -> bool {
        allow_hits(rule, &act("Bash", cmd, None, Path::new(".")))
    }

    fn file(hit: fn(&str, &Action) -> bool, rule: &str, tool: &str, p: &str, cwd: &Path) -> bool {
        let abs = cwd.join(p);
        hit(rule, &act(tool, p, Some(&abs), cwd))
    }

    /// A fresh folder with `ws/src` and `other` in it.
    fn dirs(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("noesys-perm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("ws").join("src")).unwrap();
        std::fs::create_dir_all(base.join("other")).unwrap();
        (base.join("ws"), base.join("other"))
    }

    fn decide(p: &Permissions, tool: &str, subject: &str, cwd: &Path) -> bool {
        let sink: Sink = Arc::new(|_| {});
        let path = cwd.join(subject);
        let a = act(tool, subject, is_path_tool(tool).then_some(path.as_path()), cwd);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        matches!(rt.block_on(p.check(&a, &sink, &AtomicBool::new(false))), Decision::Allow)
    }

    fn perms(mode: PermissionMode, allow: &[&str], deny: &[&str]) -> Permissions {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Permissions::new(&PermissionsConfig { mode, allow: v(allow), deny: v(deny) }, Approver::Deny)
    }

    #[test]
    fn wildcard_works() {
        let w = |p, t| wildcard(p, t, false, |_| true);
        assert!(w("git status*", "git status --short"));
        assert!(w("*", "anything"));
        assert!(w("", ""));
        assert!(!w("git log*", "git push"));
        assert!(w("a*b*c", "a1b2b3c"));
        // A literal star in the text is ordinary text.
        assert!(w("rm *", "rm *.txt"));
        assert!(w("*x", "*yx"));
    }

    #[test]
    fn allow_rules_do_not_cover_command_chains() {
        assert!(bash("Bash(git diff*)", "git diff HEAD~1 -- src/a.rs"));
        assert!(bash("Bash(git diff*)", "git diff"));
        for cmd in [
            "git diff; Remove-Item -Recurse .",
            "git diff && rm -rf .",
            "git diff | Out-File x",
            "git diff > x",
            "git diff\nrm x",
            "git diff $(rm x)",
            "git diff `rm x`",
            "git difftool -y -x evil",
            "git diff --output=src/main.rs",
            "git diff --o\"ut\"put=src/main.rs",
        ] {
            assert!(!bash("Bash(git diff*)", cmd), "{cmd}");
        }
        #[cfg(not(windows))]
        for cmd in [r"git diff --o\utput=a.rs", r#"git diff --o$x"utput"=a.rs"#, r"git diff $'--\x6futput=a.rs'"] {
            assert!(!bash("Bash(git diff*)", cmd), "{cmd}");
        }
        // A chain the rule spells out is what the user meant.
        assert!(bash("Bash(cd web && npm test*)", "cd web && npm test -- --ci"));
        assert!(bash("Bash(npm run test*)", "npm run test:unit"));
        assert!(bash("Bash", "anything; at all"));
        assert!(!bash("Edit", "x"));
    }

    #[test]
    fn web_searches_ask_unless_a_rule_allows_the_query() {
        let here = Path::new(".");
        assert!(!decide(&perms(PermissionMode::AcceptEdits, &[], &[]), "WebSearch", "rust axum", here));
        assert!(decide(&perms(PermissionMode::Ask, &["WebSearch"], &[]), "WebSearch", "rust axum", here));
        let some = perms(PermissionMode::Ask, &["WebSearch(rust *)"], &["WebSearch(*password*)"]);
        assert!(decide(&some, "WebSearch", "rust axum", here));
        assert!(!decide(&some, "WebSearch", "go gin", here));
        assert!(!decide(&some, "WebSearch", "rust Password", here) || !FOLD_CASE);
    }

    #[test]
    fn in_the_browser_always_means_one_site() {
        let p = perms(PermissionMode::Ask, &["BrowserOpen(http://localhost*)"], &[]);
        let sink: Sink = Arc::new(|_| {});
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let may = |tool: &str, url: &str| {
            let site = crate::browser::address::site(url);
            let a = Action { site: site.as_deref(), ..act(tool, url, None, Path::new(".")) };
            matches!(rt.block_on(p.check(&a, &sink, &AtomicBool::new(false))), Decision::Allow)
        };
        assert!(may("BrowserOpen", "http://localhost:3000/") && !may("BrowserOpen", "https://example.com/"));
        assert!(may("BrowserRead", "https://example.com/"), "its own tab, which was opened with approval");
        p.apply("BrowserAct on example.com", &None, Answer::Always);
        assert!(may("BrowserAct", "https://www.example.com/a") && may("BrowserOpen", "https://example.com/b"));
        assert!(!may("BrowserAct", "https://example.com:8443/") && !may("BrowserAct", "https://evil.example/") && !may("BrowserTab", "https://example.com/"));
        p.apply("BrowserOpen on docs.rs", &None, Answer::Always);
        assert!(may("BrowserOpen", "https://docs.rs/tokio") && !may("BrowserAct", "https://docs.rs/tokio"));
    }

    #[test]
    fn a_chain_is_allowed_when_each_of_its_commands_is() {
        let (ws, other) = dirs("chain");
        let run = |cmd: &str| decide(&perms(PermissionMode::Ask, &["Bash(npm test*)", "Bash(git diff*)"], &["Bash(npm test -- --evil*)"]), "Bash", cmd, &ws);
        let here = ws.display();
        for cmd in [
            "npm test 2>&1",
            "npm test 2>&1 | tail -20",
            "npm test 2>$null; git diff",
            "npm test && git diff --stat",
            "npm test\ngit diff",
            "npm test -- \"a b\" && git diff",
            "cd src && npm test",
            &format!("cd \"{here}\"; npm test"),
            "npm test 2>&1 | Select-Object -Last 30",
            "npm test 2>&1 | grep -i \"not ok\"",
            "pwd && echo \"---\" && ls -la",
            "ls src",
        ] {
            assert!(run(cmd), "{cmd}");
        }
        for cmd in [
            "npm test; rm x",
            "npm test && rm x",
            "npm test & rm x",
            "npm test | sh",
            "npm test > x",
            "npm test 2> x",
            "npm test 2>&1 > x",
            "npm test $(rm x)",
            "npm test && git diff --output=x",
            // What looks like the end of a command isn't one.
            "git diff \"a; npm test\" --output=x",
            "git diff '\"' \"a; npm test\" --output=x",
            "git diff \u{201C}a; npm test\u{201D} --output=x",
            "npm test && npm test -- --evil",
            "npm test &&",
            "",
            "cd ../other && npm test",
            &format!("cd {} && npm test", other.display()),
            "cd src && ls ../../other",
            "ls ..",
            "ls /",
            "ls env:",
            "ls \\\\server\\share",
            "ls ~",
            "echo hi",
            "pwd; echo $env:KEY",
            "pwd; echo x > y",
            "npm test | grep a b.txt",
            "head secret.txt",
        ] {
            assert!(!run(cmd), "{cmd}");
        }
        // What asks still asks, and a plan stays one.
        assert!(!decide(&perms(PermissionMode::Plan, &[], &[]), "Bash", "pwd", &ws));
        assert!(!decide(&perms(PermissionMode::Ask, &[], &["Bash(ls*)"]), "Bash", "pwd; ls", &ws));
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[test]
    fn deny_rules_see_every_command_of_a_chain() {
        let hit = |rule, cmd| deny_hits(rule, &act("Bash", cmd, None, Path::new(".")));
        assert!(hit("Bash(rm *)", "rm *.txt"));
        assert!(hit("Bash(rm *)", "cd x; rm a"));
        assert!(hit("Bash(git push*)", "git add . && git push"));
        assert!(!hit("Bash(rm *)", "npm run format"));
    }

    #[test]
    fn path_rules_match_however_the_path_is_written() {
        let (ws, other) = dirs("rules");
        let abs = ws.join("src").join("lib.rs");
        let abs = abs.to_string_lossy();
        assert!(file(allow_hits, "Edit(src/*)", "Edit", &abs, &ws));
        assert!(file(allow_hits, &format!("Edit({}/*)", ws.join("src").display()), "Edit", "src/lib.rs", &ws));
        assert!(file(allow_hits, "Edit(./src/*)", "Edit", "src/lib.rs", &ws));
        assert!(!file(allow_hits, "Edit(src/*)", "Edit", "src/../../other/x", &ws));
        assert!(!file(allow_hits, "Edit(src/*)", "Edit", "src/../x", &ws));
        assert!(!file(allow_hits, "Edit(src/*)", "Edit", &other.join("src").join("x").to_string_lossy(), &ws));
        assert!(!file(allow_hits, "Edit(src/*)", "Write", "src/lib.rs", &ws));
        assert!(file(deny_hits, "Read(secrets/*)", "Read", "src/../secrets/key", &ws));
        if cfg!(windows) {
            assert!(file(allow_hits, "Edit(src\\*)", "Edit", "src\\lib.rs", &ws));
            assert!(file(deny_hits, "Read(secrets/*)", "Read", "Secrets\\key", &ws));
        }
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[test]
    fn files_outside_the_workspace_need_approval() {
        let (ws, other) = dirs("scope");
        let out = other.join("x.txt");
        let out = out.to_string_lossy();
        let ask = perms(PermissionMode::Ask, &["Edit"], &[]);
        for p in ["src/a", "./a", "new/dir/a", "src/../a"] {
            assert!(decide(&ask, "Read", p, &ws), "{p}");
            assert!(decide(&ask, "Edit", p, &ws), "{p}");
            assert!(!decide(&ask, "Write", p, &ws), "{p}");
        }
        for p in ["../other/x", "src/../../other/x", &*out, ".."] {
            for tool in ["Read", "LS", "Grep", "Glob", "Edit"] {
                assert!(!decide(&ask, tool, p, &ws), "{tool} {p}");
            }
        }
        // A folder whose name merely starts like the workspace's is outside it.
        assert!(!decide(&ask, "Read", "../ws2/x", &ws));

        let edits = perms(PermissionMode::AcceptEdits, &[], &[]);
        assert!(decide(&edits, "Write", "src/a", &ws));
        assert!(!decide(&edits, "Write", &out, &ws));
        assert!(!decide(&edits, "Write", ".noesys/config.toml", &ws) && !decide(&edits, "Write", ".lumen/config.toml", &ws));
        assert!(!decide(&edits, "Bash", "echo hi", &ws));

        let rule = format!("Read({}/*)", other.display());
        let allowed = perms(PermissionMode::Ask, &[&rule], &[]);
        assert!(decide(&allowed, "Read", &out, &ws));
        assert!(!decide(&allowed, "Write", &out, &ws));

        let bypass = perms(PermissionMode::Bypass, &[], &["Read(../other/*)"]);
        assert!(decide(&bypass, "Write", &out, &ws));
        assert!(!decide(&bypass, "Read", "../other/x.txt", &ws));
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[test]
    fn links_out_of_the_workspace_are_outside() {
        let (ws, other) = dirs("links");
        let link = ws.join("link");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&other)
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&other, &link).is_ok();
        assert!(made, "could not create a link");
        let edits = perms(PermissionMode::AcceptEdits, &[], &[]);
        assert!(!decide(&edits, "Write", "link/x.txt", &ws));
        assert!(!decide(&edits, "Read", "link/x.txt", &ws));
        // Remove the link itself first, not what it points at.
        let _ = std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link));
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    /// "noesys.invalid" is a name that no computer can have.
    #[cfg(windows)]
    #[test]
    fn another_computer_is_not_asked_before_the_user() {
        let (ws, _) = dirs("far");
        let real = PathBuf::from(r"\\?\UNC\noesys.invalid\docs\a\x.txt");
        looked_far();
        for path in [r"\\noesys.invalid\docs\a\x.txt", "//noesys.invalid/docs/b/../a/./x.txt", r"\\?\UNC\noesys.invalid\docs\b\..\a\x.txt", "//?/UNC/noesys.invalid/docs/a/x.txt"] {
            assert_eq!(guarded(Path::new(path), &ws, false), Some(Guarded::Outside(real.clone())), "{path}");
        }
        for path in [r"\\.\UNC\noesys.invalid\docs\x.txt", r"\\?\GLOBALROOT\Device\Mup\noesys.invalid\docs\x.txt"] {
            assert_eq!(guarded(Path::new(path), &ws, true), Some(Guarded::Outside(path.into())), "{path}");
        }
        let ask = perms(PermissionMode::Ask, &["Bash(npm test*)", "Read(//noesys.invalid/docs/*)"], &[]);
        assert!(!decide(&ask, "Bash", "cd //noesys.invalid/docs && npm test", &ws));
        assert!(!decide(&ask, "Write", r"\\noesys.invalid\docs\x.txt", &ws));
        assert!(!decide(&ask, "Read", r"\\noesys.invalid\other\x.txt", &ws));
        assert!(decide(&ask, "Read", r"\\noesys.invalid\docs\x.txt", &ws));
        let bypass = perms(PermissionMode::Bypass, &[], &["Read(//noesys.invalid/docs/*)"]);
        assert!(!decide(&bypass, "Read", r"\\NOESYS.invalid\docs\a\..\x.txt", &ws));
        assert!(matches!(ask.apply("LS", &Some(Guarded::Outside(r"\\?\UNC\noesys.invalid\docs\a".into())), Answer::Always), Decision::Allow));
        assert!(decide(&ask, "LS", r"\\noesys.invalid\docs\a\b", &ws));
        assert!(!decide(&ask, "LS", r"\\noesys.invalid\docs\a\..\b", &ws));
        assert_eq!(looked_far(), Vec::<PathBuf>::new());
        // The server with the workspace is known already.
        let own = Path::new(r"\\nas\work\app");
        for (path, far) in [(r"\\nas\work\app\x", false), (r"\\NAS\Work\other", false), (r"\\?\UNC\nas\work\x", false), (r"\\nas\home\x", true), (r"\\other\work\x", true), (r"C:\x", false), (r"\\?\C:\x", false), (r"\\.\C:\x", false)] {
            assert_eq!(is_far(Path::new(path), own), far, "{path}");
        }
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_on_another_computer_goes_by_its_name() {
        looked_far();
        for path in [r"\\noesys.invalid\Docs\App", "//noesys.invalid/Docs/x/../App/", r"\\?\UNC\noesys.invalid\Docs\App"] {
            assert_eq!(folder_path(Path::new(path)), Path::new(r"\\?\UNC\noesys.invalid\Docs\App"), "{path}");
        }
        assert_eq!(looked_far(), Vec::<PathBuf>::new());
        let (ws, _) = dirs("near");
        assert_eq!(folder_path(&ws.join("src").join("..")), real_path(&ws));
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[test]
    fn only_an_explicit_yes_allows() {
        assert_eq!(Answer::parse("y", None), Answer::Allow);
        assert_eq!(Answer::parse(" Always ", None), Answer::Always);
        assert_eq!(Answer::parse("", None), Answer::Deny(None));
        assert_eq!(Answer::parse("n", Some("yes")), Answer::Deny(Some("yes".into())));
        assert_eq!(Answer::parse("use rg", None), Answer::Deny(Some("use rg".into())));
    }

    #[test]
    fn always_is_limited_to_what_was_asked() {
        let (ws, other) = dirs("always");
        let p = perms(PermissionMode::Ask, &[], &[]);
        let outside = Some(Guarded::Outside(real_path(&other.join("x.txt"))));
        assert!(matches!(p.apply("Write", &None, Answer::Always), Decision::Allow));
        assert!(decide(&p, "Write", "src/a", &ws));
        assert!(!decide(&p, "Edit", "src/a", &ws));
        assert!(!decide(&p, "Write", "../other/x.txt", &ws));
        assert!(!decide(&p, "Write", ".noesys/config.toml", &ws));
        assert!(matches!(p.apply("Write", &outside, Answer::Always), Decision::Allow));
        assert!(decide(&p, "Write", "../other/y.txt", &ws));
        assert!(!decide(&p, "Write", "../other/deep/y.txt", &ws));
        let _ = std::fs::remove_dir_all(ws.parent().unwrap());
    }

    #[test]
    fn questions_are_read_and_answered() {
        use serde_json::json;
        let q = Question::read(&json!({"question": " Which? ", "options": ["Red", {"label": "Blue", "description": "calm"}, "Red", ""]})).unwrap();
        assert_eq!(q.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Red", "Blue"]);
        for (typed, said) in [("2", Some("Blue")), ("", None), ("9", Some("9")), ("1 2", Some("1 2")), ("green", Some("green"))] {
            assert_eq!(q.chosen(typed).as_deref(), said, "{typed}");
        }
        assert_eq!(Question { multiple: true, ..q }.chosen("1, 2").as_deref(), Some("Red, Blue"));
        assert!(Question::read(&json!({"options": ["a"]})).is_err());
        assert_eq!(Answer::parse("said", Some(" Blue ")), Answer::Said("Blue".into()));
        assert_eq!(Answer::parse("said", None), Answer::Deny(None));
    }

    #[tokio::test]
    async fn a_dropped_web_request_is_withdrawn() {
        let pending: PendingMap = Default::default();
        let p = Permissions::new(&PermissionsConfig::default(), Approver::Web(pending.clone()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink: Sink = Arc::new(move |e| seen.lock().unwrap().push(e));
        let cancel = AtomicBool::new(false);
        let a = act("Bash", "echo hi", None, Path::new("."));
        let r = tokio::time::timeout(Duration::from_millis(50), p.check(&a, &sink, &cancel)).await;
        assert!(r.is_err());
        assert!(pending.lock().unwrap().is_empty());
        assert!(matches!(events.lock().unwrap().last(), Some(AgentEvent::PermissionResolved { allowed: false, .. })));
    }
}
