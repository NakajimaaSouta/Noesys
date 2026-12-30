//! Projects, like Claude's: a named group of chats that share instructions,
//! knowledge files and defaults for new chats (working folder, model, mode).
//! Stored in ~/.noesys/webui/projects/<id>/project.json, with the knowledge
//! files next to it in files/.

use super::*;

/// Knowledge is sent with every message of a project chat, so it is capped
/// (about 50k tokens), like Claude's "project capacity".
pub const CAPACITY_CHARS: usize = 200_000;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_INSTRUCTIONS: usize = 50_000;

/// Serialises read-modify-write of project files.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize)]
pub struct KnowledgeFile {
    pub name: String,
    pub chars: usize,
    pub added: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    /// Defaults for new chats in the project; empty = the usual default.
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub mode: String,
    pub created: i64,
    pub updated: i64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub files: Vec<KnowledgeFile>,
}

impl Project {
    fn knowledge_chars(&self) -> usize {
        self.files.iter().map(|f| f.chars).sum()
    }
}

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/projects", get(list).post(create))
        .route("/api/projects/:id", get(view).patch(patch).delete(remove))
        .route("/api/projects/:id/files", post(add_file).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)))
        .route("/api/projects/:id/files/:name", get(read_file).delete(delete_file))
}

// ---------------------------------------------------------------- storage

fn projects_dir() -> PathBuf {
    config::home_dir().join("webui").join("projects")
}

pub fn project_dir(id: &str) -> PathBuf {
    projects_dir().join(id)
}

pub fn load(id: &str) -> Option<Project> {
    if !valid_id(id) {
        return None;
    }
    let data = std::fs::read(project_dir(id).join("project.json")).ok()?;
    serde_json::from_slice(&data).ok()
}

fn save(p: &Project) -> anyhow::Result<()> {
    config::write_file(&project_dir(&p.id).join("project.json"), serde_json::to_vec_pretty(p)?)
}

/// A plain file name: no folders, no hidden files, nothing Windows rejects.
fn valid_file_name(n: &str) -> bool {
    let n = n.trim();
    !n.is_empty()
        && n.len() <= 120
        && !n.starts_with('.')
        && !n.ends_with('.')
        && !n.chars().any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
}

pub fn load_or_404(id: &str) -> Result<Project, Response> {
    load(id).ok_or_else(|| err(StatusCode::NOT_FOUND, "project not found"))
}

/// Every project, archived ones too.
fn all() -> Vec<Project> {
    let Ok(rd) = std::fs::read_dir(projects_dir()) else { return Vec::new() };
    rd.flatten().filter_map(|e| e.file_name().to_str().and_then(load)).collect()
}

/// (id, name) of every project.
pub fn names() -> Vec<(String, String)> {
    all().into_iter().map(|p| (p.id, p.name)).collect()
}

/// Text added to the system prompt of every chat in the project.
pub fn context(id: &str) -> Option<String> {
    let p = load(id)?;
    let mut s = format!("# Project: {}\nThis conversation belongs to the user's project \"{}\".\n", p.name, p.name);
    if !p.description.trim().is_empty() {
        s.push_str(&format!("Project description: {}\n", p.description.trim()));
    }
    if !p.instructions.trim().is_empty() {
        s.push_str("\n## Project instructions\n");
        s.push_str(p.instructions.trim());
        s.push('\n');
    }
    if !p.files.is_empty() {
        s.push_str("\n## Project knowledge\nThe user added these documents to the project. Use them when they are relevant and say which one you rely on.\n");
        let mut budget = CAPACITY_CHARS;
        for f in &p.files {
            let Ok(text) = std::fs::read_to_string(project_dir(id).join("files").join(&f.name)) else { continue };
            let text: String = text.chars().take(budget).collect();
            budget = budget.saturating_sub(text.chars().count());
            s.push_str(&format!("\n<document name=\"{}\">\n{}\n</document>\n", f.name.replace('"', "'"), text.trim_end()));
            if budget == 0 {
                break;
            }
        }
    }
    Some(s)
}

/// Chats per project (active ones), from the saved chat files.
fn chat_counts() -> std::collections::HashMap<String, usize> {
    let mut m = std::collections::HashMap::new();
    for c in chat_metas() {
        if let (Some(p), false) = (c.project, c.archived) {
            *m.entry(p).or_insert(0) += 1;
        }
    }
    m
}

