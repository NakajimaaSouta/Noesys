//! Configuration: ~/.lumen/config.toml merged with ./.lumen/config.toml.
//! Shape is inspired by Open WebUI Desktop's AppConfig (connections, local
//! llama.cpp server, env vars) but reorganised around model routing.

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Any OpenAI-compatible /chat/completions endpoint: OpenAI, OpenRouter,
    /// Groq, Together, vLLM, LM Studio, Ollama (/v1), llama.cpp server...
    Openai,
    /// Anthropic Messages API (native, with thinking and tool streaming).
    Anthropic,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    /// Literal key (discouraged) ...
    #[serde(default)]
    pub api_key: Option<String>,
    /// ... or the name of an environment variable holding it.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Extra HTTP headers (e.g. OpenRouter's HTTP-Referer / X-Title).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// JSON merged into every request body (provider-specific knobs).
    #[serde(default)]
    pub extra_body: Option<Value>,
    /// Models advertised by `lumen models` and the gateway's /v1/models.
    #[serde(default)]
    pub models: Vec<String>,
    /// OpenAI only: name of the max-tokens field ("max_tokens" or "max_completion_tokens").
    #[serde(default)]
    pub max_tokens_field: Option<String>,
    /// Anthropic only: `thinking` object sent as-is, e.g. {type="adaptive", display="summarized"}.
    #[serde(default)]
    pub thinking: Option<Value>,
    /// Anthropic only: output_config.effort (low|medium|high|xhigh|max).
    #[serde(default)]
    pub effort: Option<String>,
    /// Anthropic only: anthropic-version header.
    #[serde(default)]
    pub api_version: Option<String>,
    /// Anthropic only: send `fallbacks: "default"` on models that support
    /// server-side refusal fallback. Default true.
    #[serde(default)]
    pub server_fallbacks: Option<bool>,
    /// Request timeout in seconds (default 600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Turned off connections stay configured but are not routed to.
    #[serde(default = "enabled_default")]
    pub enabled: bool,
}

fn enabled_default() -> bool {
    true
}

impl ProviderConfig {
    pub fn resolve_key(&self) -> Option<String> {
        if let Some(k) = &self.api_key {
            if !k.is_empty() {
                return Some(k.clone());
            }
        }
        self.api_key_env.as_ref().and_then(|v| std::env::var(v).ok()).filter(|k| !k.is_empty())
    }
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Ask before edits, shell commands and network fetches.
    #[default]
    Ask,
    /// Apply file edits without asking; still ask for shell/network.
    AcceptEdits,
    /// Never ask. Use only in a sandbox / disposable checkout.
    Bypass,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct PermissionsConfig {
    #[serde(default)]
    pub mode: PermissionMode,
    /// Rules like "Bash(git status*)", "Edit", "WebFetch(https://docs.rs/*)".
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ServeConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Optional bearer token clients (e.g. Open WebUI) must send.
    #[serde(default)]
    pub api_key: Option<String>,
}

impl Default for ServeConfig {
    fn default() -> Self {
        ServeConfig { host: default_host(), port: default_port(), api_key: None }
    }
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    4141
}

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    /// Main model: "provider/model" or an alias.
    pub model: String,
    /// Model for sub-agents and conversation compaction (defaults to `model`).
    #[serde(default)]
    pub fast_model: Option<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Compact the conversation when the prompt grows past this many tokens.
    #[serde(default = "default_context")]
    pub context_window: u64,
    /// Retries per route target on 429/5xx/network errors.
    #[serde(default = "default_retries")]
    pub retries: u32,
    /// Hard cap on model calls per user turn.
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// Route-level fallbacks: "provider/model" -> ["other/model", ...].
    #[serde(default)]
    pub fallbacks: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub permissions: PermissionsConfig,
    #[serde(default)]
    pub serve: ServeConfig,
    /// Environment variables applied to shell commands the agent runs.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_max_tokens() -> u32 {
    32000
}
fn default_context() -> u64 {
    180_000
}
fn default_retries() -> u32 {
    2
}
fn default_max_steps() -> u32 {
    200
}

pub const SAMPLE_CONFIG: &str = r#"# Lumen configuration. Project-level overrides go in ./.lumen/config.toml.
# Model specs are "provider/model" (everything after the first "/" is the
# model id sent to that provider) or an alias from [aliases].

model = "anthropic/claude-opus-5-5"
fast_model = "anthropic/claude-haiku-5-5"
max_tokens = 32000
context_window = 180000
retries = 2

[aliases]
opus   = "anthropic/claude-opus-5-5"
sonnet = "anthropic/claude-sonnet-5-5"
haiku  = "anthropic/claude-haiku-5-5"
local  = "llamacpp/default"
gpt    = "openai/gpt-5"

