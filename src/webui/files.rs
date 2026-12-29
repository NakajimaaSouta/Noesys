//! Web UI API for `@` in the message box: the files and folders of a chat's folder.

use super::*;
use std::path::Path;
use std::time::Instant;

/// More than anybody looks through.
const SHOWN: usize = 12;
/// How long a list counts. While somebody types, it is asked for with every letter.
const FRESH: Duration = Duration::from_secs(10);

/// The folder that was listed last, when, and what is in it.
static LAST: Mutex<Option<(PathBuf, Instant, Arc<Vec<String>>)>> = Mutex::new(None);

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new().route("/api/files", get(find))
}

#[derive(Deserialize)]
struct Wanted {
    path: String,
    /// What was typed after the `@`.
    #[serde(default)]
    q: String,
}

async fn find(State(st): State<Shared>, Query(w): Query<Wanted>) -> Response {
    let folder = st.cwd.join(expand_home(w.path.trim()));
    let files = tokio::task::spawn_blocking(move || best(&listed(&folder), &w.q)).await.unwrap_or_default();
    Json(json!({"files": files})).into_response()
}

fn listed(folder: &Path) -> Arc<Vec<String>> {
    let last = || LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, files)) = last().as_ref().filter(|(of, at, _)| of == folder && at.elapsed() < FRESH) {
        return files.clone();
    }
    let files = Arc::new(tools::listing(folder));
    *last() = Some((folder.to_path_buf(), Instant::now(), files.clone()));
    files
}

/// Those that fit `q`, the best first: its name counts more than the folders it is in.
fn best(files: &[String], q: &str) -> Vec<String> {
    let q = q.replace('\\', "/").to_lowercase();
    let mut found: Vec<(usize, usize, &String)> = files
        .iter()
        .filter_map(|file| {
            let path = file.to_lowercase();
            let whole = path.trim_end_matches('/');
            let name = whole.rsplit('/').next().unwrap_or(whole);
            let rank = match () {
                _ if q.is_empty() => whole.matches('/').count(),
                // This folder is there already: what is in it is wanted now.
                _ if q.ends_with('/') && path == q => return None,
                _ if name == q => 0,
                _ if name.starts_with(&q) || path.starts_with(&q) => 1,
                _ if name.contains(&q) => 2,
                _ if path.contains(&q) => 3,
                _ => return None,
            };
            Some((rank, path.len(), file))
        })
        .collect();
    found.sort();
    found.into_iter().take(SHOWN).map(|(_, _, file)| file.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_that_is_meant_comes_first() {
        let files: Vec<String> = ["src/", "src/webui/", "README.md", "src/main.rs", "src/webui/app.js", "docs/main/notes.md", "tests/app.test.js"].map(String::from).into();
        for (q, first) in [
            ("", vec!["src/", "README.md"]),
            ("main", vec!["src/main.rs", "docs/main/notes.md"]),
            ("READ", vec!["README.md"]),
            ("readme.md", vec!["README.md"]),
            ("app", vec!["src/webui/app.js", "tests/app.test.js"]),
            ("src/", vec!["src/webui/", "src/main.rs", "src/webui/app.js"]),
            ("src\\w", vec!["src/webui/", "src/webui/app.js"]),
            ("nothing", vec![]),
        ] {
            assert!(best(&files, q).starts_with(&first.iter().map(|f| f.to_string()).collect::<Vec<_>>()), "{q}: {:?}", best(&files, q));
        }
        assert!(best(&files, "nothing").is_empty());
    }
}
