//! What each reply changed on disk, so the web UI can revert it.
//!
//! Before a file tool first touches a file in a reply, a copy is kept in
//! ~/.noesys/changes/<chat>/<reply>/; when the reply ends, a copy of the result
//! joins it. A revert only touches files that still look the way the reply left
//! them, so it never overwrites later work, and it can be undone the same way.
//! What commands and MCP tools change in the chat's folder is found by comparing the
//! folder before and after (see checkpoint.rs).

use crate::checkpoint::{Checkpoint, Found};
use crate::config;
use crate::permissions::real_path;
use crate::proof::{self, Change, Comparison, Proof};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Copies older than this are deleted when Noesys starts.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Ties a record to its place in the chat: the messages the reply spans.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnMark {
    pub id: String,
    /// Index of the user message it answers.
    pub start: usize,
    /// Index of its last message.
    pub end: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct FileChange {
    path: PathBuf,
    /// Names the copies: `<n>.before` and `<n>.after`.
    n: usize,
    /// Did the file exist before and after the reply?
    before: bool,
    after: bool,
    /// Folders the reply had to create for it.
    #[serde(default)]
    dirs: Vec<PathBuf>,
    #[serde(default)]
    reverted: bool,
    /// Changed by the reply being recorded, not only by one it replaces.
    #[serde(skip)]
    touched: bool,
    /// Until the reply ends, the `after` copy is the file as the reply found it.
    /// Otherwise it found the `before` copy.
    #[serde(skip)]
    continued: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Record {
    files: Vec<FileChange>,
    /// What shows that the changes work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<Proof>,
}

impl Record {
    fn contents(&self, dir: &Path) -> Result<Vec<Change>> {
        let change = |f: &FileChange| Ok(Change { path: f.path.clone(), before: f.content(dir, Side::Before)?, after: f.content(dir, Side::After)? });
        self.files.iter().map(change).collect()
    }
}

#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}

impl FileChange {
    fn copy(&self, dir: &Path, side: Side) -> PathBuf {
        dir.join(match side {
            Side::Before => format!("{}.before", self.n),
            Side::After => format!("{}.after", self.n),
        })
    }

    /// The file's content on that side of the reply; None when it didn't exist.
    fn content(&self, dir: &Path, side: Side) -> Result<Option<Vec<u8>>> {
        let existed = match side {
            Side::Before => self.before,
            Side::After => self.after,
        };
        if !existed {
            return Ok(None);
        }
        Ok(Some(std::fs::read(self.copy(dir, side)).context("the saved copy is missing")?))
    }
}

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Remove these folders, deepest first; one that holds anything stays.
fn remove_empty(mut dirs: Vec<PathBuf>) {
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
}

fn root() -> PathBuf {
    config::home_dir().join("changes")
}

/// Where a chat's records are.
pub fn chat_dir(chat: &str) -> PathBuf {
    root().join(chat)
}

/// Ids come from chat files, which can be imported: never let one name another folder.
fn turn_dir(chat_dir: &Path, turn: &str) -> Result<PathBuf> {
    if turn.is_empty() || !turn.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("bad reply id");
    }
    Ok(chat_dir.join(turn))
}

fn load(dir: &Path) -> Result<Record> {
    let data = std::fs::read(dir.join("record.json")).context("the copies for this reply are no longer kept")?;
    Ok(serde_json::from_slice(&data)?)
}

fn save(dir: &Path, r: &Record) -> Result<()> {
    let (path, tmp) = (dir.join("record.json"), dir.join("record.json.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(r)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

// ---------------------------------------------------------------- recording

/// Records the reply that is running.
pub struct Recorder {
    id: String,
    dir: PathBuf,
    files: Vec<FileChange>,
    /// The checks that ran, each with the files as it left them.
    runs: Vec<(proof::Run, State)>,
    /// What the last check that failed printed.
    failure: String,
    /// The folder before each command that hasn't been looked at since.
    running: Vec<Arc<Checkpoint>>,
    /// What can't be reverted.
    problems: Vec<String>,
    /// What `so_far` found out about each file, and the time and size that it had then.
    drafted: HashMap<PathBuf, (Stamp, Option<FileChange>)>,
    /// The chat's folder; empty when not told.
    pub root: PathBuf,
}

/// What the files touched so far look like; None for one that doesn't exist.
pub type State = Vec<(PathBuf, Option<u64>)>;

/// The time and size of a file; None for one that doesn't exist.
type Stamp = Option<(std::time::SystemTime, u64)>;

fn fingerprint(content: &Option<Vec<u8>>) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    content.as_ref().map(|c| {
        let mut h = DefaultHasher::new();
        c.hash(&mut h);
        h.finish()
    })
}

impl Recorder {
    pub fn new(chat_dir: &Path) -> Self {
        let id = crate::providers::new_id("t");
        Recorder {
            dir: chat_dir.join(&id),
            id,
            files: Vec::new(),
            runs: Vec::new(),
            failure: String::new(),
            running: Vec::new(),
            problems: Vec::new(),
            drafted: HashMap::new(),
            root: PathBuf::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn state(&self) -> State {
        self.files.iter().map(|f| (f.path.clone(), fingerprint(&read(&f.path).unwrap_or(None)))).collect()
    }

    /// A command ended that ran these checks; `before` is the state it started from.
    pub fn add_runs(&mut self, runs: Vec<proof::Run>, before: State, output: &str) {
        if runs.iter().any(|r| r.result == proof::Outcome::Failed) {
            self.failure = output.to_string();
        }
        let after = self.state();
        let changed_files = before != after;
        self.runs.extend(runs.into_iter().map(|r| (proof::Run { changed_files, ..r }, after.clone())));
    }

    /// This reply replaces earlier ones (regenerate, edit and resend): reverting
    /// it must also bring back what those changed. `turns` is oldest first.
    pub fn take_over(&mut self, chat_dir: &Path, turns: &[String]) -> Result<()> {
        for turn in turns {
            let from = turn_dir(chat_dir, turn)?;
            let Ok(record) = load(&from) else { continue };
            for old in record.files.into_iter().filter(|f| !f.reverted) {
                let (before, after) = (old.content(&from, Side::Before)?, old.content(&from, Side::After)?);
                let at = self.files.iter().position(|f| f.path == old.path);
                let mut f = match at {
                    // An unbroken chain of changes: the oldest state is the one to bring back.
                    Some(i) if self.files[i].content(&self.dir, Side::After)? == before => self.files[i].clone(),
                    // The first change, or the file was changed by someone else in between.
                    _ => {
                        let f = FileChange { n: at.unwrap_or(self.files.len()), ..old };
                        self.keep(&f, Side::Before, &before)?;
                        f
                    }
                };
                self.keep(&f, Side::After, &after)?;
                f.after = after.is_some();
                f.continued = true;
                match at {
                    Some(i) => self.files[i] = f,
                    None => self.files.push(f),
                }
            }
        }
        Ok(())
    }

    fn keep(&self, f: &FileChange, side: Side, content: &Option<Vec<u8>>) -> Result<()> {
        if let Some(bytes) = content {
            std::fs::create_dir_all(&self.dir)?;
            std::fs::write(f.copy(&self.dir, side), bytes)?;
        }
        Ok(())
    }

    /// Call before a tool writes to `path`.
    pub fn touch(&mut self, path: &Path) -> Result<()> {
        let path = real_path(path);
        if self.files.iter().any(|f| f.touched && f.path == path) {
            return Ok(()); // the state before the reply is what counts
        }
        let now = read(&path)?;
        let dirs = path.ancestors().skip(1).take_while(|d| !d.exists()).map(Path::to_path_buf).collect();
        self.record(path, now, dirs)
    }

    /// A command starts now, or an MCP tool.
    pub fn command_starts(&mut self, folder: Arc<Checkpoint>) {
        self.running.push(folder);
    }

    /// It ended and changed these files.
    pub fn command_ended(&mut self, folder: &Arc<Checkpoint>, found: Result<Found>) {
        self.running.retain(|c| !Arc::ptr_eq(c, folder));
        let found = match found {
            Ok(f) => f,
            Err(e) => return self.problem(format!("What a command changed can't be reverted: {e:#}")),
        };
        for c in found.changed {
            let shown = config::plain_path(&c.path);
            if let Err(e) = self.record(c.path, c.before, c.dirs) {
                self.problem(format!("{} can't be reverted: {e:#}", shown.display()));
            }
        }
        for lost in found.lost.chunk_by(|a, b| a.1 == b.1) {
            let mut names: Vec<_> = lost.iter().take(5).map(|(p, _)| config::plain_path(p).display().to_string()).collect();
            if lost.len() > names.len() {
                names.push(format!("{} more", lost.len() - names.len()));
            }
            self.problem(format!("A command changed files that can't be reverted, because {}: {}", lost[0].1, names.join(", ")));
        }
    }

    /// Look now at what stopped commands changed: nobody waited for their end.
    fn settle(&mut self) {
        for folder in std::mem::take(&mut self.running) {
            let found = folder.changes();
            self.command_ended(&folder, found);
        }
    }

    pub fn problem(&mut self, p: String) {
        if !self.problems.contains(&p) {
            self.problems.push(p);
        }
    }

    /// The reply changes `path`, which held `now` until then.
    fn record(&mut self, path: PathBuf, now: Option<Vec<u8>>, dirs: Vec<PathBuf>) -> Result<()> {
        let at = self.files.iter().position(|f| f.path == path);
        if at.is_some_and(|i| self.files[i].touched) {
            return Ok(());
        }
        if let Some(i) = at {
            if self.files[i].content(&self.dir, Side::After)? == now {
                self.files[i].touched = true;
                return Ok(());
            }
            // Changed since the replaced reply, so not by Noesys: start from here.
        }
        let f = FileChange {
            n: at.unwrap_or(self.files.len()),
            before: now.is_some(),
            after: false,
            dirs,
            reverted: false,
            touched: true,
            continued: false,
            path,
        };
        self.keep(&f, Side::Before, &now)?;
        match at {
            Some(i) => self.files[i] = f,
            None => self.files.push(f),
        }
        Ok(())
    }

    /// What shows so far that the running reply works, which ends with the words `said`,
    /// and what the last failed check printed. None when it has changed no code.
    pub fn evidence(&self, said: &str) -> Option<(Proof, String)> {
        let (mut changes, mut changed) = (Vec::new(), false);
        for f in &self.files {
            let now = read(&f.path).ok()?;
            changed |= f.touched && now != self.found(f).ok()?;
            let before = f.content(&self.dir, Side::Before).ok()?;
            if now != before {
                changes.push(Change { path: f.path.clone(), before, after: now });
            }
        }
        if !changed {
            return None;
        }
        Some((self.proof(changes, said)?, self.failure.clone()))
    }

    /// The file as the running reply found it.
    fn found(&self, f: &FileChange) -> Result<Option<Vec<u8>>> {
        f.content(&self.dir, if f.continued { Side::After } else { Side::Before })
    }

    /// Undo what the reply did so far, to start it over. Returns what couldn't be undone.
    pub fn rollback(&mut self) -> Vec<String> {
        self.settle();
        self.runs.clear();
        self.failure.clear();
        self.drafted.clear();
        let (mut problems, mut dirs) = (std::mem::take(&mut self.problems), Vec::new());
        for i in 0..self.files.len() {
            let f = &self.files[i];
            if !f.touched {
                continue;
            }
            let undo = || -> Result<bool> {
                let found = self.found(f)?;
                if read(&f.path)? != found {
                    match &found {
                        Some(bytes) => {
                            if let Some(parent) = f.path.parent() {
                                std::fs::create_dir_all(parent)?;
                            }
                            std::fs::write(&f.path, bytes)?
                        }
                        None => std::fs::remove_file(&f.path)?,
                    }
                }
                self.keep(f, Side::After, &found)?;
                Ok(found.is_some())
            };
            match undo() {
                Ok(exists) => {
                    let f = &mut self.files[i];
                    (f.after, f.continued, f.touched) = (exists, true, false);
                    if !exists {
                        dirs.extend(f.dirs.iter().cloned());
                    }
                }
                Err(e) => problems.push(format!("{} could not be put back: {e:#}", config::plain_path(&f.path).display())),
            }
        }
        remove_empty(dirs);
        problems
    }

    /// The reply has ended with the words `said`: its id when it changed anything,
    /// and what can't be reverted.
    pub fn finish(mut self, said: &str) -> (Option<String>, Vec<String>) {
        self.settle();
        let mut problems = std::mem::take(&mut self.problems);
        let mut files = Vec::new();
        for mut f in std::mem::take(&mut self.files) {
            match self.close(&mut f) {
                Ok(true) => files.push(f),
                Ok(false) => {}
                Err(e) => problems.push(format!("{} can't be reverted: {e:#}", config::plain_path(&f.path).display())),
            }
        }
        if !files.is_empty() {
            let mut record = Record { files, proof: None };
            record.proof = record.contents(&self.dir).ok().and_then(|c| self.proof(c, said));
            match save(&self.dir, &record) {
                Ok(()) => return (Some(self.id), problems),
                Err(e) => problems.push(format!("the file changes of this reply can't be reverted: {e:#}")),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        (None, problems)
    }

    /// Write the record as if the reply ended now, in case Noesys is closed before it does.
    /// The reply's id when it has changed anything so far.
    pub fn so_far(&mut self) -> Option<String> {
        let mut files = Vec::new();
        for f in &self.files {
            let stamp: Stamp = f.path.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len())));
            let known = self.drafted.get(&f.path).filter(|(then, _)| *then == stamp);
            let draft = known.map(|(_, draft)| draft.clone()).unwrap_or_else(|| {
                let mut f = f.clone();
                // The copy that `close` would replace still says how the reply found the
                // file. A revert will leave it alone, because it looks different now.
                f.touched &= !f.continued;
                self.close(&mut f).unwrap_or(false).then_some(f)
            });
            self.drafted.insert(f.path.clone(), (stamp, draft.clone()));
            files.extend(draft);
        }
        if files.is_empty() {
            return None;
        }
        save(&self.dir, &Record { files, proof: None }).ok()?;
        Some(self.id.clone())
    }

    fn proof(&self, mut changes: Vec<Change>, said: &str) -> Option<Proof> {
        let runs = self.checks(&changes);
        // A folder called tests above the chat's own says nothing about a file.
        for c in &mut changes {
            if let Ok(inside) = c.path.strip_prefix(&self.root) {
                c.path = inside.to_path_buf();
            }
        }
        Proof::new(runs, &changes, said)
    }

    /// The checks that ran. One is stale when a file looks different now.
    fn checks(&self, changes: &[Change]) -> Vec<proof::Run> {
        let now: State = changes.iter().map(|c| (c.path.clone(), fingerprint(&c.after))).collect();
        self.runs.iter().map(|(r, then)| proof::Run { stale: !now.iter().all(|f| then.contains(f)), ..r.clone() }).collect()
    }

    /// Keep the file as the reply leaves it. False when nothing changed in the end.
    fn close(&self, f: &mut FileChange) -> Result<bool> {
        let now = read(&f.path)?;
        if now == f.content(&self.dir, Side::Before)? {
            return Ok(false);
        }
        // Only an attempt that was undone changed it.
        if !f.touched && f.content(&self.dir, Side::After)? == f.content(&self.dir, Side::Before)? {
            return Ok(false);
        }
        // Left alone by this reply: keep what the replaced one left, so that a
        // change made since is not taken for Noesys's.
        if f.touched {
            self.keep(f, Side::After, &now)?;
            f.after = now.is_some();
        }
        Ok(true)
    }
}

// ---------------------------------------------------------------- reverting

/// One file of a revert, as shown to the user.
#[derive(Debug, Serialize)]
pub struct Step {
    pub path: String,
    /// "restore" (gets its other content), "create" or "delete".
    pub action: &'static str,
    /// Why the file is left alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

/// Relative to the chat's folder when inside it.
fn shown(path: &Path, cwd: &Path) -> String {
    let p = path.strip_prefix(real_path(cwd)).map(Path::to_path_buf).unwrap_or_else(|_| config::plain_path(path));
    p.display().to_string().replace('\\', "/")
}

/// Revert a reply's changes, or bring them back (`undo`). With `dry`, only say
/// what would happen.
pub fn revert(chat_dir: &Path, turn: &str, cwd: &Path, undo: bool, dry: bool) -> Result<Vec<Step>> {
    let dir = turn_dir(chat_dir, turn)?;
    let mut record = load(&dir)?;
    let mut steps = Vec::new();
    for f in record.files.iter_mut().filter(|f| f.reverted == undo) {
        let (from, to) = if undo { (Side::Before, Side::After) } else { (Side::After, Side::Before) };
        let mut run = || -> Result<(&'static str, Option<String>)> {
            let (expected, target, now) = (f.content(&dir, from)?, f.content(&dir, to)?, read(&f.path)?);
            let action = match (&target, &expected) {
                (None, _) => "delete",
                (_, None) => "create",
                _ => "restore",
            };
            if now != target && now != expected {
                return Ok((action, Some("changed since, left as it is".into())));
            }
            if dry {
                return Ok((action, None));
            }
            if now != target {
                match &target {
                    Some(bytes) => {
                        if let Some(parent) = f.path.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(&f.path, bytes)?;
                    }
                    None => std::fs::remove_file(&f.path)?,
                }
            }
            f.reverted = !undo;
            Ok((action, None))
        };
        let (action, skipped) = run().unwrap_or_else(|e| ("restore", Some(format!("{e:#}"))));
        steps.push(Step { path: shown(&f.path, cwd), action, skipped });
    }
    if !dry {
        if !undo {
            remove_empty(record.files.iter().filter(|f| f.reverted).flat_map(|f| f.dirs.iter().cloned()).collect());
        }
        save(&dir, &record)?;
    }
    Ok(steps)
}

/// The files of a reply, real paths.
pub fn paths(chat_dir: &Path, turn: &str) -> Vec<PathBuf> {
    let record = turn_dir(chat_dir, turn).and_then(|d| load(&d)).unwrap_or_default();
    record.files.into_iter().map(|f| f.path).collect()
}

#[derive(Debug, Serialize)]
pub struct ViewFile {
    pub path: String,
    /// "edited", "created" or "deleted".
    pub kind: &'static str,
    pub reverted: bool,
}

/// A reply's changes for the transcript.
#[derive(Debug, Serialize)]
pub struct View {
    pub id: String,
    pub files: Vec<ViewFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<ProofView>,
}

#[derive(Debug, Serialize)]
pub struct ProofView {
    pub status: &'static str,
    #[serde(flatten)]
    pub proof: Proof,
}

/// None when the copies are gone.
pub fn view(chat_dir: &Path, turn: &str, cwd: &Path) -> Option<View> {
    let record = load(&turn_dir(chat_dir, turn).ok()?).ok()?;
    let files = record
        .files
        .iter()
        .map(|f| ViewFile {
            path: shown(&f.path, cwd),
            kind: match (f.before, f.after) {
                (false, _) => "created",
                (_, false) => "deleted",
                _ => "edited",
            },
            reverted: f.reverted,
        })
        .collect();
    let proof = record.proof.map(|proof| ProofView { status: proof.status(), proof });
    Some(View { id: turn.to_string(), files, proof })
}

/// One file as the replies of a chat found it, against how they left it.
#[derive(Debug, Serialize)]
pub struct FileDiff {
    pub path: String,
    /// "edited", "created" or "deleted".
    pub kind: &'static str,
    /// Is it still there?
    pub exists: bool,
    pub added: usize,
    pub removed: usize,
    /// A unified diff; empty when there are no lines to compare.
    pub diff: String,
    /// Why there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// What the replies of a chat changed, all together. Reverted changes are left out.
pub fn diff(chat_dir: &Path, turns: &[TurnMark], cwd: &Path) -> Vec<FileDiff> {
    type Content = Option<Vec<u8>>;
    let mut files: Vec<(PathBuf, Content, Content)> = Vec::new();
    for t in turns {
        let Ok(dir) = turn_dir(chat_dir, &t.id) else { continue };
        let Ok(record) = load(&dir) else { continue };
        for f in record.files.iter().filter(|f| !f.reverted) {
            let (Ok(before), Ok(after)) = (f.content(&dir, Side::Before), f.content(&dir, Side::After)) else { continue };
            match files.iter_mut().find(|(p, ..)| *p == f.path) {
                Some((_, _, last)) => *last = after,
                None => files.push((f.path.clone(), before, after)),
            }
        }
    }
    files.retain(|(_, before, after)| before != after);
    let show = |(path, before, after): (PathBuf, Content, Content)| {
        let kind = match (&before, &after) {
            (None, _) => "created",
            (_, None) => "deleted",
            _ => "edited",
        };
        let (old, new) = (before.unwrap_or_default(), after.unwrap_or_default());
        let d = match (std::str::from_utf8(&old), std::str::from_utf8(&new)) {
            (Ok(a), Ok(b)) if !old.contains(&0) && !new.contains(&0) => Some(crate::diff::diff(a, b)),
            _ => None,
        };
        let note = match &d {
            None => Some("Not a text file."),
            Some(d) if d.added + d.removed > 0 => None,
            Some(_) if kind == "edited" => Some("Only the line endings changed."),
            Some(_) => Some("The file is empty."),
        };
        let (added, removed, diff) = d.map(|d| (d.added, d.removed, d.text)).unwrap_or_default();
        FileDiff { path: shown(&path, cwd), kind, exists: path.exists(), added, removed, diff, note }
    };
    files.into_iter().map(show).collect()
}

/// What a reply changed, and the proof it has, to test the change on its own.
pub fn to_prove(chat_dir: &Path, turn: &str) -> Result<(Vec<Change>, Option<Proof>)> {
    let dir = turn_dir(chat_dir, turn)?;
    let record = load(&dir)?;
    if record.files.iter().any(|f| f.reverted) {
        bail!("this reply's changes were reverted");
    }
    Ok((record.contents(&dir)?, record.proof))
}

pub fn set_comparison(chat_dir: &Path, turn: &str, c: Comparison) -> Result<()> {
    let dir = turn_dir(chat_dir, turn)?;
    let mut record = load(&dir)?;
    record.proof.get_or_insert_with(Proof::default).comparison = Some(c);
    save(&dir, &record)
}

/// The files whose changes by these replies are reverted now.
pub fn reverted(chat_dir: &Path, turns: &[TurnMark]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    for f in turns.iter().filter_map(|t| load(&turn_dir(chat_dir, &t.id).ok()?).ok()).flat_map(|r| r.files) {
        if f.reverted && !files.contains(&f.path) {
            files.push(f.path);
        }
    }
    files
}

/// A list for the system prompt, cut when it gets long.
fn file_list(files: &[PathBuf], cwd: &Path) -> String {
    let names: Vec<String> = files.iter().take(50).map(|p| shown(p, cwd)).collect();
    let more = files.len() - names.len();
    format!("- {}{}", names.join("\n- "), if more > 0 { format!("\n- and {more} more") } else { String::new() })
}

/// For the system prompt: the history still says these changes were made.
pub fn note(chat_dir: &Path, turns: &[TurnMark], cwd: &Path) -> String {
    let files = reverted(chat_dir, turns);
    if files.is_empty() {
        return String::new();
    }
    format!(
        "The user reverted changes you made to files earlier in this conversation: the files below went back to what \
         they were before that reply, whatever the conversation says. Read them again before relying on their content, \
         and don't make the reverted changes again unless the user asks.\n{}",
        file_list(&files, cwd)
    )
}

/// The same for a chat copied from another one, whose records it doesn't have.
/// `reverted`: the files that were already back to what they had been when it was copied.
pub fn branch_note(reverted: &[PathBuf], cwd: &Path) -> String {
    let mut note = String::from(
        "This conversation began as a copy of another one. Only the messages were copied: the files are the same ones, and \
         may have been changed or put back since those messages were written. Read them again before relying on what the \
         copied messages say about them.",
    );
    if !reverted.is_empty() {
        note.push_str(&format!(
            " The user had reverted the changes you made to the files below; don't make those changes again unless the user asks.\n{}",
            file_list(reverted, cwd)
        ));
    }
    note
}

// ---------------------------------------------------------------- clean-up

/// The chat was deleted.
pub fn forget(chat: &str) {
    let _ = std::fs::remove_dir_all(chat_dir(chat));
}

/// Every chat was deleted.
pub fn forget_all() {
    let _ = std::fs::remove_dir_all(root());
}

/// Delete copies older than 30 days.
pub fn prune() {
    prune_in(&root(), KEEP);
}

fn prune_in(root: &Path, keep: Duration) {
    let dirs = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect::<Vec<_>>();
    for chat in dirs(root) {
        for turn in dirs(&chat) {
            let age = std::fs::metadata(&turn).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > keep) {
                let _ = std::fs::remove_dir_all(&turn);
            }
        }
        let _ = std::fs::remove_dir(&chat); // only when empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chat's records and a workspace in a fresh temporary folder.
    fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("noesys-test-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (chat, ws) = (base.join("chat"), base.join("ws"));
        std::fs::create_dir_all(&ws).unwrap();
        (base, chat, ws)
    }

    /// A reply that writes `files` (None deletes) after touching them.
    fn reply(chat: &Path, replaces: &[String], files: &[(&Path, Option<&str>)]) -> Option<String> {
        let mut r = Recorder::new(chat);
        r.take_over(chat, replaces).unwrap();
        for (p, content) in files {
            r.touch(p).unwrap();
            match content {
                Some(c) => {
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(p, c).unwrap();
                }
                None => std::fs::remove_file(p).unwrap(),
            }
        }
        let (id, problems) = r.finish("");
        assert_eq!(problems, Vec::<String>::new());
        id
    }

    fn text(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_else(|_| "(none)".into())
    }

    #[test]
    fn reverts_and_brings_back() {
        let (base, chat, ws) = setup("basic");
        let (a, gone, new, new2) = (ws.join("a.txt"), ws.join("gone.txt"), ws.join("x/y/new.txt"), ws.join("x/y/new2.txt"));
        std::fs::write(&a, "one").unwrap();
        std::fs::write(&gone, "here").unwrap();
        let files: &[(&Path, Option<&str>)] =
            &[(&a, Some("two")), (&a, Some("three")), (&gone, Some("")), (&gone, None), (&new, Some("n")), (&new2, Some("n2"))];
        let id = reply(&chat, &[], files).unwrap();

        let v = view(&chat, &id, &ws).unwrap();
        let kinds: Vec<_> = v.files.iter().map(|f| (f.path.as_str(), f.kind)).collect();
        assert_eq!(kinds, [("a.txt", "edited"), ("gone.txt", "deleted"), ("x/y/new.txt", "created"), ("x/y/new2.txt", "created")]);

        // Looking changes nothing.
        let actions: Vec<_> = revert(&chat, &id, &ws, false, true).unwrap().iter().map(|s| s.action).collect();
        assert_eq!(actions, ["restore", "create", "delete", "delete"]);
        assert_eq!(text(&a), "three");

        assert!(revert(&chat, &id, &ws, false, false).unwrap().iter().all(|s| s.skipped.is_none()));
        assert_eq!((text(&a), text(&gone)), ("one".into(), "here".into()));
        assert!(!ws.join("x").exists(), "the folders it made are gone too");
        let turns = [TurnMark { id: id.clone(), start: 0, end: 1 }];
        assert!(note(&chat, &turns, &ws).contains("\n- a.txt\n"));
        assert!(branch_note(&reverted(&chat, &turns), &ws).contains("\n- a.txt\n"));
        assert!(!branch_note(&[], &ws).contains("reverted"));
        assert!(revert(&chat, &id, &ws, false, false).unwrap().is_empty(), "nothing left to revert");

        revert(&chat, &id, &ws, true, false).unwrap();
        assert_eq!((text(&a), text(&gone), text(&new2)), ("three".into(), "(none)".into(), "n2".into()));
        assert_eq!(note(&chat, &[TurnMark { id, start: 0, end: 1 }], &ws), "");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn later_work_is_never_overwritten() {
        let (base, chat, ws) = setup("later");
        let (a, b, new) = (ws.join("a.txt"), ws.join("b.txt"), ws.join("d/new.txt"));
        std::fs::write(&a, "a0").unwrap();
        std::fs::write(&b, "b0").unwrap();
        let first = reply(&chat, &[], &[(&a, Some("a1")), (&b, Some("b1")), (&new, Some("n1"))]).unwrap();
        std::fs::write(&a, "mine").unwrap();
        std::fs::write(&new, "mine too").unwrap();
        let steps = revert(&chat, &first, &ws, false, false).unwrap();
        assert_eq!(steps.iter().map(|s| s.skipped.is_some()).collect::<Vec<_>>(), [true, false, true]);
        assert_eq!((text(&a), text(&b), text(&new)), ("mine".into(), "b0".into(), "mine too".into()));
        // Once the file is back to what the reply left, the rest can follow.
        std::fs::write(&a, "a1").unwrap();
        revert(&chat, &first, &ws, false, false).unwrap();
        assert_eq!(text(&a), "a0");

        // Two replies: the later one goes first.
        let one = reply(&chat, &[], &[(&b, Some("b1"))]).unwrap();
        let two = reply(&chat, &[], &[(&b, Some("b2"))]).unwrap();
        assert!(revert(&chat, &one, &ws, false, false).unwrap()[0].skipped.is_some());
        revert(&chat, &two, &ws, false, false).unwrap();
        revert(&chat, &one, &ws, false, false).unwrap();
        assert_eq!(text(&b), "b0");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_regenerated_reply_reverts_the_one_it_replaced() {
        let (base, chat, ws) = setup("regen");
        let (a, b, c) = (ws.join("a.txt"), ws.join("b.txt"), ws.join("c.txt"));
        for (p, t) in [(&a, "a0"), (&b, "b0"), (&c, "c0")] {
            std::fs::write(p, t).unwrap();
        }
        let one = reply(&chat, &[], &[(&a, Some("a1")), (&b, Some("b1")), (&c, Some("c1"))]).unwrap();
        let two = reply(&chat, &[], &[(&a, Some("a2"))]).unwrap();
        std::fs::write(&b, "mine").unwrap(); // the user's, before regenerating
        let new = reply(&chat, &[one, two], &[(&a, Some("a3")), (&b, Some("b3"))]).unwrap();
        revert(&chat, &new, &ws, false, false).unwrap();
        assert_eq!((text(&a), text(&b), text(&c)), ("a0".into(), "mine".into(), "c0".into()));

        // A reverted reply leaves nothing to take over, and one that changes nothing no record.
        assert!(reply(&chat, &[new], &[(&a, Some("a0"))]).is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_failed_attempt_is_undone_exactly() {
        let (base, chat, ws) = setup("attempt");
        let (a, b, c) = (ws.join("a.py"), ws.join("b.py"), ws.join("new/deep/c.py"));
        let get = |p: &Path| std::fs::read_to_string(p).ok();
        let write = |r: &mut Recorder, p: &Path, t: &str| {
            r.touch(p).unwrap();
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        std::fs::write(&a, "a0").unwrap();
        std::fs::write(&b, "b0").unwrap();
        // The reply that is being replaced changed a.
        let mut old = Recorder::new(&chat);
        write(&mut old, &a, "a1");
        let old = old.finish("").0.unwrap();

        let mut r = Recorder::new(&chat);
        r.take_over(&chat, &[old]).unwrap();
        assert!(r.evidence("").is_none(), "nothing of its own yet");
        for p in [&a, &b, &c] {
            write(&mut r, p, "bad");
        }
        let before = r.state();
        r.add_runs(proof::runs("pytest", Some(1), "1 failed"), before, "boom");
        let (p, output) = r.evidence("").unwrap();
        assert_eq!((p.status(), output.as_str()), ("failed", "boom"));
        assert!(r.rollback().is_empty());
        // Back to what this reply found, not to what the replaced one did.
        assert_eq!((get(&a), get(&b), c.exists(), ws.join("new").exists()), (Some("a1".into()), Some("b0".into()), false, false));
        assert!(r.evidence("").is_none());

        // The next attempt changes b alone. The user edits c meanwhile.
        write(&mut r, &b, "good");
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&c, "mine").unwrap();
        assert_eq!(r.evidence("").unwrap().0.status(), "none", "the old run is forgotten");
        let id = r.finish("").0.unwrap();
        let mut seen: Vec<_> = view(&chat, &id, &ws).unwrap().files.into_iter().map(|f| f.path).collect();
        seen.sort();
        assert_eq!(seen, ["a.py", "b.py"]);
        revert(&chat, &id, &ws, false, false).unwrap();
        assert_eq!((get(&a), get(&b), get(&c)), (Some("a0".into()), Some("b0".into()), Some("mine".into())));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_reply_that_was_cut_off_can_be_reverted() {
        let (base, chat, ws) = setup("cut");
        let (a, b, c) = (ws.join("a.txt"), ws.join("b.txt"), ws.join("c.txt"));
        for (p, t) in [(&a, "a0"), (&b, "b0")] {
            std::fs::write(p, t).unwrap();
        }
        let write = |r: &mut Recorder, p: &Path, t: &str| {
            r.touch(p).unwrap();
            std::fs::write(p, t).unwrap();
        };
        let mut r = Recorder::new(&chat);
        r.touch(&a).unwrap();
        assert_eq!(r.so_far(), None, "nothing is changed yet");
        for (p, t) in [(&a, "new a"), (&b, "new b"), (&c, "new c")] {
            write(&mut r, p, t);
        }
        let id = r.so_far();
        assert!(id.is_some() && id == r.so_far(), "the same when nothing happened since");
        write(&mut r, &b, "newer b"); // and then the computer stops
        let id = id.unwrap();
        drop(r);
        let steps = revert(&chat, &id, &ws, false, false).unwrap();
        assert_eq!(steps.iter().filter(|s| s.skipped.is_some()).map(|s| s.path.as_str()).collect::<Vec<_>>(), ["b.txt"]);
        assert_eq!((text(&a), text(&b), text(&c)), ("a0".into(), "newer b".into(), "(none)".into()));

        // A look in between changes nothing for a reply that goes on, also not when it
        // replaces another one and starts over.
        let old = reply(&chat, &[], &[(&a, Some("a1")), (&c, Some("c1"))]).unwrap();
        let mut r = Recorder::new(&chat);
        r.take_over(&chat, &[old]).unwrap();
        assert!(r.so_far().is_some(), "it has what the replaced one did");
        write(&mut r, &a, "bad");
        r.so_far();
        assert!(r.rollback().is_empty());
        assert_eq!(text(&a), "a1");
        write(&mut r, &a, "good");
        r.so_far();
        write(&mut r, &a, "better");
        let id = r.finish("").0.unwrap();
        revert(&chat, &id, &ws, false, false).unwrap();
        assert_eq!((text(&a), text(&c)), ("a0".into(), "(none)".into()));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn what_commands_change_is_recorded() {
        let (base, chat, ws) = setup("commands");
        let (a, gone, new) = (ws.join("a.py"), ws.join("d/gone.py"), ws.join("x/new.py"));
        let go = std::sync::atomic::AtomicBool::new(false);
        let start = |r: &mut Recorder| {
            let c = crate::checkpoint::take(&ws, &go).unwrap().unwrap();
            r.command_starts(c.clone());
            c
        };
        let command = || {
            std::fs::write(&a, "command").unwrap();
            std::fs::remove_dir_all(ws.join("d")).unwrap();
            std::fs::create_dir_all(ws.join("x")).unwrap();
            std::fs::write(&new, "n").unwrap();
        };
        let original = || (text(&a), text(&gone), ws.join("x").exists()) == ("a0".into(), "g0".into(), false);
        std::fs::create_dir_all(ws.join("d")).unwrap();
        std::fs::write(&a, "a0").unwrap();
        std::fs::write(&gone, "g0").unwrap();

        // An attempt whose changes are undone, folders included.
        let mut r = Recorder::new(&chat);
        r.touch(&a).unwrap();
        std::fs::write(&a, "tool").unwrap();
        let c = start(&mut r);
        command();
        r.command_ended(&c, c.changes());
        assert!(r.evidence("").is_some());
        assert_eq!(r.rollback(), Vec::<String>::new());
        assert!(original());
        // The next one is stopped in the middle of a command.
        start(&mut r);
        command();
        let (id, problems) = r.finish("");
        assert_eq!(problems, Vec::<String>::new());
        let id = id.unwrap();
        let mut kinds: Vec<_> = view(&chat, &id, &ws).unwrap().files.into_iter().map(|f| (f.path, f.kind)).collect();
        kinds.sort();
        assert_eq!(kinds, [("a.py".into(), "edited"), ("d/gone.py".into(), "deleted"), ("x/new.py".into(), "created")]);
        revert(&chat, &id, &ws, false, false).unwrap();
        assert!(original());
        revert(&chat, &id, &ws, true, false).unwrap();
        assert_eq!((text(&a), text(&gone), text(&new)), ("command".into(), "(none)".into(), "n".into()));

        // One that changes nothing leaves no record.
        let mut r = Recorder::new(&chat);
        let c = start(&mut r);
        r.command_ended(&c, c.changes());
        assert!(r.finish("").0.is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_check_is_stale_once_a_file_looks_different() {
        let (base, chat, ws) = setup("stale");
        let (a, b) = (ws.join("a.py"), ws.join("b.py"));
        std::fs::write(&a, "a0").unwrap();
        let mut r = Recorder::new(&chat);
        let write = |r: &mut Recorder, p: &Path, t: &str| {
            r.touch(p).unwrap();
            std::fs::write(p, t).unwrap();
        };
        let check = |r: &mut Recorder, command: &str| {
            let before = r.state();
            r.add_runs(proof::runs(command, Some(0), ""), before, "");
        };
        write(&mut r, &a, "a1");
        check(&mut r, "pytest one");
        write(&mut r, &a, "a2");
        check(&mut r, "pytest two");
        write(&mut r, &a, "a1"); // back to what the first check saw
        check(&mut r, "pytest three");
        let before = r.state();
        std::fs::write(&a, "a1 ").unwrap(); // the command's own doing
        r.add_runs(proof::runs("pytest four", Some(0), ""), before, "");
        std::fs::write(&a, "a1").unwrap();
        let (id, _) = r.finish("");
        let p = view(&chat, &id.unwrap(), &ws).unwrap().proof.unwrap().proof;
        let seen: Vec<_> = p.runs.iter().map(|r| (r.command.as_str(), r.stale, r.changed_files)).collect();
        assert_eq!(seen, [("pytest one", false, false), ("pytest two", true, false), ("pytest three", false, false), ("pytest four", true, true)]);

        // A file first changed after the check.
        let mut r = Recorder::new(&chat);
        write(&mut r, &a, "a3");
        check(&mut r, "pytest");
        write(&mut r, &b, "b1");
        let id = r.finish("All tests pass.").0.unwrap();
        let v = view(&chat, &id, &ws).unwrap().proof.unwrap();
        assert_eq!((v.status, v.proof.claims.len()), ("stale", 1));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn folders_above_the_chat_do_not_make_tests() {
        let (base, chat, _) = setup("under-tests");
        let ws = real_path(&base).join("tests").join("app");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.py"), "assert ready\n").unwrap();
        let mut r = Recorder::new(&chat);
        r.root = ws.clone();
        r.touch(&ws.join("a.py")).unwrap();
        std::fs::write(ws.join("a.py"), "x = 1\n").unwrap();
        let id = r.finish("").0.unwrap();
        assert_eq!(view(&chat, &id, &ws).unwrap().proof.unwrap().proof.warnings, Vec::<String>::new());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn strange_ids_and_old_records() {
        let (base, chat, ws) = setup("ids");
        for id in ["", "..", "../x", "a/b", "a\\b", "C:"] {
            assert!(turn_dir(&chat, id).is_err(), "{id}");
        }
        assert!(view(&chat, "t_missing", &ws).is_none());
        let a = ws.join("a.txt");
        let id = reply(&chat, &[], &[(&a, Some("x"))]).unwrap();
        prune_in(&base, Duration::from_secs(60));
        assert!(view(&chat, &id, &ws).is_some());
        std::thread::sleep(Duration::from_millis(30));
        prune_in(&base, Duration::from_millis(1));
        assert!(view(&chat, &id, &ws).is_none());
        assert!(!chat.exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
