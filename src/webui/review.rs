//! Web UI API to look through what a chat changed: keep or undo each part, and commit.

use super::*;
use crate::changes::review::{self, Seen, Step};
use crate::changes::TurnMark;
use crate::git;

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new().route("/api/chats/:id/review", get(look).post(decide)).route("/api/chats/:id/commit", axum::routing::post(commit))
}

/// Off the server's own threads: this reads files and waits for Git.
async fn apart<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")))
}

fn listed(id: &str, turns: &[TurnMark], cwd: &std::path::Path) -> Value {
    let (repo, problem) = match git::open(cwd) {
        Ok(r) => (r, None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let files = review::list(&changes::chat_dir(id), turns, cwd, repo.as_ref());
    let git = repo.map(|r| {
        let mine = files.iter().filter(|f| f.commit).count();
        json!({"branch": git_branch(cwd), "others": r.dirty_count().saturating_sub(mine)})
    });
    json!({"files": files, "git": git, "problem": problem})
}

async fn look(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let h = tri!(get_chat(&st, &id).await);
    let cwd = PathBuf::from(&h.meta.lock().unwrap().cwd);
    let turns = match h.agent.try_lock() {
        Ok(a) => a.turns.clone(),
        // A reply is running: the ones before it.
        Err(_) => read_chat(&id).map(|f| f.turns).unwrap_or_default(),
    };
    Json(tri!(apart(move || listed(&id, &turns, &cwd)).await)).into_response()
}

#[derive(Deserialize)]
struct DecideBody {
    step: Step,
    files: Vec<Seen>,
    /// Which part of the file; None: all of it.
    part: Option<usize>,
}

async fn decide(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<DecideBody>) -> Response {
    if b.part.is_some() && b.files.len() != 1 {
        return err(StatusCode::BAD_REQUEST, "a part belongs to one file");
    }
    let h = tri!(get_chat(&st, &id).await);
    // Held until the files are in place: no reply may start meanwhile.
    let agent = match h.agent.try_lock() {
        Ok(a) if !h.busy.load(Ordering::SeqCst) => a,
        _ => return err(StatusCode::CONFLICT, "wait for the current reply to finish"),
    };
    let (turns, cwd) = (agent.turns.clone(), agent.ctx.cwd.clone());
    let work = move || {
        // Without Git, or when it fails, the files can still be compared.
        let repo = git::open(&cwd).ok().flatten();
        let (written, result) = review::decide(&changes::chat_dir(&id), &turns, repo.as_ref(), &b.files, b.part, b.step);
        (written, result.map(|_| listed(&id, &turns, &cwd)))
    };
    let (written, result) = tri!(apart(work).await);
    // The model must look at these files again before it edits them.
    agent.ctx.read_files.lock().unwrap().retain(|p, _| !written.contains(&permissions::real_path(p)));
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct CommitBody {
    files: Vec<Seen>,
    message: String,
}

async fn commit(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<CommitBody>) -> Response {
    let message = b.message.trim().to_string();
    if message.is_empty() {
        return err(StatusCode::BAD_REQUEST, "write what the commit does");
    }
    if message.chars().count() > 10_000 || message.contains('\0') {
        return err(StatusCode::BAD_REQUEST, "this message is too long for a commit");
    }
    let h = tri!(get_chat(&st, &id).await);
    let agent = match h.agent.try_lock() {
        Ok(a) if !h.busy.load(Ordering::SeqCst) => a,
        _ => return err(StatusCode::CONFLICT, "wait for the current reply to finish"),
    };
    let (turns, cwd) = (agent.turns.clone(), agent.ctx.cwd.clone());
    let work = move || {
        let repo = git::open(&cwd)?.ok_or_else(|| anyhow::anyhow!("this folder is not in a Git repository"))?;
        let done = review::commit(&changes::chat_dir(&id), &turns, &repo, &b.files, &message)?;
        let mut v = listed(&id, &turns, &cwd);
        v["commit"] = json!(done);
        Ok::<_, anyhow::Error>(v)
    };
    match tri!(apart(work).await) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}
