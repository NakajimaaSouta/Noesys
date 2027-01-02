//! Web UI API for the built-in browser: what it remembers, for the address field, the start
//! page and the history. The tabs themselves are asked for through the window (crate::browser).

use super::*;
use crate::browser::{address, store};
use std::collections::{HashMap, HashSet};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/browser", get(start))
        .route("/api/browser/find", get(find))
        .route("/api/browser/history", get(history).post(visit).delete(forget))
        .route("/api/browser/bookmarks", axum::routing::put(mark))
}

/// The pages, each with its site, and the icons of the sites.
fn with_icons<T: Serialize>(pages: &[T], url: impl Fn(&T) -> &str) -> (Vec<Value>, HashMap<String, String>) {
    let mut icons = HashMap::new();
    let list = pages.iter().map(|p| {
        let site = address::site(url(p)).unwrap_or_default();
        if !icons.contains_key(&site) {
            icons.extend(store::icon(url(p)).map(|i| (site.clone(), i)));
        }
        let mut page = json!(p);
        page["site"] = site.into();
        page
    });
    (list.collect(), icons)
}

/// What a new tab shows, and the search engines there are.
async fn start() -> Response {
    let (marks, icons) = with_icons(&store::bookmarks(), |b| &b.url);
    let marked: HashSet<String> = marks.iter().filter_map(|b| b["url"].as_str()).map(|u| store::plain(u).to_string()).collect();
    let often: Vec<_> = store::find("", 40).into_iter().filter(|v| v.count > 1 && !marked.contains(store::plain(&v.url))).take(8).collect();
    let (often, more) = with_icons(&often, |v| &v.url);
    let engines: Vec<_> = address::ENGINES.iter().map(|(id, name, _)| json!({"id": id, "name": name})).collect();
    let icons: HashMap<_, _> = icons.into_iter().chain(more).collect();
    Json(json!({"bookmarks": marks, "often": often, "icons": icons, "engines": engines})).into_response()
}

#[derive(Deserialize)]
struct FindQuery {
    #[serde(default)]
    text: String,
    #[serde(default)]
    most: Option<usize>,
}

/// What fits the text in the address field, and what Enter does with it.
async fn find(Query(q): Query<FindQuery>) -> Response {
    let (items, icons) = with_icons(&store::find(&q.text, q.most.unwrap_or(7).min(50)), |v| &v.url);
    // The file can be on a drive that takes its time.
    let opens = tokio::task::spawn_blocking(move || address::address(&q.text).map(|t| t.url)).await.unwrap_or_default();
    Json(json!({"items": items, "icons": icons, "opens": opens})).into_response()
}

async fn history(Query(q): Query<FindQuery>) -> Response {
    let (items, icons) = with_icons(&store::history(&q.text, q.most.unwrap_or(200).min(5000)), |v| &v.url);
    Json(json!({"items": items, "icons": icons})).into_response()
}

#[derive(Deserialize)]
struct VisitBody {
    url: String,
    #[serde(default)]
    title: String,
}

/// A page that was visited in a second window of the app.
async fn visit(Json(b): Json<VisitBody>) -> Response {
    store::visit(&b.url, &b.title);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct ForgetBody {
    /// One page.
    #[serde(default)]
    url: Option<String>,
    /// All pages since then, in milliseconds.
    #[serde(default)]
    since: Option<i64>,
}

async fn forget(Json(b): Json<ForgetBody>) -> Response {
    let since = match (&b.url, b.since) {
        (None, None) => return err(StatusCode::BAD_REQUEST, "say which page, or since when"),
        (_, since) => since.unwrap_or(0),
    };
    if let Err(e) = store::forget(b.url.as_deref(), since) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("the history could not be saved: {e:#}"));
    }
    if b.url.is_none() && since == 0 {
        store::forget_icons();
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct MarkBody {
    url: String,
    #[serde(default)]
    title: String,
    on: bool,
}

async fn mark(Json(b): Json<MarkBody>) -> Response {
    match store::mark(&b.url, &b.title, b.on) {
        Ok(all) => Json(json!({"bookmarks": all})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}