# If every retry on the key fails (429/5xx/network), try these in order.
[fallbacks]
"anthropic/claude-opus-5-5" = ["openrouter/anthropic/claude-opus-5.5"]

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"
effort = "high"
thinking = { type = "adaptive", display = "summarized" }
models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
max_tokens_field = "max_completion_tokens"

[providers.openrouter]
kind = "openai"
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
headers = { "X-Title" = "lumen" }

# Same default port Open WebUI Desktop uses for its managed llama-server.
[providers.llamacpp]
kind = "openai"
base_url = "http://127.0.0.1:18881/v1"

[providers.ollama]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"

[permissions]
mode = "ask"            # ask | accept-edits | bypass
allow = ["Bash(git status*)", "Bash(git diff*)", "Bash(git log*)"]  # see "Tools" in the README
deny = []

# `lumen serve` exposes this router as an OpenAI-compatible API, so
# Open WebUI (or anything else) can use it as a single connection.
[serve]
host = "127.0.0.1"
port = 4141
# api_key = "change-me"
"#;

/// A path without Windows' `\\?\` prefix (which canonicalize adds), for display
/// and for programs that don't understand it.
pub fn plain_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(share) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

/// ~/.lumen, or the folder in LUMEN_HOME (a separate profile, also for tests).
pub fn home_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(dir) = std::env::var_os("LUMEN_HOME").filter(|d| !d.is_empty()) {
            return PathBuf::from(dir);
        }
        let base = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join(".lumen");
        // This app used to be called relay, then orion: move its config, chats
        // and projects over once.
        if !dir.exists() {
            let old = [base.join(".orion"), base.join(".relay")].into_iter().find(|p| p.is_dir());
            if let Some(old) = old {
                if let Err(e) = std::fs::rename(&old, &dir) {
                    eprintln!("note: could not move {} to {}: {e}", old.display(), dir.display());
                    return old;
                }
            }
        }
        dir
    })
    .clone()
}

/// Settings and connections edited in the web UI.
pub fn webui_overrides_path() -> PathBuf {
    home_dir().join("webui.toml")
}

/// Preferences from the web UI's Settings dialog (JSON object; see webui.rs).
pub fn ui_settings_path() -> PathBuf {
    home_dir().join("webui").join("settings.json")
}

pub fn read_ui_settings() -> Value {
    std::fs::read(ui_settings_path())
        .ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

pub fn read_overrides() -> Result<toml::Table> {
    let p = webui_overrides_path();
    if !p.exists() {
        return Ok(toml::Table::new());
    }
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    toml::from_str(&text).with_context(|| format!("{} is not valid TOML; fix it or move it away first", p.display()))
}

pub fn write_overrides(t: &toml::Table) -> Result<()> {
    std::fs::create_dir_all(home_dir())?;
    let p = webui_overrides_path();
    let tmp = p.with_extension("toml.tmp");
    std::fs::write(&tmp, toml::to_string_pretty(t)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

fn merge(base: &mut toml::Value, over: toml::Value) {
    match (base, over) {
        (toml::Value::Table(b), toml::Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(existing) => merge(existing, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (b, o) => *b = o,
    }
}

fn read_toml(path: &Path) -> Result<Option<toml::Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let v: toml::Value = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(v))
}

impl Config {
    /// Load: built-in sample defaults < ~/.lumen/config.toml < ~/.lumen/webui.toml
    /// (settings made in the web UI) < ./.orion/config.toml (older name) <
    /// ./.lumen/config.toml < explicit file.
    pub fn load(cwd: &Path, explicit: Option<&Path>) -> Result<Config> {
        let mut value: toml::Value = toml::from_str(SAMPLE_CONFIG).expect("sample config parses");
        let mut layers = vec![
            home_dir().join("config.toml"),
            webui_overrides_path(),
            cwd.join(".orion").join("config.toml"),
            cwd.join(".lumen").join("config.toml"),
        ];
        if let Some(p) = explicit {
            layers.push(p.to_path_buf());
        }
        for layer in layers {
            if let Some(v) = read_toml(&layer)? {
                merge(&mut value, v);
            }
        }
        let cfg: Config = value.try_into().context("invalid configuration")?;
        Ok(cfg)
    }

    pub fn fast_model(&self) -> &str {
        self.fast_model.as_deref().unwrap_or(&self.model)
    }
}

/// Write the sample config to ~/.lumen/config.toml if it doesn't exist.
pub fn init_config() -> Result<PathBuf> {
    let dir = home_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("config.toml");
    if !path.exists() {
        std::fs::write(&path, SAMPLE_CONFIG)?;
    }
    Ok(path)
}
