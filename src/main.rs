//! noesys - a terminal coding agent with multi-provider model routing.

mod activity;
mod agent;
mod backup;
#[cfg_attr(not(windows), allow(dead_code))] // only the app for Windows has it
mod browser;
mod changes;
mod checkpoint;
mod climb;
mod diff;
mod documents;
mod folder_picker;
mod git;
mod config;
mod desktop;
mod images;
mod journal;
#[cfg(unix)]
mod login_shell;
mod mcp;
mod memory;
mod notes;
mod permissions;
mod planner;
mod proof;
mod providers;
mod repl;
mod rests;
mod router;
mod server;
mod session;
mod skills;
mod spending;
mod team;
mod terminal;
mod tools;
mod types;
mod ui;
mod webui;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use config::{Config, PermissionMode};
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Plan,
    Ask,
    AcceptEdits,
    Bypass,
}

#[derive(Parser)]
#[command(name = "noesys", version, about = "Terminal coding agent with multi-provider model routing")]
struct Cli {
    /// Run one prompt non-interactively and print the final answer ("-" reads stdin).
    #[arg(short = 'p', long = "print")]
    print: Option<String>,
    /// Model spec: provider/model or alias (overrides config).
    #[arg(short, long, global = true)]
    model: Option<String>,
    /// Working directory (default: current directory).
    #[arg(short = 'C', long, global = true)]
    cwd: Option<PathBuf>,
    /// Extra config file layered on top of the others.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Permission mode for edits / shell / network.
    #[arg(long, value_enum, global = true)]
    permission_mode: Option<ModeArg>,
    /// Continue the most recent session in this directory.
    #[arg(short = 'c', long = "continue")]
    continue_: bool,
    /// Resume a session by id.
    #[arg(short, long)]
    resume: Option<String>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a starter ~/.noesys/config.toml (if missing) and print its path.
    Init,
    /// Run the web UI (http://127.0.0.1:4141) and the OpenAI-compatible gateway (/v1).
    Serve {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        host: Option<String>,
    },
    /// Open Noesys as a desktop app: its own window on Windows, your browser elsewhere.
    App {
        /// Windows: add Noesys to the Start Menu and the desktop instead.
        #[arg(long)]
        install: bool,
    },
    /// List providers, aliases, fallbacks and live model lists.
    Models,
    /// List saved sessions.
    Sessions,
    /// Noesys starts this itself: the text of the PDF or Word file on stdin, as JSON.
    #[command(hide = true)]
    ExtractText,
}

fn main() {
    // Before the runtime starts its threads, see there.
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("app") {
        login_shell::use_environment();
    }
    start();
}

