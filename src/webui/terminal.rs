//! Web UI API for the user's terminals (crate::terminal): one stream for what a page shows, and
//! short requests for what is typed.

use super::*;
use crate::terminal::{self, screen::Seen};
use tokio_stream::wrappers::ReceiverStream;

/// What follows within this time comes along, so that a page doesn't draw half of a picture.
const TOGETHER: Duration = Duration::from_millis(6);

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/terminal", get(start).post(open))
        .route("/api/terminal/live", get(live))
        .route("/api/terminal/:id", axum::routing::delete(close))
        .route("/api/terminal/:id/input", post(input))
        .route("/api/terminal/:id/size", post(size))
}

fn there(id: u32) -> Result<Arc<terminal::Terminal>, Response> {
    terminal::get(id).ok_or_else(|| err(StatusCode::NOT_FOUND, "this terminal is closed"))
}

async fn start() -> Response {
    Json(json!({"shells": terminal::shells(), "list": terminal::list()})).into_response()
}

#[derive(Deserialize)]
struct OpenBody {
    #[serde(default)]
    shell: String,
    #[serde(default)]
    folder: String,
    #[serde(flatten)]
    size: SizeBody,
}

#[derive(Deserialize)]
struct SizeBody {
    cols: usize,
    rows: usize,
    #[serde(default)]
    light: bool,
}

async fn open(State(st): State<Shared>, Json(b): Json<OpenBody>) -> Response {
    let folder = if b.folder.trim().is_empty() { st.cwd.clone() } else { PathBuf::from(b.folder.trim()) };
    let done = tokio::task::spawn_blocking(move || terminal::open(&b.shell, &folder, b.size.cols, b.size.rows, b.size.light)).await;
    match done {
        Ok(Ok(id)) => Json(json!({"id": id})).into_response(),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Which terminal a page shows, and what it has of it from an earlier stream.
#[derive(Deserialize)]
struct LiveQuery {
    id: Option<u32>,
    #[serde(default)]
    born: u64,
    #[serde(default)]
    main: u64,
    #[serde(default)]
    full: u64,
}

/// The list of all terminals, and what one of them shows: first all that the page hasn't yet, then
/// what changes.
async fn live(Query(q): Query<LiveQuery>) -> Response {
    // One at a time: a page that is slow gets fewer pictures, not old ones.
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(1);
    tokio::spawn(async move {
        let (mut news, shown) = (terminal::news(), q.id.and_then(terminal::get));
        let (mut seen, mut listed) = (Seen::default(), Value::Null);
        if shown.as_ref().is_some_and(|t| t.born == q.born) {
            (seen.main, seen.full) = (q.main, q.full);
        }
        loop {
            news.borrow_and_update();
            let (mut frame, list) = (json!({}), terminal::list());
            if list != listed {
                frame["list"] = list.clone();
                listed = list;
            }
            let (screen, held) = shown.as_ref().map_or((None, false), |t| t.frame(&mut seen));
            if let Some(screen) = screen {
                frame["screen"] = screen;
            }
            let mut pause = TOGETHER;
            if frame.as_object().is_some_and(|f| !f.is_empty()) {
                let frame = frame.to_string();
                // A page needs time to draw much. Pictures that it can't keep up with would wait on the
                // way to it, and Ctrl+C would seem to do nothing.
                pause += Duration::from_micros(frame.len() as u64 / 2);
                if tx.send(frame).await.is_err() {
                    return;
                }
            }
            if !held {
                tokio::select! {
                    r = news.changed() => if r.is_err() { return },
                    _ = tx.closed() => return,
                }
            }
            tokio::time::sleep(pause).await;
        }
    });
    let stream = ReceiverStream::new(rx).map(|f| Ok::<_, Infallible>(SseEvent::default().data(f)));
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

#[derive(Deserialize)]
struct InputBody {
    text: String,
}

async fn input(UrlPath(id): UrlPath<u32>, Json(b): Json<InputBody>) -> Response {
    let t = match there(id) {
        Ok(t) => t,
        Err(r) => return r,
    };
    // A program that doesn't read lets this wait.
    match tokio::task::spawn_blocking(move || t.write(&b.text)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => err(StatusCode::GONE, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn size(UrlPath(id): UrlPath<u32>, Json(b): Json<SizeBody>) -> Response {
    there(id).map_or_else(|r| r, |t| {
        t.resize(b.cols, b.rows, b.light);
        StatusCode::NO_CONTENT.into_response()
    })
}

async fn close(UrlPath(id): UrlPath<u32>) -> Response {
    terminal::close(id);
    StatusCode::NO_CONTENT.into_response()
}
