//! Interactive REPL with slash commands.

use crate::agent::Agent;
use crate::config::PermissionMode;
use crate::permissions::{Approver, Permissions};
use crate::session::{self, Session};
use crate::team;
use crate::tools;
use crate::ui;
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub static BUSY: AtomicBool = AtomicBool::new(false);

const HELP: &str = "Commands:
  /help                 this help
  /model [spec]         show or switch model (provider/model or alias)
  /agent [name]         list the agents, or let one of them answer (`main`: none of them)
  /models               list providers, aliases and live models
  /clear                start a new conversation
  /compact [focus]      summarise the conversation to free context
  /cost                 token usage this session
  /todos                show the task list
  /background [stop <n>] list the commands running in the background, or stop one
  /permissions [mode]   show or set: ask | accept-edits | bypass
  /init                 have the agent write a NOESYS.md for this project
  /sessions             list saved sessions (resume with: noesys --resume <id>)
  /skills               list skills; run one with /<name> [arguments]
  /memory [forget <id>] list what Noesys remembers about you, or delete one
  /remember <text>      save a memory
  /mcp [reload]         MCP servers and their tools (~/.noesys/mcp.json); reload re-reads the file
  /exit                 quit
Input: end a line with \\ to continue on the next line. Ctrl+C interrupts a running turn.";

/// Ctrl+C: interrupt the running turn, or exit when idle.
pub fn install_ctrl_c(cancel: Arc<AtomicBool>) {
    tokio::spawn(async move {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                return;
            }
            if BUSY.load(Ordering::Relaxed) {
                cancel.store(true, Ordering::Relaxed);
                eprintln!("\n{}[interrupting…]{}", ui::YELLOW, ui::RESET);
            } else {
                println!();
                tools::kill_all(); // background commands
                std::process::exit(0);
            }
        }
    });
}

async fn read_input() -> Option<String> {
    let mut buf = String::new();
    let mut prompt = format!("\n{}{}>{} ", ui::BOLD, ui::MAGENTA, ui::RESET);
    loop {
        let line = ui::read_line(prompt.clone()).await?;
        if let Some(stripped) = line.strip_suffix('\\') {
            buf.push_str(stripped);
            buf.push('\n');
            prompt = format!("{}…{} ", ui::DIM, ui::RESET);
        } else {
            buf.push_str(&line);
            return Some(buf);
        }
    }
}

/// A new conversation has read no files and allowed nothing with "always".
/// The permission mode stays as set, and background commands go on.
fn new_chat(old: &tools::ToolCtx) -> Arc<tools::ToolCtx> {
    let perms = Permissions::new(&old.config.permissions, Approver::Terminal);
    perms.set_mode(old.perms.mode.lock().unwrap().clone());
    Arc::new(tools::ToolCtx {
        cwd: old.cwd.clone(),
        config: old.config.clone(),
        router: std::sync::RwLock::new(old.router()).into(),
        perms: Arc::new(perms),
        cancel: old.cancel.clone(),
        read_files: Default::default(),
        todos: Default::default(),
        changes: Default::default(),
        planned: Default::default(),
        asker: Default::default(),
        background: old.background.clone(),
        room: Default::default(),
    })
}

pub fn session(agent: &Agent, id: &str) -> Session {
    Session {
        id: id.to_string(),
        cwd: agent.ctx.cwd.display().to_string(),
        model: agent.model.clone(),
        updated: chrono::Local::now().to_rfc3339(),
        usage: agent.usage,
        messages: agent.messages.clone(),
    }
}

fn save(agent: &Agent, id: &str) {
    if let Err(e) = session(agent, id).save() {
        eprintln!("{}could not save session: {e}{}", ui::YELLOW, ui::RESET);
    }
}

/// Save the session at every step as well: the window can be closed in the middle of a reply.
pub fn save_while_working(agent: &mut Agent, id: &str) {
    let id = id.to_string();
    agent.keep = Some(Arc::new(move |agent| drop(session(agent, &id).save())));
}

/// The reply's final text, or None when the turn failed (the error is printed).
pub async fn run_turn_reporting(agent: &mut Agent, input: String) -> Option<String> {
    agent.ctx.cancel.store(false, Ordering::Relaxed);
    BUSY.store(true, Ordering::Relaxed);
    let r = agent.run_turn(input).await;
    BUSY.store(false, Ordering::Relaxed);
    match r {
        Ok(answer) => Some(answer),
        Err(e) => {
            agent.repair_after_interrupt();
            eprintln!("\n{}✗ {e:#}{}", ui::RED, ui::RESET);
            None
        }
    }
}