#[tokio::main]
async fn start() {
    ui::init();
    if let Err(e) = run().await {
        if std::env::args().nth(1).as_deref() == Some("app") {
            desktop::report_error(&format!("{e:#}"));
        }
        eprintln!("{}error:{} {e:#}", ui::RED, ui::RESET);
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Cmd::ExtractText) = cli.command {
        documents::run_child();
        return Ok(());
    }
    let cwd = match &cli.cwd {
        Some(p) => std::fs::canonicalize(p).with_context(|| format!("bad --cwd {}", p.display()))?,
        None => std::env::current_dir()?,
    };
    // Strip Windows' \\?\ prefix from canonicalize for nicer display.
    let cwd = config::plain_path(&cwd);
    if !cwd.is_dir() {
        anyhow::bail!("bad --cwd {}: not a folder", cwd.display());
    }

    if let Some(Cmd::Init) = cli.command {
        let path = config::init_config()?;
        println!("config: {}", path.display());
        let set = if cfg!(windows) { "$env:" } else { "export " };
        println!("Set an API key, e.g.  {set}ANTHROPIC_API_KEY=\"...\"  or OPENROUTER_API_KEY / OPENAI_API_KEY,");
        println!("or point a provider at a local llama.cpp / Ollama server. Then run `noesys`.");
        return Ok(());
    }
    if let Some(Cmd::App { install: true }) = cli.command {
        for l in desktop::install_shortcuts()? {
            println!("created {}", l.display());
        }
        return Ok(());
    }
    if let Some(Cmd::Sessions) = cli.command {
        for (id, dir, title) in session::Session::list() {
            println!("{id}  {dir}  {title}");
        }
        return Ok(());
    }

    let mut cfg = Config::load(&cwd, cli.config.as_deref())?;
    if let Some(m) = &cli.model {
        cfg.model = m.clone();
    }
    if let Some(m) = cli.permission_mode {
        cfg.permissions.mode = match m {
            ModeArg::Plan => PermissionMode::Plan,
            ModeArg::Ask => PermissionMode::Ask,
            ModeArg::AcceptEdits => PermissionMode::AcceptEdits,
            ModeArg::Bypass => PermissionMode::Bypass,
        };
    }
    if let Some(Cmd::Serve { port, host }) = &cli.command {
        if let Some(p) = port {
            cfg.serve.port = *p;
        }
        if let Some(h) = host {
            cfg.serve.host = h.clone();
        }
    }
    let router = Arc::new(router::Router::from_config(&cfg)?);
    // The saved default model can point at a connection that was turned off in
    // the web UI (or removed). Repair the default instead of refusing to open:
    // prefer a model of a connection that is on, otherwise ask the connections
    // what they offer. Saved to webui.toml so later reloads stay usable.
    if let Err(e) = router.canonical(&cfg.model) {
        // A model named with -m is never swapped for another one.
        if cli.model.is_some() {
            return Err(e);
        }
        // Only a broken default of the user's own is replaced on disk. A
        // project's or --config file's model stays their business.
        let own_is_broken = Config::load(&config::home_dir(), None)
            .is_ok_and(|own| router::Router::from_config(&own).is_ok_and(|r| r.canonical(&own.model).is_err()));
        if let Some(m) = router.instead(&cfg.backup_models, std::time::Duration::from_secs(12)).await {
            cfg.model = m.clone();
            if own_is_broken {
                let saved = config::read_overrides().and_then(|mut t| {
                    t.insert("model".into(), toml::Value::String(m));
                    config::write_overrides(&t)
                });
                if let Err(e) = saved {
                    eprintln!("note: could not save the fallback model: {e:#}");
                }
            }
        }
    }
    // The fast/task model defaults to `model`, but a hard-coded one can be off too.
    if router.canonical(cfg.fast_model()).is_err() {
        cfg.fast_model = None;
    }
    let cfg = Arc::new(cfg);
    // The app and the gateway can start without a usable model (Settings →
    // Connections fixes it); the terminal agent needs one.
    if !matches!(cli.command, Some(Cmd::App { .. }) | Some(Cmd::Serve { .. }) | Some(Cmd::Models)) {
        router.canonical(&cfg.model)?;
    }
    if !matches!(cli.command, Some(Cmd::Models)) {
        // Start the MCP servers in ~/.noesys/mcp.json in the background.
        mcp::sync(&cfg.env);
    }

    match &cli.command {
        Some(Cmd::Serve { .. }) => {
            return server::serve(cfg, router, cwd.clone(), cli.config.clone()).await;
        }
        Some(Cmd::App { .. }) => {
            return desktop::run(cfg, router, cwd.clone(), cli.config.clone()).await;
        }
        Some(Cmd::Models) => {
            println!("default model: {}  (route: {})", cfg.model, router.route(&cfg.model)?.join(" → "));
            for (from, to) in &cfg.fallbacks {
                println!("fallback: {from} → {}", to.join(" → "));
            }
            let ctx = make_ctx(&cwd, &cfg, &router, false);
            let agent = agent::Agent::new(ctx, cfg.model.clone(), false, agent::terminal_sink());
            // Reuse the REPL's /models output.
            repl_models(&agent).await;
            return Ok(());
        }
        _ => {}
    }

    let interactive = cli.print.is_none();
    // Redirected output of -p gets the answer alone; the progress goes to stderr.
    let answer_only = !interactive && !std::io::stdout().is_terminal();
    let ctx = make_ctx(&cwd, &cfg, &router, interactive);
    let sink = if answer_only { progress_sink() } else { agent::terminal_sink() };
    let mut agent = agent::Agent::new(ctx.clone(), cfg.model.clone(), false, sink);

    let mut session_id = session::new_id();
    let resumed = if let Some(id) = &cli.resume {
        Some(session::Session::load(id)?)
    } else if cli.continue_ {
        let last = session::Session::latest_for(&cwd.display().to_string());
        if last.is_none() {
            eprintln!("note: no earlier session in this folder; starting a new one");
        }
        last
    } else {
        None
    };
    if let Some(s) = resumed {
        session_id = s.id;
        agent.messages = s.messages;
        agent.usage = s.usage;
        if cli.model.is_none() {
            agent.set_model(s.model);
        }
    }

    repl::install_ctrl_c(ctx.cancel.clone());

    if let Some(prompt) = cli.print {
        let prompt = if prompt == "-" {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        } else {
            prompt
        };
        repl::BUSY.store(true, std::sync::atomic::Ordering::Relaxed);
        repl::save_while_working(&mut agent, &session_id);
        let answer = spending::scope("terminal", repl::run_turn_reporting(&mut agent, prompt)).await;
        let _ = repl::session(&agent, &session_id).save();
        tools::kill_all(); // background commands
        let Some(answer) = answer else { std::process::exit(1) };
        if answer_only {
            println!("{answer}");
        }
        return Ok(());
    }

    let end = spending::scope("terminal", repl::repl(agent, session_id)).await;
    tools::kill_all();
    end
}

/// What `-p` shows while its output goes to a file or another program.
fn progress_sink() -> agent::Sink {
    Arc::new(|ev| match ev {
        agent::AgentEvent::ToolCall { summary, .. } => eprintln!("{summary}"),
        agent::AgentEvent::Notice { text } => eprintln!("{text}"),
        _ => {}
    })
}

fn make_ctx(cwd: &std::path::Path, cfg: &Arc<Config>, router: &Arc<router::Router>, interactive: bool) -> Arc<tools::ToolCtx> {
    Arc::new(tools::ToolCtx {
        chat: String::new(),
        cwd: cwd.to_path_buf(),
        config: cfg.clone(),
        router: Arc::new(RwLock::new(router.clone())),
        perms: Arc::new(permissions::Permissions::new(
            &cfg.permissions,
            if interactive { permissions::Approver::Terminal } else { permissions::Approver::Deny },
        )),
        cancel: Arc::new(AtomicBool::new(false)),
        read_files: Mutex::new(Default::default()),
        todos: Mutex::new(Vec::new()),
        changes: Default::default(),
        planned: Default::default(),
        asker: Default::default(),
        background: Default::default(),
        room: Default::default(),
    })
}

async fn repl_models(agent: &agent::Agent) {
    repl::print_models(agent).await;
}
