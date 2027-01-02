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
    fn new(now: i64) -> Self {
        Project {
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
        }
    }

    fn knowledge_chars(&self) -> usize {
        self.files.iter().map(|f| f.chars).sum()
    }
}

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/projects", get(list).post(create))
        .route("/api/projects/:id", get(view).patch(patch).delete(remove))
        .route("/api/projects-trash", get(trash::list))
        .route("/api/projects-trash/:id", post(trash::restore).delete(trash::forget))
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

/// (id, name) of every project, the last changed first.
pub fn names() -> Vec<(String, String)> {
    let mut all = all();
    all.sort_by_key(|p| std::cmp::Reverse(p.updated)); // a long list is cut
    all.into_iter().map(|p| (p.id, p.name)).collect()
}

/// The project of a folder: in Code every folder is one, made when it is first worked in.
/// One that the user set up for this folder counts, and comes back out of the archive.
/// None only when it can't be saved.
pub fn of_folder(cwd: &str) -> Option<String> {
    if cwd.trim().is_empty() {
        return None;
    }
    let _g = LOCK.lock().unwrap();
    let all = all();
    let real = |p: &str| {
        let p = permissions::folder_path(std::path::Path::new(p)).display().to_string();
        if cfg!(windows) { p.to_lowercase() } else { p }
    };
    let here = real(cwd);
    let same = all.iter().filter(|p| !p.cwd.is_empty() && real(&p.cwd) == here).min_by_key(|p| (p.archived, p.created, p.id.clone()));
    if let Some(p) = same {
        if p.archived {
            save(&Project { archived: false, ..p.clone() }).ok()?;
        }
        return Some(p.id.clone());
    }
    let now = now_ms();
    let p = Project { name: folder_name(cwd, &all), cwd: cwd.to_string(), ..Project::new(now) };
    save(&p).ok().map(|()| p.id)
}

/// A folder's name; with the folder it is in when a project is called that already.
fn folder_name(cwd: &str, all: &[Project]) -> String {
    let path = std::path::Path::new(cwd);
    let part = |p: Option<&std::path::Path>| p.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let name = part(Some(path)).unwrap_or_else(|| cwd.to_string());
    let name = match part(path.parent()).filter(|_| all.iter().any(|p| p.name.eq_ignore_ascii_case(&name))) {
        Some(parent) => format!("{name} ({parent})"),
        None => name,
    };
    clip_chars(&name, 100)
}

/// Give the code chats from before every folder was a project theirs.
pub fn adopt() {
    for c in chat_metas() {
        if c.mode == "chat" || c.archived || c.project.as_deref().is_some_and(|p| load(p).is_some()) {
            continue;
        }
        let path = chat_path(&c.id);
        let Some(mut file) = std::fs::read(&path).ok().and_then(|d| serde_json::from_slice::<Value>(&d).ok()) else { continue };
        if let Some(project) = of_folder(&c.cwd) {
            file["project"] = json!(project);
            let _ = config::write_file(&path, file.to_string());
            METAS.lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
        }
    }
}