// ---------------------------------------------------------------- handlers

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    archived: bool,
}

async fn list(Query(q): Query<ListQuery>) -> Response {
    let counts = chat_counts();
    let mut out: Vec<Project> = all().into_iter().filter(|p| p.archived == q.archived).collect();
    out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.updated.cmp(&a.updated)));
    let list: Vec<Value> = out
        .into_iter()
        .map(|p| {
            let (chars, chats) = (p.knowledge_chars(), counts.get(&p.id).copied().unwrap_or(0));
            let mut v = serde_json::to_value(&p).unwrap_or(Value::Null);
            v["knowledge_chars"] = json!(chars);
            v["chat_count"] = json!(chats);
            v
        })
        .collect();
    Json(list).into_response()
}

#[derive(Deserialize, Default)]
struct ProjectBody {
    name: Option<String>,
    description: Option<String>,
    instructions: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    pinned: Option<bool>,
    archived: Option<bool>,
}

/// Check the editable fields and apply them to `p`.
fn apply(st: &Shared, p: &mut Project, b: ProjectBody) -> Result<(), Response> {
    if let Some(n) = b.name {
        let n = n.trim();
        if n.is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "the project needs a name"));
        }
        p.name = clip_chars(n, 100);
    }
    if let Some(d) = b.description {
        p.description = clip_chars(d.trim(), 2000);
    }
    if let Some(i) = b.instructions {
        if i.chars().count() > MAX_INSTRUCTIONS {
            return Err(err(StatusCode::BAD_REQUEST, format!("instructions are limited to {MAX_INSTRUCTIONS} characters")));
        }
        p.instructions = i;
    }
    if let Some(c) = b.cwd {
        p.cwd = if c.trim().is_empty() { String::new() } else { check_dir(&c)? };
    }
    if let Some(m) = b.model {
        let m = m.trim().to_string();
        if !m.is_empty() {
            st.router().canonical(&m).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        }
        p.model = m;
    }
    if let Some(m) = b.mode {
        p.mode = match m.as_str() {
            "agent" | "chat" => m,
            "" => String::new(),
            _ => return Err(err(StatusCode::BAD_REQUEST, "mode must be agent or chat")),
        };
    }
    if let Some(x) = b.pinned {
        p.pinned = x;
    }
    if let Some(x) = b.archived {
        p.archived = x;
    }
    Ok(())
}

async fn create(State(st): State<Shared>, Json(b): Json<ProjectBody>) -> Response {
    if b.name.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return err(StatusCode::BAD_REQUEST, "the project needs a name");
    }
    let now = now_ms();
    let mut p = Project {
        id: crate::providers::new_id("p"),
        name: String::new(),
        description: String::new(),
        instructions: String::new(),
        cwd: String::new(),
        model: String::new(),
        mode: String::new(),
        created: now,
        updated: now,
        pinned: false,
        archived: false,
        files: Vec::new(),
    };
    tri!(apply(&st, &mut p, b));
    let _g = LOCK.lock().unwrap();
    if let Err(e) = save(&p) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(p).into_response()
}

async fn view(UrlPath(id): UrlPath<String>) -> Response {
    let p = tri!(load_or_404(&id));
    let mut chats: Vec<ChatMeta> = chat_metas().into_iter().filter(|c| c.project.as_deref() == Some(id.as_str()) && !c.archived).collect();
    chats.sort_by_key(|c| std::cmp::Reverse(c.updated));
    Json(json!({"project": p, "chats": chats, "knowledge_chars": p.knowledge_chars(), "capacity": CAPACITY_CHARS})).into_response()
}

async fn patch(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<ProjectBody>) -> Response {
    let _g = LOCK.lock().unwrap();
    let mut p = tri!(load_or_404(&id));
    let folder = p.cwd.clone();
    tri!(apply(&st, &mut p, b));
    p.updated = now_ms();
    if let Err(e) = save(&p) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if p.archived {
        sessions::archived(&id);
    }
    if p.cwd != folder {
        sessions::moved(&id, &folder, &p.cwd);
    }
    Json(p).into_response()
}

