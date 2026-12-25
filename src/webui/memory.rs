//! Web UI API for memory (see crate::memory): Settings → Personalization.

use super::*;
use crate::memory as mem;

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/memory", get(list).post(add).delete(clear))
        .route("/api/memory/settings", axum::routing::put(settings))
        .route("/api/memory/:id", axum::routing::patch(edit).delete(remove))
}

fn view() -> Value {
    let s = mem::load();
    let used = s.used_chars();
    json!({"enabled": s.enabled, "auto": s.auto, "items": s.items, "used": used, "max": mem::MAX_TOTAL_CHARS})
}

fn done<T>(r: anyhow::Result<T>) -> Response {
    match r {
        Ok(_) => Json(view()).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn list() -> Response {
    // A damaged file would look like an empty memory.
    if let Err(e) = mem::read() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    Json(view()).into_response()
}

#[derive(Deserialize)]
struct TextBody {
    text: String,
}

async fn add(Json(b): Json<TextBody>) -> Response {
    done(mem::add(&b.text, "user"))
}

async fn edit(UrlPath(id): UrlPath<String>, Json(b): Json<TextBody>) -> Response {
    done(mem::edit(&id, &b.text))
}

async fn remove(UrlPath(id): UrlPath<String>) -> Response {
    done(mem::remove(&id))
}

async fn clear() -> Response {
    done(mem::update(|s| {
        s.items.clear();
        Ok(())
    }))
}

#[derive(Deserialize)]
struct SettingsBody {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    auto: Option<bool>,
}

async fn settings(Json(b): Json<SettingsBody>) -> Response {
    done(mem::update(|s| {
        if let Some(e) = b.enabled {
            s.enabled = e;
        }
        if let Some(a) = b.auto {
            s.auto = a;
        }
        Ok(())
    }))
}