/// Text added to the system prompt of every chat in the project.
pub fn context(id: &str) -> Option<String> {
    let p = load(id)?;
    // A folder that the user said nothing about: the model knows where it works.
    if !p.cwd.is_empty() && p.description.trim().is_empty() && p.instructions.trim().is_empty() && p.files.is_empty() {
        return None;
    }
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
    let mut p = Project::new(now_ms());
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

/// Put the project in the trash, with its knowledge and every chat in it.
async fn remove(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    tri!(load_or_404(&id));
    let start = std::time::Instant::now();
    // Replies that run end first, so that what they did so far is in the chat.
    let (mut loaded, ids) = loop {
        let loaded = st.chats.lock().await;
        let ids: Vec<String> = chat_metas().into_iter().filter(|c| c.project.as_deref() == Some(id.as_str())).map(|c| c.id).collect();
        let busy: Vec<_> = ids.iter().filter_map(|c| loaded.get(c)).filter(|h| h.busy.load(Ordering::SeqCst)).collect();
        if busy.is_empty() {
            break (loaded, ids);
        }
        if start.elapsed() > std::time::Duration::from_secs(15) {
            return err(StatusCode::CONFLICT, "a reply in this project is still running; stop it and try again");
        }
        busy.iter().for_each(|h| h.cancel.store(true, Ordering::Relaxed));
        drop(loaded);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    for cid in &ids {
        if let Some(h) = loaded.remove(cid) {
            h.let_go(cid);
        }
    }
    let _g = LOCK.lock().unwrap();
    match trash::put(&id, &ids) {
        Ok(()) => Json(json!({"ok": true, "chats": ids.len()})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not move the project to the trash: {e:#}")),
    }
}

/// Deleted projects: each is a folder in ~/.noesys/webui/trash, "<project id>_<when>", with
/// the project's own folder and its chats. So nothing else finds them until they are back.
pub mod trash {
    use super::*;
    use std::path::Path;

    fn dir() -> PathBuf {
        config::home_dir().join("webui").join("trash")
    }

    fn chat_files(entry: &Path) -> Vec<PathBuf> {
        let files = std::fs::read_dir(entry.join("chats")).into_iter().flatten().flatten().map(|e| e.path());
        files.filter(|p| p.extension().is_some_and(|e| e == "json")).collect()
    }

    fn entries() -> Vec<PathBuf> {
        std::fs::read_dir(dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("project").join("project.json").exists()).collect()
    }

    /// Call `f` with each chat in the trash.
    pub fn each_chat(mut f: impl FnMut(&str)) {
        for p in entries().iter().flat_map(|e| chat_files(e)) {
            if let Ok(d) = std::fs::read(&p) {
                f(&String::from_utf8_lossy(&d));
            }
        }
    }

    /// Move files, all or none.
    fn move_all(files: &[(PathBuf, PathBuf)]) -> std::io::Result<()> {
        for (k, (from, to)) in files.iter().enumerate() {
            if let Err(e) = std::fs::rename(from, to) {
                files[..k].iter().for_each(|(from, to)| drop(std::fs::rename(to, from)));
                return Err(e);
            }
        }
        Ok(())
    }

    /// With the project's LOCK held, and none of its chats in use.
    pub fn put(id: &str, chats: &[String]) -> anyhow::Result<()> {
        let entry = dir().join(format!("{id}_{}", now_ms()));
        let to = entry.join("chats");
        std::fs::create_dir_all(&to)?;
        let mut files: Vec<_> = chats.iter().map(|c| (chat_path(c), to.join(format!("{c}.json")))).collect();
        files.push((project_dir(id), entry.join("project")));
        sessions::delete_project(id, || move_all(&files)).inspect_err(|_| {
            // Only when they are empty.
            let _ = std::fs::remove_dir(&to);
            let _ = std::fs::remove_dir(&entry);
        })?;
        Ok(())
    }

    fn find(name: &str) -> Result<(PathBuf, Project), Response> {
        let entry = dir().join(name);
        let p = valid_id(name).then(|| std::fs::read(entry.join("project").join("project.json")).ok()).flatten();
        let p = p.and_then(|d| serde_json::from_slice(&d).ok());
        p.map(|p| (entry, p)).ok_or_else(|| err(StatusCode::NOT_FOUND, "this is not in the trash any more"))
    }

    pub async fn list() -> Response {
        let mut out: Vec<Value> = entries()
            .into_iter()
            .filter_map(|e| {
                let name = e.file_name()?.to_str()?.to_string();
                let (_, p) = find(&name).ok()?;
                let deleted: i64 = name.rsplit_once('_')?.1.parse().ok()?;
                Some(json!({"id": name, "name": p.name, "cwd": p.cwd, "files": p.files.len(), "chats": chat_files(&e).len(), "deleted": deleted}))
            })
            .collect();
        out.sort_by_key(|v| std::cmp::Reverse(v["deleted"].as_i64()));
        Json(out).into_response()
    }

    pub async fn restore(UrlPath(name): UrlPath<String>) -> Response {
        {
            let _g = LOCK.lock().unwrap();
            let (entry, p) = tri!(find(&name));
            let mut files = vec![(entry.join("project"), project_dir(&p.id))];
            files.extend(chat_files(&entry).into_iter().filter_map(|c| Some((c.clone(), chats_dir().join(c.file_name()?)))));
            // A backup may have brought them back.
            if files.iter().any(|(_, to)| to.exists()) {
                return err(StatusCode::CONFLICT, format!("\"{}\" or one of its chats is there already, so this copy can't be restored over it", p.name));
            }
            let _ = std::fs::create_dir_all(projects_dir());
            let _ = std::fs::create_dir_all(chats_dir());
            if let Err(e) = move_all(&files) {
                return err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not restore the project: {e}"));
            }
            let _ = std::fs::remove_dir_all(entry);
        }
        sessions::recheck();
        Json(json!({"ok": true})).into_response()
    }

    /// Delete it for good. Files in the user's folder are never touched.
    pub async fn forget(UrlPath(name): UrlPath<String>) -> Response {
        let _g = LOCK.lock().unwrap();
        let (entry, p) = tri!(find(&name));
        let chats = chat_files(&entry);
        let images = chats.iter().filter_map(|c| std::fs::read(c).ok()).flat_map(|d| crate::images::referenced(&String::from_utf8_lossy(&d))).collect();
        if let Err(e) = std::fs::remove_dir_all(&entry) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("could not delete the project: {e}"));
        }
        delete_unused_images(images);
        if load(&p.id).is_none() {
            chats.iter().filter_map(|c| c.file_stem()?.to_str()).for_each(changes::forget);
            // Its tasks stay. If the planner can't be changed now, they show no project all the same.
            let _ = crate::planner::leave_project(&p.id);
        }
        Json(json!({"ok": true})).into_response()
    }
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
    use super::*;

    #[test]
    fn folders_with_the_same_name_are_told_apart() {
        let named = |name: &str| Project { name: name.into(), ..Project::new(0) };
        assert_eq!(folder_name("/work/shop/web", &[]), "web");
        assert_eq!(folder_name("/work/shop/web", &[named("Web")]), "web (shop)");
        assert_eq!(folder_name("/", &[]), "/");
    }

    /// "noesys.invalid" is a name that no computer can have. To find that out takes seconds.
    #[cfg(windows)]
    #[test]
    fn a_project_on_another_computer_does_not_hold_up_the_others() {
        let far = Project { name: "Far".into(), cwd: r"\\?\UNC\noesys.invalid\docs\App".into(), ..Project::new(0) };
        save(&far).unwrap();
        let dir = std::env::temp_dir().join(crate::providers::new_id("noesys_test_near"));
        std::fs::create_dir_all(&dir).unwrap();
        let began = std::time::Instant::now();
        let near = of_folder(&dir.display().to_string()).unwrap();
        assert_eq!(of_folder(&dir.join(".").display().to_string()).unwrap(), near);
        assert_eq!(of_folder(r"\\NOESYS.invalid\docs\app").unwrap(), far.id);
        assert!(near != far.id && began.elapsed() < std::time::Duration::from_secs(2), "{:?}", began.elapsed());
        for d in [project_dir(&near), project_dir(&far.id), dir] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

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
