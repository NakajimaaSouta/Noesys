//! Web UI API for MCP servers (see crate::mcp): Settings → MCP.

use super::*;
use crate::mcp::{self as m, McpFile, ServerConfig};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/mcp", get(list))
        .route("/api/mcp/import", axum::routing::post(import))
        .route("/api/mcp/servers/:name", axum::routing::put(save).delete(remove))
        .route("/api/mcp/servers/:name/restart", axum::routing::post(restart))
        .route("/api/mcp/servers/:name/tools", axum::routing::put(tool_switch))
}

fn view() -> Value {
    json!({"servers": m::status(), "path": m::config_path().display().to_string()})
}

/// Change mcp.json, apply it to the running servers and answer with the new state.
fn change(st: &Shared, f: impl FnOnce(&mut McpFile) -> anyhow::Result<()>) -> Response {
    // One at a time: of two changes at the same moment, the file would only keep one.
    static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = match m::load_config() {
        Ok(f) => f,
        Err(e) => return err(StatusCode::CONFLICT, format!("{e:#}")),
    };
    if let Err(e) = f(&mut file) {
        return err(StatusCode::BAD_REQUEST, e.to_string());
    }
    if let Err(e) = m::save_config(&file) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    m::sync(&st.config().env);
    Json(view()).into_response()
}

async fn list(State(st): State<Shared>) -> Response {
    // Picks up edits made to mcp.json by hand.
    m::sync(&st.config().env);
    Json(view()).into_response()
}

#[derive(Deserialize)]
struct SaveBody {
    config: ServerConfig,
    /// When renaming: the server's old name.
    #[serde(default)]
    previous: Option<String>,
}

async fn save(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Json(b): Json<SaveBody>) -> Response {
    change(&st, |f| {
        if !m::valid_server_name(&name) {
            anyhow::bail!("use letters, digits, - and _ for the name (at most 40)");
        }
        b.config.check()?;
        let mut cfg = b.config;
        match b.previous.as_deref().filter(|p| *p != name) {
            Some(old) => {
                if f.servers.contains_key(&name) {
                    anyhow::bail!("a server named `{name}` already exists");
                }
                if let Some(prev) = f.servers.remove(old) {
                    cfg.extra = prev.extra;
                }
            }
            None => {
                if let Some(prev) = f.servers.get(&name) {
                    // Keep what the form doesn't show.
                    cfg.extra = prev.extra.clone();
                    if cfg.disabled_tools.is_empty() {
                        cfg.disabled_tools = prev.disabled_tools.clone();
                    }
                }
            }
        }
        f.servers.insert(name.clone(), cfg);
        Ok(())
    })
}

async fn remove(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> Response {
    change(&st, |f| {
        f.servers.remove(&name).map(|_| ()).ok_or_else(|| anyhow::anyhow!("no server named `{name}`"))
    })
}

async fn restart(UrlPath(name): UrlPath<String>) -> Response {
    m::restart(&name);
    Json(view()).into_response()
}

#[derive(Deserialize)]
struct ToolSwitch {
    tool: String,
    enabled: bool,
}

async fn tool_switch(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Json(b): Json<ToolSwitch>) -> Response {
    change(&st, |f| {
        let s = f.servers.get_mut(&name).ok_or_else(|| anyhow::anyhow!("no server named `{name}`"))?;
        s.disabled_tools.retain(|t| t != &b.tool);
        if !b.enabled {
            s.disabled_tools.push(b.tool.clone());
        }
        Ok(())
    })
}

#[derive(Deserialize)]
struct ImportBody {
    json: String,
}

/// Paste a config from Claude Desktop, Claude Code, Cursor...: `{"mcpServers": {...}}`,
/// a bare `{"name": {...}}` map, or `"name": {...}` without the outer braces.
async fn import(State(st): State<Shared>, Json(b): Json<ImportBody>) -> Response {
    let text = b.json.trim();
    let parsed: Option<Value> = serde_json::from_str(text).ok().or_else(|| serde_json::from_str(&format!("{{{text}}}")).ok());
    let Some(v) = parsed else {
        return err(StatusCode::BAD_REQUEST, "that is not valid JSON");
    };
    let map = v.get("mcpServers").or_else(|| v.get("servers")).cloned().unwrap_or(v);
    let Some(obj) = map.as_object() else {
        return err(StatusCode::BAD_REQUEST, "expected {\"mcpServers\": {\"name\": {...}}}");
    };
    let mut add = Vec::new();
    for (name, c) in obj {
        let cfg: ServerConfig = match serde_json::from_value(c.clone()) {
            Ok(c) => c,
            Err(e) => return err(StatusCode::BAD_REQUEST, format!("`{name}`: {e}")),
        };
        if !m::valid_server_name(name) {
            return err(StatusCode::BAD_REQUEST, format!("`{name}`: use letters, digits, - and _ for the name"));
        }
        if let Err(e) = cfg.check() {
            return err(StatusCode::BAD_REQUEST, format!("`{name}`: {e}"));
        }
        add.push((name.clone(), cfg));
    }
    if add.is_empty() {
        return err(StatusCode::BAD_REQUEST, "no servers found in that JSON");
    }
    change(&st, |f| {
        for (n, c) in add {
            f.servers.insert(n, c);
        }
        Ok(())
    })
}
