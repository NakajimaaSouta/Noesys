//! Web UI API for web search (see crate::tools::search): Settings → Web Search.
//! Saved in webui.toml, next to the connections. Keys go in but never come out.

use super::*;
use crate::tools::search::{self as s, SearchConfig, Service};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new().route("/api/web-search", get(show).put(save)).route("/api/web-search/test", post(test))
}

async fn show(State(st): State<Shared>) -> Response {
    let cfg = st.config().search.clone();
    let saved = config::read_overrides().unwrap_or_default();
    let services: serde_json::Map<String, Value> = Service::ALL
        .into_iter()
        .map(|p| {
            let a = cfg.account(p);
            let key_saved = saved.get("search").and_then(|t| t.get(p.id())).and_then(|t| t.get("api_key")).is_some();
            (p.id().to_string(), json!({"label": p.label(), "needs_key": p.needs_key(), "key_set": a.key().is_some(), "key_saved": key_saved, "key_env": a.api_key_env, "base_url": a.base_url}))
        })
        .collect();
    let missing = cfg.usable().err().map(|e| e.to_string());
    Json(json!({"enabled": cfg.enabled, "provider": cfg.provider, "results": cfg.results, "max_results": s::MAX_RESULTS, "missing": missing, "services": services})).into_response()
}

/// What to change; left out means keep. The last fields are about `provider`.
#[derive(Deserialize)]
struct Body {
    enabled: Option<bool>,
    provider: Service,
    results: Option<u32>,
    /// Empty keeps the current key too.
    api_key: Option<String>,
    /// Only forget the key that was typed here for `provider`; the chosen one stays.
    #[serde(default)]
    remove_key: bool,
    /// Empty goes back to the normal one, as for `base_url`.
    api_key_env: Option<String>,
    base_url: Option<String>,
}

impl Body {
    /// Trimmed, and with a message for what can't be right.
    fn checked(mut self) -> Result<Body, Response> {
        for v in [&mut self.api_key, &mut self.api_key_env, &mut self.base_url] {
            *v = v.take().map(|x| x.trim().to_string());
        }
        self.api_key = self.api_key.filter(|k| !k.is_empty());
        let bad = |m: String| Err(err(StatusCode::BAD_REQUEST, m));
        if self.results.is_some_and(|n| !(1..=s::MAX_RESULTS).contains(&n)) {
            return bad(format!("the number of results must be 1 to {}", s::MAX_RESULTS));
        }
        if self.base_url.as_ref().is_some_and(|u| !u.is_empty() && !u.starts_with("http://") && !u.starts_with("https://")) {
            return bad("the URL must start with http:// or https://".into());
        }
        // Not repeated in the message: it may be the key itself, in the wrong field.
        if self.api_key_env.as_ref().is_some_and(|e| e.starts_with(|c: char| c.is_ascii_digit()) || !e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            return bad("the environment variable's name can have only letters, digits and _".into());
        }
        Ok(self)
    }

    /// The settings as they would be after saving.
    fn applied(&self, mut cfg: SearchConfig) -> SearchConfig {
        cfg.provider = self.provider;
        cfg.results = self.results.unwrap_or(cfg.results);
        let a = cfg.account_mut(self.provider);
        for (field, new) in [(&mut a.api_key, &self.api_key), (&mut a.api_key_env, &self.api_key_env), (&mut a.base_url, &self.base_url)] {
            if new.as_ref().is_some_and(|v| !v.is_empty()) {
                field.clone_from(new);
            }
        }
        // An emptied URL is missing now, not the one from before.
        if self.provider == Service::Searxng && self.base_url.as_deref() == Some("") {
            a.base_url = None;
        }
        cfg
    }
}

async fn save(State(st): State<Shared>, Json(b): Json<Body>) -> Response {
    let b = tri!(b.checked());
    if b.enabled == Some(true) {
        if let Err(e) = b.applied(st.config().search.clone()).usable() {
            return err(StatusCode::BAD_REQUEST, e.to_string());
        }
    }
    let _g = SETTINGS.lock().await;
    let mut t = tri!(overrides());
    let table = || toml::Value::Table(toml::Table::new());
    let Some(search) = t.entry("search").or_insert_with(table).as_table_mut() else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: search is not a table");
    };
    if !b.remove_key {
        search.insert("provider".into(), b.provider.id().into());
    }
    if let Some(on) = b.enabled {
        search.insert("enabled".into(), on.into());
    }
    if let Some(n) = b.results {
        search.insert("results".into(), i64::from(n).into());
    }
    let Some(account) = search.entry(b.provider.id()).or_insert_with(table).as_table_mut() else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "webui.toml: unexpected layout in search");
    };
    if b.remove_key {
        account.remove("api_key");
    }
    for (name, new) in [("api_key", b.api_key), ("api_key_env", b.api_key_env), ("base_url", b.base_url)] {
        match new {
            Some(v) if v.is_empty() => {
                account.remove(name);
            }
            Some(v) => {
                account.insert(name.into(), v.into());
            }
            None => {}
        }
    }
    tri!(save_overrides(&st, &t, "saved, but the configuration is invalid: ").await);
    show(State(st)).await
}

/// One real search with settings that may not be saved yet.
async fn test(State(st): State<Shared>, Json(b): Json<Body>) -> Response {
    let cfg = tri!(b.checked()).applied(st.config().search.clone());
    let start = std::time::Instant::now();
    match s::search(&cfg, "open source software").await {
        Ok(f) => Json(json!({"ok": true, "ms": start.elapsed().as_millis() as u64, "results": f.hits.iter().map(|h| &h.title).collect::<Vec<_>>(), "note": f.note})).into_response(),
        Err(e) => Json(json!({"ok": false, "error": format!("{e:#}")})).into_response(),
    }
}