pub async fn print_models(agent: &Agent) {
    list_models(agent).await
}

async fn list_models(agent: &Agent) {
    let router = agent.ctx.router();
    println!("{}Aliases{}", ui::BOLD, ui::RESET);
    for (a, t) in &router.aliases {
        println!("  {a:<10} → {t}");
    }
    println!("{}Providers{}", ui::BOLD, ui::RESET);
    for (name, p) in &router.providers {
        let key = if p.cfg.resolve_key().is_some() { "key set" } else { "no key" };
        print!("  {name:<12} {:?} {} ({key})", p.cfg.kind, p.cfg.base_url);
        ui::flush();
        match tokio::time::timeout(std::time::Duration::from_secs(8), p.list_models()).await {
            Ok(Ok(models)) if !models.is_empty() => {
                let shown: Vec<_> = models.iter().take(12).cloned().collect();
                println!("\n    {}{}{}", ui::DIM, shown.join(", "), if models.len() > 12 { format!(" … +{}", models.len() - 12) } else { String::new() });
                print!("{}", ui::RESET);
            }
            Ok(Ok(_)) => println!(" {}(no models listed){}", ui::DIM, ui::RESET),
            Ok(Err(e)) => println!(" {}unreachable: {}{}", ui::DIM, e.to_string().chars().take(80).collect::<String>(), ui::RESET),
            Err(_) => println!(" {}timed out{}", ui::DIM, ui::RESET),
        }
    }
}

/// Everyone who can do some of the work, with the models each of them has.
fn list_agents(agent: &Agent) {
    let (cfg, router, chat) = (&agent.ctx.config, agent.ctx.router(), agent.models());
    let state = |m: &String| match router.canonical(m).map(|target| router.rests.of(&target)) {
        Ok(None) => m.clone(),
        Ok(Some(rest)) => format!("{m} ({})", rest.why.said()),
        Err(_) => format!("{m} (can't be used)"),
    };
    let line = |models: Vec<String>| models.iter().map(state).collect::<Vec<_>>().join(" → ");
    let answers = agent.role.as_ref().map(|r| r.name.as_str());
    let show = |name: &str, about: &str, models: String| {
        let mark = if name == answers.unwrap_or("main") { "*" } else { " " };
        println!("{mark} {}{name:<12}{} {about}\n    {}{models}{}", ui::BOLD, ui::RESET, ui::DIM, ui::RESET);
    };
    show("main", "Does any work with the chat's model.", line(team::in_line(cfg, None, &agent.model, &cfg.backup_models)));
    for m in team::all(cfg) {
        let models = if m.enabled { line(team::in_line(cfg, Some(&m), cfg.fast_model(), &chat)) } else { "off".into() };
        show(&m.name, &m.description, models);
    }
}

