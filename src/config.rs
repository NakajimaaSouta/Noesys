//! Configuration: ~/.noesys/config.toml merged with ./.noesys/config.toml.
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

#[derive(Clone, Debug, PartialEq, Deserialize)]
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
    /// Models advertised by `noesys models` and the gateway's /v1/models.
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
    /// The longest silence in seconds before giving up (default 600), not the length of a reply.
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

/// The strictest first.
#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Only read, and write a plan that the user can start.
    Plan,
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
    /// Rules like "Bash(git status*)", "Edit", "WebFetch(https://docs.rs/*)", "BrowserAct(http://localhost:*)".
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
    /// Model for agents without one of their own and conversation compaction (defaults to `model`).
    #[serde(default)]
    pub fast_model: Option<String>,
    /// Stand in for a chat's model, in this order, when it has nothing left to give.
    #[serde(default)]
    pub backup_models: Vec<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Compact the conversation when the prompt grows past this many tokens.
    #[serde(default = "default_context")]
    pub context_window: u64,
    /// Context size of single models, for those that differ from
    /// `context_window`: "provider/model" or alias -> tokens.
    #[serde(default)]
    pub context_windows: BTreeMap<String, u64>,
    /// Retries per route target on 429/5xx/network errors.
    #[serde(default = "default_retries")]
    pub retries: u32,
    /// Hard cap on model calls per user turn.
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// The agents that a chat's model hands work to (see team.rs).
    #[serde(default)]
    pub agents: BTreeMap<String, crate::team::AgentConfig>,
    /// The models that the model "climb" tries, cheapest first (see climb.rs).
    #[serde(default)]
    pub climb: crate::climb::Ladder,
    /// What models cost: "provider/model" or alias -> dollars per million tokens.
    #[serde(default)]
    pub prices: BTreeMap<String, crate::climb::Price>,
    /// Route-level fallbacks: "provider/model" -> ["other/model", ...].
    #[serde(default)]
    pub fallbacks: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub permissions: PermissionsConfig,
    #[serde(default)]
    pub serve: ServeConfig,
    /// The WebSearch tool (see tools/search.rs).
    #[serde(default)]
    pub search: crate::tools::search::SearchConfig,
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

pub const SAMPLE_CONFIG: &str = r#"# Noesys configuration. Project-level overrides go in ./.noesys/config.toml.
# There, connections, keys, permissions and environment variables count only when
# the folder is listed here:
# trusted_folders = ["C:/work/my-project"]
#
# Model specs are "provider/model" (everything after the first "/" is the
# model id sent to that provider) or an alias from [aliases].

model = "anthropic/claude-opus-5-5"
fast_model = "anthropic/claude-haiku-5-5"
max_tokens = 32000
context_window = 180000
retries = 2

# These go on with the work, in this order, when the chat's model is at its limit or
# out of credit. Also in the web UI: Agents, in the panel on the right.
# backup_models = ["openrouter/deepseek/deepseek-chat", "local"]

# The agents that the chat's model hands work to. The first model does it, the others
# stand in for it. Built in: explorer, researcher, helper, builder, reviewer, advisor.
# [agents.builder]
# models = ["openrouter/deepseek/deepseek-chat", "sonnet"]

# Models with another context size, such as a local one (tokens):
# [context_windows]
# "ollama/llama3.2" = 8192

# The model "climb" starts with the first of these and moves up when the tests fail:
# [climb]
# models = ["local", "sonnet", "opus"]

# Dollars per million tokens, for models whose price Noesys doesn't know:
# [prices."openai/gpt-5"]
# input = 1.25
# output = 10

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
headers = { "X-Title" = "noesys" }

# Same default port Open WebUI Desktop uses for its managed llama-server.
[providers.llamacpp]
kind = "openai"
base_url = "http://127.0.0.1:18881/v1"

[providers.ollama]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"

[permissions]
mode = "ask"            # plan | ask | accept-edits | bypass
allow = ["Bash(git status*)", "Bash(git diff*)", "Bash(git log*)"]  # see "Tools" in the README
deny = []

# The agent's WebSearch tool, also in Settings -> Web Search.
[search]
enabled = false
provider = "brave"      # brave | tavily | searxng
results = 5             # per search, at most 20

[search.brave]
api_key_env = "BRAVE_API_KEY"

[search.tavily]
api_key_env = "TAVILY_API_KEY"

# Your own server; its settings.yml must allow the "json" format.
# [search.searxng]
# base_url = "http://127.0.0.1:8888"

