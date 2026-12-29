//! Web UI API for the agents (see crate::team): the panel on the right.

use super::*;
use crate::team::{AgentConfig, Member};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/agents", get(list))
        .route("/api/agents/:name", axum::routing::put(put_agent).delete(delete_agent))
        .route("/api/agents-wake", post(wake))
}

/// A description goes along with every request of a chat.
const MAX_DESCRIPTION: usize = 300;
const MAX_INSTRUCTIONS: usize = 20_000;

#[derive(Deserialize)]
struct ListQuery {
    /// The chat's model; empty: the default one.
    #[serde(default)]
    model: String,
    /// The agent that answers the chat, if any.
    #[serde(default)]
    agent: String,
}

/// The models in line, with what is known about each, and who would be asked now.
fn line_view(cfg: &config::Config, router: &Router, models: &[String]) -> Value {
    let state = |spec: &String| match router.canonical(spec) {
        Ok(target) => json!({"model": spec, "rest": router.rests.of(&target), "target": target}),
        Err(e) => json!({"model": spec, "unusable": e.to_string()}),
    };
    let line = Lineup::new(router, cfg, models.iter().map(String::as_str)).ok();
    // Those of `[fallbacks]` count too, although nobody chose them here.
    let ready = line.as_ref().is_some_and(|l| l.models().any(|target| router.rests.of(target).is_none()));
    json!({"line": models.iter().map(state).collect::<Vec<_>>(), "now": line.as_ref().filter(|_| ready).map(|l| router.next(l))})
}

/// Everyone, with the models they use in this chat and how those are doing.
async fn list(State(st): State<Shared>, Query(q): Query<ListQuery>) -> Response {
    let (cfg, router) = (st.config(), st.router());
    let model = if q.model.trim().is_empty() { cfg.model.clone() } else { q.model };
    let edited = config::read_overrides().ok().and_then(|t| t.get("agents").and_then(|a| a.as_table()).cloned()).unwrap_or_default();
    // What the agent that answers may hand on, or the chat's model.
    let role = team::find(&cfg, &q.agent);
    let chat = team::in_line(&cfg, role.as_ref(), &model, &cfg.backup_models);
    let agents: Vec<Value> = team::all(&cfg)
        .iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).unwrap_or_default();
            let view = line_view(&cfg, &router, &team::in_line(&cfg, Some(m), cfg.fast_model(), &chat));
            v["line"] = view["line"].clone();
            v["now"] = view["now"].clone();
            v["edited_in_ui"] = edited.contains_key(&m.name).into();
            v["called"] = team::helpers(&cfg, role.as_ref()).iter().any(|h| h.name == m.name).into();
            v
        })
        .collect();
    let backups = line_view(&cfg, &router, &cfg.backup_models);
    Json(json!({"agents": agents, "chat": line_view(&cfg, &router, &chat), "backups": backups["line"], "fast_model": cfg.fast_model()})).into_response()
}

/// Models that stand in for each other: `new` instead of `old`.
pub(super) fn check_models(router: &Router, new: &[String], old: &[String]) -> Result<(), Response> {
    for (i, m) in new.iter().enumerate() {
        if m.trim() == climb::NAME {
            return Err(err(StatusCode::BAD_REQUEST, "Climb can't be used here: it tries several models itself"));
        }
        if new[..i].contains(m) {
            return Err(err(StatusCode::BAD_REQUEST, format!("{m} is in the list twice")));
        }
        // One that stopped working may stay, or nothing else could be changed.
        if let Err(e) = router.canonical(m).map(|_| ()).or_else(|e| if old.contains(m) { Ok(()) } else { Err(e) }) {
            return Err(err(StatusCode::BAD_REQUEST, e.to_string()));
        }
    }
    if new.len() > team::MAX_MODELS {
        return Err(err(StatusCode::BAD_REQUEST, format!("at most {} models can stand in line", team::MAX_MODELS)));
    }
    Ok(())
}

/// Add an agent, or change what is given of one.
async fn put_agent(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Json(b): Json<AgentConfig>) -> Response {
    if !team::valid_name(&name) {
        return err(StatusCode::BAD_REQUEST, "name: up to 30 small letters, digits and -, with a letter first");
    }
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    let old: Option<Member> = team::all(&st.config()).into_iter().find(|m| m.name == name);
    // The chat's model chooses by it.
    let described = b.description.as_ref().or(old.as_ref().map(|m| &m.description)).is_some_and(|d| !d.trim().is_empty());
    if !described {
        return err(StatusCode::BAD_REQUEST, "say in a few words what the agent is for: the chat's model chooses by that");
    }
    for (what, text, most) in [("description", &b.description, MAX_DESCRIPTION), ("instructions", &b.instructions, MAX_INSTRUCTIONS)] {
        if text.as_ref().is_some_and(|t| t.chars().count() > most) {
            return err(StatusCode::BAD_REQUEST, format!("the {what} can have {most} characters at most"));
        }
    }
    if let Some(models) = &b.models {
        tri!(check_models(&st.router(), models, old.as_ref().map_or(&[], |m| &m.models)));
    }
    let agents = t.entry("agents").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(entry) = agents.as_table_mut().map(|a| a.entry(name).or_insert_with(|| toml::Value::Table(toml::Table::new()))).and_then(|e| e.as_table_mut()) else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: agents is not a table of tables");
    };
    entry.extend(toml::Table::try_from(b).expect("an agent is a table"));
    tri!(save_overrides(&st, &t, "").await);
    Json(json!({"ok": true})).into_response()
}

/// Forget what was set here: an agent added here is gone, any other is as it was.
async fn delete_agent(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> Response {
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    let agents = t.get_mut("agents").and_then(|a| a.as_table_mut());
    if agents.and_then(|a| a.remove(&name)).is_none() {
        return err(StatusCode::NOT_FOUND, "only agents added or changed in the web UI can be removed here");
    }
    if t.get("agents").and_then(|a| a.as_table()).is_some_and(|a| a.is_empty()) {
        t.remove("agents");
    }
    tri!(save_overrides(&st, &t, "").await);
    let left = team::all(&st.config()).iter().any(|m| m.name == name);
    Json(json!({"ok": true, "left": left})).into_response()
}

#[derive(Deserialize)]
struct WakeBody {
    /// Without it: all of them.
    model: Option<String>,
}

/// The user knows better, for example after topping up: don't wait any longer.
async fn wake(State(st): State<Shared>, Json(b): Json<WakeBody>) -> Response {
    let router = st.router();
    let target = match b.model.as_deref().map(|m| router.canonical(m)).transpose() {
        Ok(t) => t,
        Err(e) => return err(StatusCode::BAD_REQUEST, e.to_string()),
    };
    router.rests.wake(target.as_deref());
    Json(json!({"ok": true})).into_response()
}