pub async fn repl(mut agent: Agent, mut session_id: String) -> Result<()> {
    println!(
        "{}{}noesys{} {} · model {}{}{} · {}\n{}Type /help for commands. Ctrl+C interrupts; Ctrl+C when idle exits.{}",
        ui::BOLD, ui::CYAN, ui::RESET, env!("CARGO_PKG_VERSION"),
        ui::BOLD, agent.model, ui::RESET,
        agent.ctx.cwd.display(), ui::DIM, ui::RESET
    );
    if !agent.messages.is_empty() {
        println!("{}(resumed session {session_id} with {} messages){}", ui::DIM, agent.messages.len(), ui::RESET);
    }
    save_while_working(&mut agent, &session_id);
    loop {
        let Some(input) = read_input().await else { break };
        let input = input.trim().to_string();
        if input.is_empty() {
            continue;
        }
        if let Some(cmd) = input.strip_prefix('/') {
            let (name, arg) = cmd.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
            match name {
                "exit" | "quit" | "q" => break,
                "help" | "?" => println!("{HELP}"),
                "clear" => {
                    agent.messages.clear();
                    agent.usage = Default::default(); // saved with the session, and a new one starts here
                    agent.last_prompt_tokens = 0;
                    agent.ctx = new_chat(&agent.ctx);
                    session_id = session::new_id();
                    save_while_working(&mut agent, &session_id);
                    println!("{}conversation cleared{}", ui::DIM, ui::RESET);
                }
                "model" => {
                    if arg.is_empty() {
                        println!("model: {}", agent.model);
                        match agent.ctx.router().route(&agent.model) {
                            Ok(chain) => println!("route: {}", chain.join(" → ")),
                            Err(e) => println!("{}{e}{}", ui::RED, ui::RESET),
                        }
                        if !agent.ctx.config.backup_models.is_empty() {
                            println!("backups: {}", agent.ctx.config.backup_models.join(" → "));
                        }
                    } else {
                        match agent.ctx.router().canonical(arg) {
                            Ok(c) => {
                                agent.set_model(arg.to_string());
                                println!("model → {arg} ({c})");
                            }
                            Err(e) => println!("{}{e}{}", ui::RED, ui::RESET),
                        }
                    }
                }
                "agent" | "agents" => match (arg, team::find(&agent.ctx.config, arg)) {
                    ("", _) => list_agents(&agent),
                    ("main", _) => {
                        agent.set_role(None);
                        println!("agent → none of them; {} answers", agent.model);
                    }
                    (_, Some(member)) => {
                        agent.set_role(Some(member));
                        println!("agent → {arg} ({})", agent.first_model());
                    }
                    (_, None) => println!("{}there is no agent `{arg}`, or it is turned off{}", ui::RED, ui::RESET),
                },
                "models" => list_models(&agent).await,
                "compact" => {
                    agent.ctx.cancel.store(false, Ordering::Relaxed);
                    BUSY.store(true, Ordering::Relaxed);
                    let r = agent.compact(if arg.is_empty() { None } else { Some(arg) }).await;
                    BUSY.store(false, Ordering::Relaxed);
                    match r {
                        Ok(()) => println!("{}compacted{}", ui::DIM, ui::RESET),
                        Err(e) => println!("{}compaction failed: {e:#}{}", ui::RED, ui::RESET),
                    }
                }
                "cost" | "usage" => {
                    let u = agent.usage;
                    println!(
                        "input {} tokens (cache read {}), output {} tokens; context ≈ {} / {}",
                        u.input_tokens, u.cache_read_tokens, u.output_tokens, agent.context_used(), agent.ctx.config.context_window_for(&agent.next_model())
                    );
                    println!("all of Noesys this month: about {} (Settings → Spending in the web UI)", crate::spending::money(crate::spending::spent_this_month()));
                }
                "todos" => {
                    let t = agent.ctx.todos.lock().unwrap().clone();
                    println!("{}", if t.is_empty() { "(no tasks)".into() } else { tools::render_todos(&t) });
                }
                "background" => {
                    let commands = &agent.ctx.background;
                    if let Some(n) = arg.strip_prefix("stop").map(str::trim) {
                        let stopped = match n.parse() {
                            Ok(n) => commands.stop(n).await,
                            Err(_) => false,
                        };
                        println!("{}", if stopped { "stopped" } else { "there is no such command running; /background lists them" });
                        continue;
                    }
                    let list = commands.list();
                    if list.is_empty() {
                        println!("no background commands");
                    }
                    for c in list {
                        let state = if c.running { format!("{}running{}", ui::GREEN, ui::RESET) } else { c.code.map_or("stopped".into(), |code| format!("exit code {code}")) };
                        println!("  {}{}{}  {state}  {}", ui::BOLD, c.id, ui::RESET, c.command.lines().next().unwrap_or(""));
                        let lines: Vec<&str> = c.output.trim_end().lines().collect();
                        let last = lines[lines.len().saturating_sub(5)..].join("\n");
                        if !last.is_empty() {
                            println!("{}{}{}", ui::DIM, ui::indent(&ui::preview(&last, 5), "     ", "     "), ui::RESET);
                        }
                    }
                }
                "permissions" => {
                    let mode = match arg {
                        "ask" => Some(PermissionMode::Ask),
                        "accept-edits" => Some(PermissionMode::AcceptEdits),
                        "bypass" => Some(PermissionMode::Bypass),
                        "" => None,
                        other => {
                            println!("unknown mode `{other}` (ask | accept-edits | bypass)");
                            continue;
                        }
                    };
                    if let Some(m) = mode {
                        agent.ctx.perms.set_mode(m);
                    }
                    println!("permission mode: {:?}", agent.ctx.perms.mode.lock().unwrap());
                }
                "sessions" => {
                    for (id, cwd, title) in Session::list().into_iter().take(20) {
                        println!("  {id}  {}{cwd}{}  {title}", ui::DIM, ui::RESET);
                    }
                }
                "init" => {
                    let prompt = "Analyse this repository and write a concise NOESYS.md at its root for future \
                        agent sessions: what the project is, how to build, test and run it, the layout of the \
                        important directories, and conventions to follow. If NOESYS.md, LUMEN.md, AGENTS.md or CLAUDE.md \
                        already exists, improve it instead of duplicating it.";
                    run_turn_reporting(&mut agent, prompt.into()).await;
                    save(&agent, &session_id);
                }
                "memory" => {
                    if let Some(id) = arg.strip_prefix("forget").map(str::trim).filter(|s| !s.is_empty()) {
                        match crate::memory::remove(id) {
                            Ok(i) => println!("forgot: {}", i.text),
                            Err(e) => println!("{}{e}{}", ui::RED, ui::RESET),
                        }
                        continue;
                    }
                    let s = crate::memory::load();
                    if !s.enabled {
                        println!("{}memory is turned off (Settings → Personalization in the web UI){}", ui::DIM, ui::RESET);
                    }
                    if s.items.is_empty() {
                        println!("no memories yet. Save one with /remember <text>");
                    }
                    for i in &s.items {
                        println!("  {}{}{}  {}", ui::DIM, i.id, ui::RESET, i.text);
                    }
                }
                "remember" => match crate::memory::add(arg, "user") {
                    Ok(i) => {
                        println!("{}remembered [{}]{}", ui::DIM, i.id, ui::RESET);
                        agent.set_model(agent.model.clone()); // rebuild the prompt with it
                    }
                    Err(e) => println!("{}{e}{}", ui::RED, ui::RESET),
                },
                "mcp" => {
                    if arg == "reload" {
                        crate::mcp::sync(&agent.ctx.config.env);
                    }
                    crate::mcp::wait_starting(std::time::Duration::from_secs(15)).await;
                    let servers = crate::mcp::status();
                    if servers.is_empty() {
                        println!("no MCP servers. Add them to {} (the mcpServers format of Claude Desktop), then /mcp reload", crate::mcp::config_path().display());
                    }
                    for s in &servers {
                        let st = s["status"].as_str().unwrap_or("");
                        let colour = match st { "ready" => ui::GREEN, "error" => ui::RED, _ => ui::DIM };
                        let tools = s["tools"].as_array().cloned().unwrap_or_default();
                        println!("  {}  {colour}{st}{}  {}", s["name"].as_str().unwrap_or(""), ui::RESET, if st == "ready" { format!("{} tools", tools.len()) } else { String::new() });
                        if let Some(e) = s["error"].as_str().filter(|e| !e.is_empty()) {
                            println!("     {}{e}{}", ui::RED, ui::RESET);
                        }
                        for t in &tools {
                            println!("     {}{}{}", ui::DIM, t["name"].as_str().unwrap_or(""), ui::RESET);
                        }
                    }
                }
                "skills" => {
                    let list = crate::skills::list(&agent.ctx.cwd);
                    if list.is_empty() {
                        println!("no skills yet. Add a folder with a SKILL.md to {}", crate::skills::user_dir().display());
                    }
                    for s in list {
                        let state = if !s.enabled { " (off)" } else if s.user_only { " (only you can run it)" } else { "" };
                        let d: String = s.description.chars().take(90).collect();
                        println!("  /{:<22} {}{d}{state}{}", s.name, ui::DIM, ui::RESET);
                    }
                }
                other if crate::skills::find(&agent.ctx.cwd, other).is_some() => {
                    println!("{}running skill /{other}{}", ui::DIM, ui::RESET);
                    run_turn_reporting(&mut agent, input.clone()).await;
                    save(&agent, &session_id);
                }
                other => println!("unknown command /{other} - try /help or /skills"),
            }
            continue;
        }
        run_turn_reporting(&mut agent, input).await;
        save(&agent, &session_id);
    }
    Ok(())
}