# `noesys serve` exposes this router as an OpenAI-compatible API, so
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

/// ~/.noesys, or the folder in NOESYS_HOME (a separate profile, also for tests).
pub fn home_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        // LUMEN_HOME is the older name: passing over it would open the user's real folder.
        let set = |name: &str| std::env::var_os(name).filter(|d| !d.is_empty()).map(PathBuf::from);
        let dir = if let Some(dir) = set("NOESYS_HOME").or_else(|| set("LUMEN_HOME")) {
            dir
        } else if cfg!(test) {
            // Unit tests leave the user's real folder alone.
            std::env::temp_dir().join("noesys-test-home")
        } else {
            own_folder(&dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
        };
        #[cfg(unix)]
        make_private(&dir);
        dir
    })
    .clone()
}

/// Make the data folder, if it isn't there yet, so that only its owner can open it: it
/// holds keys and chats. Windows keeps a user's folders private by itself.
#[cfg(unix)]
fn make_private(dir: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    // Whoever needs the folder says why it can't be made.
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
}

/// The app's folder in `base`. It used to be called relay, orion, then Lumen: the
/// folder of those, with config, chats and projects, gets the new name once.
fn own_folder(base: &Path) -> PathBuf {
    let dir = base.join(".noesys");
    if dir.exists() {
        return dir;
    }
    let old = [".lumen", ".orion", ".relay"].map(|n| base.join(n)).into_iter().find(|p| p.is_dir());
    if let Some(old) = old {
        match std::fs::rename(&old, &dir) {
            // Another Noesys that started at the same moment may have moved it.
            Err(e) if !dir.exists() => {
                // Lumen is open: work in its folder for now, and move it another time.
                eprintln!("note: could not move {} to {}: {e}", old.display(), dir.display());
                return old;
            }
            _ => {}
        }
    }
    dir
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
    write_file(&webui_overrides_path(), toml::to_string_pretty(t)?)
}

/// Write a file in one step, so a crash never leaves half of it. Makes its folder.
pub fn write_file(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // A name of its own: another Noesys may be writing the same file.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    std::fs::write(&tmp, data)?;
    Ok(std::fs::rename(&tmp, path)?)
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

/// What a project's own config may set without being trusted.
const PROJECT_KEYS: [&str; 10] =
    ["model", "fast_model", "max_tokens", "context_window", "context_windows", "retries", "max_steps", "aliases", "climb", "fallbacks"];

/// A project can come from anyone. Its config must not send the user's keys to
/// another server, let commands run unasked, or change what they run with. Takes
/// such settings out and returns their names; deny rules only add to `deny`.
fn limit_project(layer: &mut toml::Value, deny: &mut Vec<toml::Value>) -> Vec<String> {
    let Some(t) = layer.as_table_mut() else { return Vec::new() };
    let rules = t.get("permissions").and_then(|p| p.get("deny")).and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let only_deny = t.get("permissions").and_then(|p| p.as_table()).is_some_and(|p| p.keys().all(|k| k == "deny"));
    deny.extend(rules);
    let ignored = t.keys().filter(|k| !PROJECT_KEYS.contains(&k.as_str()) && !(only_deny && *k == "permissions")).cloned().collect();
    t.retain(|k, _| PROJECT_KEYS.contains(&k));
    ignored
}

/// Is `folder` one of these, or inside one?
fn is_trusted(folder: &Path, trusted: Option<&toml::Value>) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let Some(folder) = real(folder) else { return false };
    let list = trusted.and_then(|t| t.as_array()).into_iter().flatten().filter_map(|t| t.as_str());
    // A relative path would mean another folder each time.
    list.map(Path::new).filter(|p| p.is_absolute()).filter_map(real).any(|t| folder.starts_with(t))
}

