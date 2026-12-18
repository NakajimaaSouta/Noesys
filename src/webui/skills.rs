//! Web UI API for skills (see crate::skills): list them for the / menu and
//! the Skills settings tab, turn them on or off, and create, edit or delete
//! the ones in ~/.lumen/skills.

use super::*;
use crate::skills::{self as sk, SkillSettings};

const MAX_BODY: usize = 100_000;

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/skills", get(list).post(create))
        .route("/api/skills/settings", axum::routing::put(put_settings))
        .route("/api/skills/:name", get(view).put(update).delete(remove))
}

#[derive(Deserialize)]
struct CwdQuery {
    /// The chat's working folder: project skills come from there.
    #[serde(default)]
    cwd: Option<String>,
}

fn cwd_of(st: &Shared, q: &CwdQuery) -> PathBuf {
    q.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| st.cwd.clone())
}

async fn list(State(st): State<Shared>, Query(q): Query<CwdQuery>) -> Response {
    let cwd = cwd_of(&st, &q);
    let s = SkillSettings::load();
    Json(json!({
        "skills": sk::list(&cwd),
        "include_claude": s.include_claude,
        "user_dir": sk::user_dir().display().to_string(),
        "python_available": sk::python_available(),
    }))
    .into_response()
}

async fn view(State(st): State<Shared>, UrlPath(name): UrlPath<String>, Query(q): Query<CwdQuery>) -> Response {
    let Some(skill) = sk::find(&cwd_of(&st, &q), &name) else {
        return err(StatusCode::NOT_FOUND, "no such skill");
    };
    let text = std::fs::read_to_string(skill.dir.join("SKILL.md")).unwrap_or_default();
    let body = sk::parse(&text).body;
    let files: Vec<String> = std::fs::read_dir(&skill.dir)
        .map(|rd| {
            let mut v: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    if e.path().is_dir() { format!("{n}/") } else { n }
                })
                .filter(|n| n != "SKILL.md")
                .collect();
            v.sort();
            v
        })
        .unwrap_or_default();
    Json(json!({"skill": skill, "body": body, "files": files})).into_response()
}

#[derive(Deserialize)]
struct SkillBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    body: String,
}

fn check(b: &SkillBody) -> Result<(), Response> {
    if b.description.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "describe when the skill should be used"));
    }
    if b.description.chars().count() > 1024 {
        return Err(err(StatusCode::BAD_REQUEST, "keep the description under 1024 characters"));
    }
    if b.body.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "write the skill's instructions"));
    }
    if b.body.len() > MAX_BODY {
        return Err(err(StatusCode::BAD_REQUEST, "the instructions are too long (100 KB at most)"));
    }
    Ok(())
}

async fn create(Json(b): Json<SkillBody>) -> Response {
    let name = b.name.trim();
    if let Err(r) = check(&b) {
        return r;
    }
    match sk::save_user_skill(name, &b.description, &b.body, false) {
        Ok(_) => Json(json!({"ok": true, "name": name})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

/// The skill in ~/.lumen/skills with this name, if there is one.
fn user_skill(name: &str) -> Option<PathBuf> {
    let dir = sk::user_dir().join(name);
    (sk::valid_name(name) && dir.join("SKILL.md").is_file()).then_some(dir)
}

async fn update(UrlPath(name): UrlPath<String>, Json(b): Json<SkillBody>) -> Response {
    if user_skill(&name).is_none() {
        return err(StatusCode::NOT_FOUND, "only skills in ~/.lumen/skills can be edited here");
    }
    if let Err(r) = check(&b) {
        return r;
    }
    match sk::save_user_skill(&name, &b.description, &b.body, true) {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn remove(UrlPath(name): UrlPath<String>) -> Response {
    let Some(dir) = user_skill(&name) else {
        return err(StatusCode::NOT_FOUND, "only skills in ~/.lumen/skills can be deleted here");
    };
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let mut s = SkillSettings::load();
    s.disabled.retain(|n| n != &name);
    let _ = s.save();
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct SettingsBody {
    #[serde(default)]
    include_claude: Option<bool>,
    /// Turn one skill on or off.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn put_settings(Json(b): Json<SettingsBody>) -> Response {
    let mut s = SkillSettings::load();
    if let Some(c) = b.include_claude {
        s.include_claude = c;
    }
    if let (Some(n), Some(on)) = (b.name, b.enabled) {
        s.disabled.retain(|x| x != &n);
        if !on {
            s.disabled.push(n);
        }
    }
    match s.save() {
        Ok(()) => Json(json!({"ok": true, "include_claude": s.include_claude})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
