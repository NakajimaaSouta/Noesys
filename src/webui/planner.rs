//! Web UI API for the planner (see crate::planner).

use super::*;
use crate::planner::{self, reminders, Access, Fields};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/planner", get(view))
        .route("/api/planner/settings", axum::routing::put(settings))
        .route("/api/planner/reminders/test", post(test_reminder))
        .route("/api/planner/tags", post(add_tag))
        .route("/api/planner/tags/:name", axum::routing::patch(edit_tag).delete(remove_tag))
        .route("/api/planner/items", post(add))
        .route("/api/planner/items/:id", axum::routing::patch(edit).delete(remove))
        .route("/api/planner/items/:id/restore", post(restore))
}

fn done<T: Serialize>(r: anyhow::Result<T>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn view() -> Response {
    match planner::read() {
        Ok(s) => {
            let (trash, items): (Vec<_>, Vec<_>) = s.items.into_iter().partition(|i| i.deleted.is_some());
            Json(json!({"access": s.access, "reminders": s.reminders, "can_remind": reminders::available(), "items": items, "trash": trash, "tags": s.tags, "colors": planner::COLORS})).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

fn known_project(f: &Fields) -> Result<(), Response> {
    match f.project.as_deref() {
        Some(p) if !p.is_empty() && projects::load(p).is_none() => Err(err(StatusCode::BAD_REQUEST, "project not found")),
        _ => Ok(()),
    }
}

async fn add(Json(f): Json<Fields>) -> Response {
    tri!(known_project(&f));
    done(planner::add(&f))
}

async fn edit(UrlPath(id): UrlPath<String>, Json(f): Json<Fields>) -> Response {
    tri!(known_project(&f));
    done(planner::edit(&id, &f))
}

#[derive(Deserialize)]
struct RemoveQuery {
    /// Delete something in the trash for good.
    #[serde(default)]
    forever: bool,
}

async fn remove(UrlPath(id): UrlPath<String>, Query(q): Query<RemoveQuery>) -> Response {
    if q.forever {
        return done(planner::forget(&id));
    }
    done(planner::trash(&id, true))
}

async fn restore(UrlPath(id): UrlPath<String>) -> Response {
    done(planner::trash(&id, false))
}

#[derive(Deserialize)]
struct TagBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

/// A tag can be on many items, so the answer is the whole planner.
async fn tagged(r: anyhow::Result<()>) -> Response {
    match r {
        Ok(()) => view().await,
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn add_tag(Json(b): Json<TagBody>) -> Response {
    tagged(planner::add_tag(b.name.as_deref().unwrap_or(""), b.color.as_deref())).await
}

async fn edit_tag(UrlPath(name): UrlPath<String>, Json(b): Json<TagBody>) -> Response {
    tagged(planner::edit_tag(&name, b.name.as_deref(), b.color.as_deref())).await
}

async fn remove_tag(UrlPath(name): UrlPath<String>) -> Response {
    tagged(planner::delete_tag(&name)).await
}

#[derive(Deserialize)]
struct SettingsBody {
    #[serde(default)]
    access: Option<Access>,
    #[serde(default)]
    reminders: Option<reminders::Settings>,
}

async fn settings(Json(b): Json<SettingsBody>) -> Response {
    done(planner::update(|s| {
        if let Some(r) = b.reminders {
            s.reminders = r.check()?;
        }
        s.access = b.access.unwrap_or(s.access);
        Ok(json!({"access": s.access, "reminders": s.reminders}))
    }))
}

async fn test_reminder() -> Response {
    done(tokio::task::spawn_blocking(reminders::test).await.unwrap_or_else(|e| Err(e.into())).map(|()| json!({"ok": true})))
}