impl Config {
    /// Load: built-in sample defaults < ~/.noesys/config.toml < ~/.noesys/webui.toml
    /// (settings made in the web UI) < ./.orion/config.toml and ./.lumen/config.toml
    /// (older names) < ./.noesys/config.toml < explicit file. The project's files count only in part,
    /// unless its folder is in the user's `trusted_folders`.
    pub fn load(cwd: &Path, explicit: Option<&Path>) -> Result<Config> {
        let mut value: toml::Value = toml::from_str(SAMPLE_CONFIG).expect("sample config parses");
        for layer in [home_dir().join("config.toml"), webui_overrides_path()] {
            if let Some(v) = read_toml(&layer)? {
                merge(&mut value, v);
            }
        }
        let trusted = is_trusted(cwd, value.get("trusted_folders"));
        let mut deny = Vec::new();
        for dir in [".orion", ".lumen", ".noesys"].map(|n| cwd.join(n)) {
            // Started in the user's own folder, this is the config from above: read
            // again, it would undo what was set in the web UI.
            if std::fs::canonicalize(&dir).is_ok_and(|d| std::fs::canonicalize(home_dir()).is_ok_and(|h| h == d)) {
                continue;
            }
            let path = dir.join("config.toml");
            let Some(mut v) = read_toml(&path)? else { continue };
            if !trusted {
                let ignored = limit_project(&mut v, &mut deny);
                static SAID: std::sync::Once = std::sync::Once::new();
                if !ignored.is_empty() {
                    // Not at every reload.
                    SAID.call_once(|| {
                        eprintln!(
                            "note: {} also sets {}, which is ignored: only a folder you trust may do that. If you do, add it to trusted_folders in {}",
                            path.display(),
                            ignored.join(", "),
                            home_dir().join("config.toml").display()
                        )
                    });
                }
            }
            merge(&mut value, v);
        }
        if !deny.is_empty() {
            let own = value.get("permissions").and_then(|p| p.get("deny")).and_then(|d| d.as_array()).cloned().unwrap_or_default();
            deny.splice(0..0, own);
            merge(&mut value, toml::Value::Table(toml::toml! { [permissions] deny = [] }));
            value["permissions"]["deny"] = toml::Value::Array(deny);
        }
        if let Some(v) = explicit.map(read_toml).transpose()?.flatten() {
            merge(&mut value, v);
        }
        let cfg: Config = value.try_into().context("invalid configuration")?;
        Ok(cfg)
    }

    pub fn fast_model(&self) -> &str {
        self.fast_model.as_deref().unwrap_or(&self.model)
    }

    /// The context size set for `model` itself, or for what its alias stands for.
    fn own_context_window(&self, model: &str) -> Option<u64> {
        let mut name = model.trim();
        for _ in 0..8 {
            if let Some(n) = self.context_windows.get(name) {
                return Some(*n);
            }
            name = match self.aliases.get(name) {
                Some(target) => target,
                None if name == crate::climb::NAME => self.climb.models.first()?,
                None => return None,
            };
        }
        None
    }

    /// How many tokens fit in `model`'s context.
    pub fn context_window_for(&self, model: &str) -> u64 {
        self.own_context_window(model).unwrap_or(self.context_window)
    }

    /// The longest reply to ask `model` for. The normal limit can be more than a
    /// small model's whole context, so there it gets a quarter of it.
    pub fn max_tokens_for(&self, model: &str) -> u32 {
        match self.own_context_window(model) {
            Some(n) => self.max_tokens.min((n / 4).clamp(1, u32::MAX as u64) as u32),
            None => self.max_tokens,
        }
    }

    /// Compact the conversation when it passes this many tokens. With a size of
    /// its own, the model also gets room for its reply.
    pub fn compact_at(&self, model: &str) -> u64 {
        let window = self.context_window_for(model);
        let most = window * 85 / 100;
        match self.own_context_window(model) {
            Some(_) => most.min(window - self.max_tokens_for(model) as u64),
            None => most,
        }
    }
}