/// Delete the project, its knowledge and every chat in it (as Claude does).
async fn remove(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    tri!(load_or_404(&id));
    let mut ids = Vec::new();
    each_chat_file(|_, data| {
        if let Ok(c) = serde_json::from_slice::<ChatMeta>(data) {
            if c.project.as_deref() == Some(id.as_str()) {
                ids.push(c.id);
            }
        }
    });
    let mut images = Vec::new();
    {
        let mut loaded = st.chats.lock().await;
        for cid in &ids {
            if let Ok(d) = std::fs::read(chat_path(cid)) {
                images.extend(crate::images::referenced(&String::from_utf8_lossy(&d)));
            }
            match loaded.remove(cid) {
                Some(h) => h.erase(cid),
                None => {
                    let _ = std::fs::remove_file(chat_path(cid));
                    changes::forget(cid);
                }
            }
        }
    }
    delete_unused_images(images);
    let _g = LOCK.lock().unwrap();
    if let Err(e) = sessions::delete_project(&id, || std::fs::remove_dir_all(project_dir(&id))) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not delete the project: {e}"));
    }
    // Its tasks stay. If the planner can't be changed now, they show no project all the same.
    let _ = crate::planner::leave_project(&id);
    Json(json!({"ok": true, "deleted_chats": ids.len()})).into_response()
}

#[derive(Deserialize)]
struct FileBody {
    name: String,
    text: String,
}

async fn add_file(UrlPath(id): UrlPath<String>, Json(b): Json<FileBody>) -> Response {
    let name = b.name.trim().to_string();
    if !valid_file_name(&name) {
        return err(StatusCode::BAD_REQUEST, "use a plain file name (no folders or special characters)");
    }
    if b.text.len() > MAX_FILE_BYTES {
        return err(StatusCode::PAYLOAD_TOO_LARGE, format!("{name} is larger than 1 MB"));
    }
    if b.text.contains('\0') {
        return err(StatusCode::BAD_REQUEST, format!("{name} is not a text file"));
    }
    let _g = LOCK.lock().unwrap();
    let mut p = tri!(load_or_404(&id));
    // Windows sees one file in README.md and readme.md, so it is one here too.
    let same = p.files.iter().find(|f| f.name == name).or_else(|| p.files.iter().find(|f| f.name.to_lowercase() == name.to_lowercase()));
    let name = same.map_or(name, |f| f.name.clone());
    let chars = b.text.chars().count();
    let others: usize = p.files.iter().filter(|f| f.name != name).map(|f| f.chars).sum();
    if others + chars > CAPACITY_CHARS {
        let pct = (others + chars) * 100 / CAPACITY_CHARS;
        return err(StatusCode::BAD_REQUEST, format!("adding {name} would fill {pct}% of the project's capacity; remove some knowledge first"));
    }
    if let Err(e) = config::write_file(&project_dir(&id).join("files").join(&name), &b.text) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    p.files.retain(|f| f.name != name);
    p.files.push(KnowledgeFile { name, chars, added: now_ms() });
    p.updated = now_ms();
    if let Err(e) = save(&p) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(json!({"project": p, "knowledge_chars": p.knowledge_chars(), "capacity": CAPACITY_CHARS})).into_response()
}

async fn read_file(UrlPath((id, name)): UrlPath<(String, String)>) -> Response {
    let p = tri!(load_or_404(&id));
    if !p.files.iter().any(|f| f.name == name) {
        return err(StatusCode::NOT_FOUND, "no such file");
    }
    match std::fs::read_to_string(project_dir(&id).join("files").join(&name)) {
        Ok(t) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], t).into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "no such file"),
    }
}

async fn delete_file(UrlPath((id, name)): UrlPath<(String, String)>) -> Response {
    let _g = LOCK.lock().unwrap();
    let mut p = tri!(load_or_404(&id));
    if !p.files.iter().any(|f| f.name == name) {
        return err(StatusCode::NOT_FOUND, "no such file");
    }
    let _ = std::fs::remove_file(project_dir(&id).join("files").join(&name));
    p.files.retain(|f| f.name != name);
    p.updated = now_ms();
    if let Err(e) = save(&p) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(json!({"project": p, "knowledge_chars": p.knowledge_chars(), "capacity": CAPACITY_CHARS})).into_response()
}

#[cfg(test)]
mod tests {
    use super::valid_file_name;

    #[test]
    fn file_names() {
        assert!(valid_file_name("notes.md"));
        assert!(valid_file_name("API spec v2.txt"));
        assert!(!valid_file_name("../x.md"));
        assert!(!valid_file_name("a/b.md"));
        assert!(!valid_file_name(".env"));
        assert!(!valid_file_name("con:"));
    }
}
