//! Web UI API for backup and restore (see crate::backup): Settings → Account.

use super::*;
use std::sync::atomic::Ordering;

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/backup", get(download))
        .route("/api/restore", post(upload).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024 * 1024)))
}

#[derive(Deserialize)]
struct BackupQuery {
    /// Include API keys and tokens.
    #[serde(default)]
    secrets: Option<String>,
}

async fn download(Query(q): Query<BackupQuery>) -> Response {
    let secrets = matches!(q.secrets.as_deref(), Some("1" | "true"));
    let pack = move || {
        crate::activity::flush();
        crate::backup::create(secrets)
    };
    match tokio::task::spawn_blocking(pack).await {
        Ok(Ok((bytes, _))) => {
            let name = format!("noesys-backup-{}.zip", chrono::Local::now().format("%Y-%m-%d-%H%M"));
            (
                [
                    (axum::http::header::CONTENT_TYPE, "application/zip".to_string()),
                    (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn upload(State(st): State<Shared>, body: axum::body::Bytes) -> Response {
    // Held until the files are in place, so no chat is loaded or saved meanwhile.
    let mut chats = st.chats.lock().await;
    if chats.values().any(|c| c.busy.load(Ordering::SeqCst)) {
        return err(StatusCode::CONFLICT, "a chat is still working; stop it or wait, then restore");
    }
    // Chats open in memory would write their old state back: forget them.
    for (_, h) in chats.drain() {
        h.deleted.store(true, Ordering::SeqCst);
    }
    let data = body.to_vec();
    let restore = move || {
        crate::activity::flush();
        let done = crate::backup::restore(&data);
        crate::browser::store::read_again();
        done
    };
    let result = tokio::task::spawn_blocking(restore).await;
    sessions::recheck();
    drop(chats);
    let (sum, safety) = match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            // It may have stopped half-way: go by what is on disk now.
            let _ = st.reload().await;
            crate::mcp::sync(&st.config().env);
            return err(StatusCode::BAD_REQUEST, format!("{e:#}"));
        }
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut warning = None;
    if let Err(e) = st.reload().await {
        warning = Some(without_quotes(format!("restored, but the configuration has a problem: {e:#}")));
    }
    crate::mcp::sync(&st.config().env);
    Json(json!({
        "chats": sum.chats,
        "images": sum.images,
        "files": sum.files,
        "bytes": sum.bytes,
        "previous": safety.display().to_string(),
        "warning": warning,
    }))
    .into_response()
}