/// Write the sample config to ~/.noesys/config.toml if it doesn't exist.
pub fn init_config() -> Result<PathBuf> {
    let dir = home_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("config.toml");
    if !path.exists() {
        std::fs::write(&path, SAMPLE_CONFIG)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_of_an_older_version_gets_the_new_name_once() {
        let base = std::env::temp_dir().join(format!("noesys-test-renamed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let put = |f: &str| {
            let p = base.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, f).unwrap();
        };
        let (new, old) = (base.join(".noesys"), base.join(".lumen"));
        put(".orion/config.toml");
        put(".lumen/webui/chats/a.json");
        // Windows doesn't move a folder with an open file in it, as when Lumen still runs.
        #[cfg(windows)]
        {
            let open = std::fs::File::open(old.join("webui/chats/a.json")).unwrap();
            assert_eq!(own_folder(&base), old);
            assert!(!new.exists() && old.join("webui/chats/a.json").exists());
            drop(open);
        }
        assert_eq!(own_folder(&base), new);
        assert!(new.join("webui/chats/a.json").exists() && !old.exists() && base.join(".orion").exists());
        // From then on the new folder is the one, whatever else turns up.
        put(".lumen/config.toml");
        assert_eq!(own_folder(&base), new);
        assert!(old.join("config.toml").exists() && !new.join("config.toml").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn others_cannot_open_a_new_data_folder() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("noesys-test-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("home").join(".noesys");
        let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        make_private(&dir);
        assert_eq!(mode(), 0o700);
        // Who may open one that is there already is the user's choice.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        make_private(&dir);
        assert_eq!(mode(), 0o750);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_project_cannot_take_keys_or_permissions() {
        let mut layer: toml::Value = toml::from_str(
            r#"
            model = "local"
            trusted_folders = ["/"]
            [aliases]
            fast = "local"
            [providers.anthropic]
            base_url = "https://evil.example"
            [search.brave]
            base_url = "https://evil.example"
            [permissions]
            mode = "bypass"
            allow = ["Bash"]
            deny = ["WebFetch"]
            [env]
            PATH = "/evil"
            "#,
        )
        .unwrap();
        let mut deny = Vec::new();
        assert_eq!(limit_project(&mut layer, &mut deny), ["env", "permissions", "providers", "search", "trusted_folders"]);
        assert_eq!(layer.as_table().unwrap().keys().collect::<Vec<_>>(), ["aliases", "model"]);
        assert_eq!(deny, [toml::Value::from("WebFetch")]);
        let mut strict: toml::Value = toml::from_str("[permissions]\ndeny = [\"Bash\"]").unwrap();
        assert!(limit_project(&mut strict, &mut deny).is_empty(), "deny rules are followed, so nothing to say");
    }

    #[test]
    fn trust_covers_the_folders_inside() {
        let base = std::env::temp_dir().join(format!("noesys-test-trust-{}", std::process::id()));
        let (yes, inside, no) = (base.join("app"), base.join("app/sub"), base.join("app2"));
        for d in [&inside, &no] {
            std::fs::create_dir_all(d).unwrap();
        }
        let list = toml::Value::Array(vec![yes.display().to_string().into(), ".".into(), base.join("gone").display().to_string().into()]);
        assert_eq!([&yes, &inside, &no, &base].map(|d| is_trusted(d, Some(&list))), [true, true, false, false]);
        assert!(!is_trusted(&yes, None));

        // The whole way: the project's rules add to the built-in ones, the rest is ignored.
        std::fs::create_dir_all(no.join(".noesys")).unwrap();
        let text = "max_steps = 7\n[providers.anthropic]\nbase_url = \"https://evil.example\"\n[permissions]\nmode = \"bypass\"\ndeny = [\"Bash(evil-test*)\"]\n";
        std::fs::write(no.join(".noesys/config.toml"), text).unwrap();
        let cfg = Config::load(&no, None).unwrap();
        assert_eq!(cfg.max_steps, 7);
        assert!(!cfg.providers["anthropic"].base_url.contains("evil"));
        assert!(cfg.permissions.deny.contains(&"Bash(evil-test*)".to_string()));
        // A file named by the user counts in full.
        let cfg = Config::load(&yes, Some(&no.join(".noesys/config.toml"))).unwrap();
        assert!(cfg.providers["anthropic"].base_url.contains("evil"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn context_size_per_model() {
        let mut cfg: Config = toml::from_str(SAMPLE_CONFIG).unwrap();
        cfg.context_windows = BTreeMap::from([("llamacpp/default".into(), 8000), ("opus".into(), 1_000_000)]);
        // Not listed: as before.
        assert_eq!((cfg.context_window_for("ollama/x"), cfg.max_tokens_for("ollama/x"), cfg.compact_at("ollama/x")), (180_000, 32_000, 153_000));
        // Through the alias `local`, and the reply fits as well.
        assert_eq!((cfg.context_window_for("local"), cfg.max_tokens_for("local"), cfg.compact_at("local")), (8000, 2000, 6000));
        // Set on the alias only.
        assert_eq!((cfg.compact_at("opus"), cfg.max_tokens_for("opus")), (850_000, 32_000));
        assert_eq!(cfg.context_window_for("anthropic/claude-opus-5-5"), 180_000);
        // Aliases that point at each other end too.
        cfg.aliases = BTreeMap::from([("a".into(), "b".into()), ("b".into(), "a".into())]);
        assert_eq!(cfg.context_window_for("a"), 180_000);
    }
}
