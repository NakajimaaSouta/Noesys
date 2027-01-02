//! What each reply changed on disk, so the web UI can revert it.
//!
//! Before a file tool first touches a file in a reply, a copy is kept in
//! ~/.noesys/changes/<chat>/<reply>/; when the reply ends, a copy of the result
//! joins it. A revert only touches files that still look the way the reply left
//! them, so it never overwrites later work, and it can be undone the same way.
//! What commands and MCP tools change in the chat's folder is found by comparing the
//! folder before and after (see checkpoint.rs).
//!
//! Other chats can work on the same files at the same time (see journal.rs). So what the
//! reply leaves is copied at once, not only when it ends, and a file that another chat
//! changed in between is "shared": it is listed, but nothing puts it back.

use crate::activity;
use crate::checkpoint::{self, Changed, Checkpoint, Found, Look};
use crate::config;
use crate::journal::{self, Held, Kind, Run, Whose};
use crate::permissions::{folder_path, real_path};
use crate::proof::{self, Change, Comparison, Proof};
pub mod review;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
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
    /// Who may read, write and run it (not on Windows), for when it has to be made anew.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
    /// Folders the reply had to create for it.
    #[serde(default)]
    dirs: Vec<PathBuf>,
    #[serde(default)]
    reverted: bool,
    /// Another chat changed it too, or may have, so nobody can put back this reply's part.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shared: bool,
    /// Another chat was the last to change it before this reply did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    after_other: bool,
    /// A command put there what another chat had written in this other file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<PathBuf>,
    /// Changed by the reply being recorded, not only by one it replaces.
    #[serde(skip)]
    touched: bool,
    /// Did it exist when the reply found it? The copy is `<n>.found`. None: the reply
    /// found the `before` copy.
    #[serde(skip)]
    found: Option<bool>,
    /// What the reply left last, which is the `after` copy. None when nobody told.
    #[serde(skip)]
    left: Option<Left>,
    /// Only seen after a command, while a server of another chat ran.
    #[serde(skip)]
    likely: bool,
}

#[derive(Clone)]
struct Left {
    print: journal::Print,
    /// When, on the journal's clock.
    tick: u64,
    /// Is there a copy?
    kept: bool,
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
    /// As the running reply found it, or this attempt of it.
    Found,
    After,
}

impl FileChange {
    fn copy(&self, dir: &Path, side: Side) -> PathBuf {
        dir.join(match side {
            Side::Found if self.found.is_some() => format!("{}.found", self.n),
            Side::Before | Side::Found => format!("{}.before", self.n),
            Side::After => format!("{}.after", self.n),
        })
    }

    /// Look who may read, write and run the file now. When it is gone, what was known stays.
    fn note_mode(&mut self) {
        let now = if cfg!(unix) { std::fs::metadata(&self.path).ok() } else { None };
        self.mode = now.and_then(|m| checkpoint::mode(&m)).or(self.mode);
    }

    /// The file's content on that side of the reply; None when it didn't exist.
    fn content(&self, dir: &Path, side: Side) -> Result<Option<Vec<u8>>> {
        let existed = match side {
            Side::Before => self.before,
            Side::Found => self.found.unwrap_or(self.before),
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
    /// The chat, by the name of its folder.
    chat: String,
    id: String,
    dir: PathBuf,
    files: Vec<FileChange>,
    /// The checks that ran, each with the files as it left them.
    runs: Vec<(proof::Run, State)>,
    /// What the last check that failed printed.
    failure: String,
    /// The commands that nobody has looked at since they began.
    running: Vec<Arc<Run>>,
    /// What was booked to the reply and still has to be told (see `news`).
    booked: Vec<(PathBuf, Kind)>,
    /// What can't be reverted.
    problems: Vec<String>,
    /// What `so_far` found out about each file, and the time and size that it had then.
    drafted: HashMap<PathBuf, (Stamp, Option<FileChange>)>,
    /// The chat's folder; empty when not told.
    pub root: PathBuf,
}

/// More than this can't be named one by one.
const MANY_LOST: usize = 500;

/// Tell the other sessions what `chat` changed. Not while a lock is held.
pub fn tell(chat: &str, files: Vec<(PathBuf, Kind)>) {
    if !files.is_empty() {
        activity::changed(chat, &files);
    }
}

/// What the files touched so far look like; None for one that doesn't exist.
pub type State = Vec<(PathBuf, Option<u64>)>;

/// The time and size of a file; None for one that doesn't exist.
type Stamp = Option<(std::time::SystemTime, u64)>;

pub fn fingerprint(content: &Option<impl AsRef<[u8]>>) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    content.as_ref().map(|c| {
        let mut h = DefaultHasher::new();
        c.as_ref().hash(&mut h);
        h.finish()
    })
}

/// The chat whose records are in this folder.
fn chat_of(chat_dir: &Path) -> String {
    chat_dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Write the file, or delete it when there is no content. `mode`: see `FileChange`; one that is
/// there keeps its own. From the first moment: what was private stays so.
fn put(path: &Path, content: &Option<Vec<u8>>, mode: Option<u32>) -> std::io::Result<()> {
    let Some(bytes) = content else { return std::fs::remove_file(path) };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, mode.unwrap_or(0o666));
    #[cfg(not(unix))]
    let _ = mode;
    file.open(path)?.write_all(bytes)
}

impl Recorder {
    pub fn new(chat_dir: &Path) -> Self {
        let id = crate::providers::new_id("t");
        Recorder {
            chat: chat_of(chat_dir),
            dir: chat_dir.join(&id),
            id,
            files: Vec::new(),
            runs: Vec::new(),
            failure: String::new(),
            running: Vec::new(),
            booked: Vec::new(),
            problems: Vec::new(),
            drafted: HashMap::new(),
            root: PathBuf::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn state(&self) -> State {
        self.files.iter().map(|f| (f.path.clone(), fingerprint(&self.current(f).unwrap_or(None)))).collect()
    }

    /// The file as this reply made it: as it is now, unless another chat changed it since.
    fn current(&self, f: &FileChange) -> Result<Option<Vec<u8>>> {
        let now = read(&f.path)?;
        let Some(left) = f.left.as_ref().filter(|l| l.print != fingerprint(&now)) else { return Ok(now) };
        // Another chat's tool says what it did before it lets go of the file.
        let _file = Held::new(f.path.clone());
        let now = read(&f.path)?;
        if left.print == fingerprint(&now) || !journal::meddled(&self.chat, &f.path, left.tick, journal::look(&f.path)) {
            return Ok(now);
        }
        if !left.kept {
            bail!("another chat may have changed it since, and no copy of what this reply left could be kept");
        }
        f.content(&self.dir, Side::After)
    }

    /// What was booked to this reply since the last call, for `activity::changed`. That must
    /// not be called while the recorder is locked.
    pub fn news(&mut self) -> Vec<(PathBuf, Kind)> {
        std::mem::take(&mut self.booked)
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
                let (before, after, shared) = (old.content(&from, Side::Before)?, old.content(&from, Side::After)?, old.shared);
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
                f.shared |= shared;
                self.starts_from(&mut f, &after)?;
                match at {
                    Some(i) => self.files[i] = f,
                    None => self.files.push(f),
                }
            }
        }
        Ok(())
    }

    fn keep(&self, f: &FileChange, side: Side, content: &Option<impl AsRef<[u8]>>) -> Result<()> {
        if let Some(bytes) = content {
            std::fs::create_dir_all(&self.dir)?;
            std::fs::write(f.copy(&self.dir, side), bytes)?;
        }
        Ok(())
    }

    /// The attempt that comes now finds the file like this.
    fn starts_from(&self, f: &mut FileChange, content: &Option<Vec<u8>>) -> Result<()> {
        f.found = Some(content.is_some());
        self.keep(f, Side::Found, content)
    }

    /// Call before a tool writes to `path`, and `left` after it. Returns what it holds.
    pub fn touch(&mut self, path: &Path) -> Result<Option<Vec<u8>>> {
        let path = real_path(path);
        let (now, look) = (read(&path)?, journal::look(&path));
        let dirs = path.ancestors().skip(1).take_while(|d| !d.exists()).map(Path::to_path_buf).collect();
        let i = self.record(path, &now, dirs, (u64::MAX, look))?;
        self.files[i].note_mode();
        Ok(now)
    }

    /// The reply has written `content` to the file (None: deleted it). A copy is kept at
    /// once, because another chat can change the file before the reply ends.
    pub fn left(&mut self, path: &Path, content: &Option<impl AsRef<[u8]>>, tick: u64) {
        if let Some(i) = self.files.iter().position(|f| f.path == path) {
            self.left_at(i, content, tick);
        }
    }

    fn left_at(&mut self, i: usize, content: &Option<impl AsRef<[u8]>>, tick: u64) {
        let kept = self.keep(&self.files[i], Side::After, content).is_ok();
        let f = &mut self.files[i];
        f.note_mode();
        f.after = content.is_some();
        f.left = Some(Left { print: fingerprint(content), tick, kept });
        f.from = None;
        self.drafted.remove(&f.path);
    }

    /// A command comes, or an MCP tool. Its checkpoint is taken next.
    pub fn command_comes(&self, root: &Path) -> Run {
        Run::new(&self.chat, &self.id, &real_path(root))
    }

    /// It starts now. Without a checkpoint nobody will know what it changed.
    pub fn command_begins(&mut self, run: Run, folder: Option<Arc<Checkpoint>>) -> Arc<Run> {
        let run = run.starts(folder);
        if run.folder.is_some() {
            self.running.push(run.clone());
        }
        run
    }

    /// It ended and changed these files.
    pub fn command_ended(&mut self, folder: &Arc<Checkpoint>, found: Result<Found>) {
        // The other chats reckon with it until everything is booked.
        let at = self.running.iter().position(|r| r.folder.as_ref().is_some_and(|f| Arc::ptr_eq(f, folder)));
        let _run = at.map(|i| self.running.remove(i));
        let mut found = match found {
            Ok(f) => f,
            Err(e) => return self.problem(format!("What a command changed can't be reverted: {e:#}")),
        };
        // It may have moved what another chat was working on. Then that is at another place now,
        // and nowhere else.
        let mut moved = !found.changed.is_empty() && journal::others_gone(&self.chat, folder);
        let (mut files, mut written) = (Vec::new(), Vec::new());
        for c in found.changed {
            let path = c.path.clone();
            match self.book(folder, c) {
                Ok(Some((i, kind))) => {
                    if kind == Kind::Deleted {
                        moved |= self.files[i].shared;
                    } else {
                        written.push(i);
                    }
                    files.push((path, kind));
                }
                Ok(None) => {}
                Err(e) => self.problem(format!("{} can't be reverted: {e:#}", config::plain_path(&path).display())),
            }
        }
        if moved {
            written.iter().for_each(|&i| self.files[i].shared = true);
        }
        let content = |f: &FileChange| f.left.as_ref().and_then(|l| l.print);
        let contents = written.iter().filter_map(|&i| content(&self.files[i])).collect();
        let theirs = journal::written_by_others(&self.chat, folder.root(), &contents);
        // Still in one of these places, and not put there by the command: then it was only copied.
        let put: HashSet<PathBuf> = written.iter().map(|&i| journal::key(&self.files[i].path)).collect();
        let kept = |c: u64, p: &PathBuf| !put.contains(p) && fingerprint(&read(p).unwrap_or(None)) == Some(c);
        let copied: HashSet<u64> = theirs.iter().filter(|(c, p)| kept(*c, p)).map(|(c, _)| *c).collect();
        let mut places: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        theirs.into_iter().filter(|(c, _)| !copied.contains(c)).for_each(|(c, p)| places.entry(c).or_default().push(p));
        for i in written {
            let f = &mut self.files[i];
            let own = journal::key(&f.path);
            f.from = content(f).and_then(|c| places.get(&c)).and_then(|p| p.iter().find(|p| **p != own)).cloned();
        }
        found.lost.retain(|(p, _)| !journal::left_by_other(&self.chat, p, folder.since));
        // When it is about very many, the others are told by the command itself: it counts
        // as one that nobody has looked at.
        if found.lost.len() <= MANY_LOST {
            for (path, _) in found.lost.iter().filter(|(_, why)| *why != checkpoint::UNSURE) {
                let kind = match (folder.look(path), path.exists()) {
                    (None, _) => Kind::Created,
                    (_, true) => Kind::Edited,
                    _ => Kind::Deleted,
                };
                journal::found(&self.chat, &Held::new(path.clone()), kind, folder.since, None, None, false);
                files.push((path.clone(), kind));
            }
            journal::looked(folder, found.at, &files);
        }
        self.booked.extend(files);
        for lost in found.lost.chunk_by(|a, b| a.1 == b.1) {
            let mut names: Vec<_> = lost.iter().take(5).map(|(p, _)| config::plain_path(p).display().to_string()).collect();
            if lost.len() > names.len() {
                names.push(format!("{} more", lost.len() - names.len()));
            }
            self.problem(format!("A command changed files that can't be reverted, because {}: {}", lost[0].1, names.join(", ")));
        }
    }

    /// Book a file that is different since a command began. Returns its place in the list and
    /// what happened to it, when that was the command's doing.
    fn book(&mut self, folder: &Checkpoint, c: Changed) -> Result<Option<(usize, Kind)>> {
        let file = Held::new(c.path.clone());
        let then = (folder.since, folder.look(&c.path));
        let was = fingerprint(&c.before);
        let Ok(now) = read(&c.path) else {
            // It is in use. The end of the reply shows whether it can be read then.
            let kind = if was.is_some() { Kind::Edited } else { Kind::Created };
            let i = self.record(c.path, &c.before, c.dirs, then)?;
            self.files[i].mode = c.mode.or(self.files[i].mode);
            journal::found(&self.chat, &file, kind, folder.since, was, None, false);
            return Ok(Some((i, kind)));
        };
        let is = fingerprint(&now);
        let Some(kind) = journal::kind(was, is) else { return Ok(None) }; // put back since
        let whose = journal::whose(&self.chat, &file, folder, was, is);
        if whose == Whose::Booked {
            return Ok(None);
        }
        let i = self.record(c.path, &c.before, c.dirs, then)?;
        let f = &mut self.files[i];
        f.mode = c.mode.or(f.mode);
        f.shared |= whose == Whose::Shared;
        // What a tool of this reply wrote before is its own in any case.
        f.likely |= whose == Whose::Likely && f.left.is_none();
        let tick = journal::found(&self.chat, &file, kind, folder.since, was, Some(is), whose != Whose::Shared);
        self.left_at(i, &now, tick);
        Ok(Some((i, kind)))
    }

    /// Look now at what stopped commands changed: nobody waited for their end.
    fn settle(&mut self) {
        for run in std::mem::take(&mut self.running) {
            if let Some(folder) = &run.folder {
                let found = folder.changes();
                self.command_ended(folder, found);
            }
        }
    }

    pub fn problem(&mut self, p: String) {
        if !self.problems.contains(&p) {
            self.problems.push(p);
        }
    }

    /// The reply changes `path`, which held `was` until then. `then`: when that was, and
    /// what the file looked like. Returns its place in the list.
    fn record(&mut self, path: PathBuf, was: &Option<Vec<u8>>, dirs: Vec<PathBuf>, then: (u64, Option<Look>)) -> Result<usize> {
        let at = self.files.iter().position(|f| f.path == path);
        if let Some(i) = at {
            let f = &self.files[i];
            if f.touched || f.left.is_some() {
                // The state before the reply is what counts, but going back there would also
                // undo what another chat did between two changes of this one.
                let (since, look) = then;
                let other = |l: &Left| l.tick < since && l.print != fingerprint(was) && journal::meddled(&self.chat, &path, l.tick, look);
                let shared = f.left.as_ref().is_some_and(other);
                let f = &mut self.files[i];
                f.shared |= shared;
                f.touched = true;
                return Ok(i);
            }
            if !f.shared && f.content(&self.dir, Side::Found)? == *was {
                self.files[i].touched = true;
                return Ok(i);
            }
            // Changed since the replaced reply, so not by Noesys: start from here. So does
            // one that can't be reverted any more as a whole.
        }
        let i = at.unwrap_or(self.files.len());
        if let Some(old) = self.files.get(i).filter(|f| f.found.is_some()) {
            let _ = std::fs::remove_file(old.copy(&self.dir, Side::Found));
        }
        let f = FileChange {
            n: i,
            before: was.is_some(),
            after: false,
            mode: None,
            dirs,
            reverted: false,
            shared: false,
            from: None,
            after_other: journal::last_by_other(&self.chat, &path),
            touched: true,
            found: None,
            left: None,
            likely: false,
            path,
        };
        self.keep(&f, Side::Before, was)?;
        match at {
            Some(i) => self.files[i] = f,
            None => self.files.push(f),
        }
        Ok(i)
    }

    /// What shows so far that the running reply works, which ends with the words `said`,
    /// and what the last failed check printed. None when it has changed no code.
    pub fn evidence(&self, said: &str) -> Option<(Proof, String)> {
        let (mut changes, mut changed) = (Vec::new(), false);
        for f in &self.files {
            let now = self.current(f).ok()?;
            changed |= f.touched && now != f.content(&self.dir, Side::Found).ok()?;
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

    /// Why nobody may put the file back without being asked, when it holds `now`.
    fn not_alone(&self, f: &FileChange, now: &Option<Vec<u8>>) -> Option<&'static str> {
        let since = |l: &Left| l.print != fingerprint(now) && journal::meddled(&self.chat, &f.path, l.tick, journal::look(&f.path));
        if f.shared {
            Some("another chat may have changed it too")
        } else if f.left.as_ref().is_some_and(since) {
            Some("another chat may have changed it since")
        } else if f.likely {
            Some("a command of another chat ran at the same time and may have changed it")
        } else {
            None
        }
    }

    /// Undo what the reply did so far, to start it over. Returns what couldn't be undone,
    /// and what was left alone because of another chat: the next attempt starts from that.
    pub fn rollback(&mut self) -> Vec<String> {
        self.settle();
        self.runs.clear();
        self.failure.clear();
        self.drafted.clear();
        let (mut problems, mut dirs) = (std::mem::take(&mut self.problems), Vec::new());
        let touched: Vec<usize> = (0..self.files.len()).filter(|&i| self.files[i].touched).collect();
        let plan = touched.iter().map(|&i| {
            let f = &self.files[i];
            let (now, found) = (read(&f.path).unwrap_or(None), f.content(&self.dir, Side::Found).unwrap_or(None));
            let stays = now != found && self.not_alone(f, &now).is_some();
            Plan { now: fingerprint(&now), target: fingerprint(&found), stays, other: stays, from: f.from.clone() }
        });
        let only = only_copies(plan.collect());
        for (i, only) in touched.into_iter().zip(only) {
            let mut f = self.files[i].clone();
            let name = config::plain_path(&f.path).display().to_string();
            match self.undo(&mut f, only) {
                Ok(None) => {
                    if !f.after {
                        dirs.extend(f.dirs.iter().cloned());
                    }
                    self.files[i] = f;
                }
                Ok(Some(why)) => {
                    problems.push(format!("{name} was left as it is: {why}"));
                    self.files[i] = f;
                }
                Err(e) => problems.push(format!("{name} could not be put back: {e:#}")),
            }
        }
        remove_empty(dirs);
        problems
    }

    /// Put one file back to what this attempt found, or say why not. `only`: see `only_copies`.
    fn undo(&mut self, f: &mut FileChange, only: bool) -> Result<Option<&'static str>> {
        let file = Held::new(f.path.clone());
        let (found, now) = (f.content(&self.dir, Side::Found)?, read(&f.path)?);
        if now != found {
            let why = self.not_alone(f, &now).or(only.then_some("it holds the only copy of what was in another file"));
            if let Some(why) = why {
                if f.left.is_none() {
                    self.keep(f, Side::After, &now)?;
                    f.after = now.is_some();
                }
                self.starts_from(f, &now)?;
                (f.touched, f.likely) = (false, false);
                return Ok(Some(why));
            }
            put(&f.path, &found, f.mode)?;
            let (_, kind) = journal::wrote(&self.chat, &file, fingerprint(&now), fingerprint(&found));
            self.booked.extend(kind.map(|k| (f.path.clone(), k)));
        }
        self.keep(f, Side::After, &found)?;
        (f.after, f.touched, f.likely, f.left) = (found.is_some(), false, false, None);
        Ok(None)
    }

    /// The reply has ended with the words `said`: its id when it changed anything,
    /// and what can't be reverted.
    pub fn finish(mut self, said: &str) -> (Option<String>, Vec<String>) {
        self.settle();
        let news = self.news();
        tell(&self.chat, news);
        let mut problems = std::mem::take(&mut self.problems);
        for f in self.files.iter().filter(|f| f.found.is_some()) {
            let _ = std::fs::remove_file(f.copy(&self.dir, Side::Found));
        }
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
        let now = self.current(f)?;
        if now == f.content(&self.dir, Side::Before)? {
            return Ok(false);
        }
        // Only an attempt that was undone changed it.
        if !f.touched && f.content(&self.dir, Side::After)? == f.content(&self.dir, Side::Before)? {
            return Ok(false);
        }
        // Left alone by this reply: keep what the replaced one left, so that a
        // change made since is not taken for Noesys's.
        if f.touched && !f.left.as_ref().is_some_and(|l| l.kept && l.print == fingerprint(&now)) {
            self.keep(f, Side::After, &now)?;
            f.after = now.is_some();
        }
        f.note_mode(); // a command can have changed nothing else
        Ok(true)
    }
}

// ---------------------------------------------------------------- reverting

/// A file that is about to be put back, by its contents.
struct Plan {
    now: Option<u64>,
    target: Option<u64>,
    /// It is left alone, and that is because of another chat.
    stays: bool,
    other: bool,
    from: Option<PathBuf>,
}

/// A command can have moved a file. When it can't come back to its old place, because another
/// chat has put something there, or when it is another chat's work and nothing brings it back,
/// then what it holds is nowhere else, and it must stay as well. Says so for each file.
fn only_copies(mut plan: Vec<Plan>) -> Vec<bool> {
    let empty = fingerprint(&Some(""));
    let mut only = vec![false; plan.len()];
    loop {
        let coming: HashSet<u64> = plan.iter().filter(|p| !p.stays).filter_map(|p| p.target).collect();
        let missing: HashSet<u64> = plan.iter().filter(|p| p.stays && p.other).filter_map(|p| p.target).collect();
        let moved = |p: &Plan| p.from.as_ref().is_some_and(|from| fingerprint(&read(from).unwrap_or(None)) != p.now);
        let last = |p: &Plan| p.now.is_some_and(|c| !coming.contains(&c) && (missing.contains(&c) || moved(p)));
        let more: Vec<usize> = (0..plan.len()).filter(|&i| !plan[i].stays && plan[i].now != plan[i].target && plan[i].now != empty && last(&plan[i])).collect();
        if more.is_empty() {
            return only;
        }
        // Now what these held before doesn't come back either.
        for i in more {
            (plan[i].stays, plan[i].other, only[i]) = (true, true, true);
        }
    }
}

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
    let p = path.strip_prefix(folder_path(cwd)).map(Path::to_path_buf).unwrap_or_else(|_| config::plain_path(path));
    p.display().to_string().replace('\\', "/")
}

/// Revert a reply's changes, or bring them back (`undo`). With `dry`, only say
/// what would happen.
pub fn revert(chat_dir: &Path, turn: &str, cwd: &Path, undo: bool, dry: bool) -> Result<Vec<Step>> {
    let dir = turn_dir(chat_dir, turn)?;
    let mut record = load(&dir)?;
    let (chat, mut changed) = (chat_of(chat_dir), Vec::new());
    let (from, to) = if undo { (Side::Before, Side::After) } else { (Side::After, Side::Before) };
    let todo = || record.files.iter().filter(|f| f.reverted == undo);
    let other = |f: &FileChange| f.shared || journal::last_by_other(&chat, &f.path);
    let plan = todo().map(|f| {
        let content = |side| fingerprint(&f.content(&dir, side).unwrap_or(None));
        let (now, target) = (fingerprint(&read(&f.path).unwrap_or(None)), content(to));
        let stays = f.shared || now != target && now != content(from);
        Plan { now, target, stays, other: other(f), from: f.from.clone().filter(|_| !undo) }
    });
    let together = todo().any(|f| other(f) || f.from.is_some());
    let mut only = if together { only_copies(plan.collect()) } else { Vec::new() }.into_iter();
    let mut steps = Vec::new();
    for f in record.files.iter_mut().filter(|f| f.reverted == undo) {
        let only = only.next().unwrap_or(false);
        let mut run = || -> Result<(&'static str, Option<String>)> {
            let file = (!dry).then(|| journal::hold(&f.path));
            let (expected, target, now) = (f.content(&dir, from)?, f.content(&dir, to)?, read(&f.path)?);
            let action = match (&target, &expected) {
                (None, _) => "delete",
                (_, None) => "create",
                _ => "restore",
            };
            if f.shared {
                return Ok((action, Some("another chat may have changed it too, left as it is".into())));
            }
            if now != target && now != expected {
                return Ok((action, Some("changed since, left as it is".into())));
            }
            if only {
                return Ok((action, Some("holds the only copy of what was in another file, left as it is".into())));
            }
            let Some(file) = file else { return Ok((action, None)) };
            if now != target {
                put(&f.path, &target, f.mode)?;
                let (_, kind) = journal::wrote(&chat, &file, fingerprint(&now), fingerprint(&target));
                changed.extend(kind.map(|k| (f.path.clone(), k)));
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
        // The files are changed now, also when that can't be written down.
        let saved = save(&dir, &record);
        tell(&chat, changed);
        saved?;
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
    /// Another chat changed it too, or may have, so it can't be reverted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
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
            shared: f.shared,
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
    /// Before and after, more than once when another chat changed the file in between: that
    /// is not what this chat did.
    type Parts = Vec<(Content, Content)>;
    let mut files: Vec<(PathBuf, Parts)> = Vec::new();
    for t in turns {
        let Ok(dir) = turn_dir(chat_dir, &t.id) else { continue };
        let Ok(record) = load(&dir) else { continue };
        for f in record.files.iter().filter(|f| !f.reverted) {
            let (Ok(before), Ok(after)) = (f.content(&dir, Side::Before), f.content(&dir, Side::After)) else { continue };
            match files.iter_mut().find(|(p, ..)| *p == f.path) {
                Some((_, parts)) if f.after_other => parts.push((before, after)),
                Some((_, parts)) => parts.last_mut().expect("never empty").1 = after,
                None => files.push((f.path.clone(), vec![(before, after)])),
            }
        }
    }
    files.iter_mut().for_each(|(_, parts)| parts.retain(|(before, after)| before != after));
    files.retain(|(_, parts)| !parts.is_empty());
    let show = |(path, parts): (PathBuf, Parts)| {
        let kind = match (&parts[0].0, &parts[parts.len() - 1].1) {
            (None, _) => "created",
            (_, None) => "deleted",
            _ => "edited",
        };
        let compare = |(before, after): (Content, Content)| {
            let (old, new) = (before.unwrap_or_default(), after.unwrap_or_default());
            match (std::str::from_utf8(&old), std::str::from_utf8(&new)) {
                (Ok(a), Ok(b)) if !old.contains(&0) && !new.contains(&0) => Some(crate::diff::diff(a, b)),
                _ => None,
            }
        };
        let d = parts.into_iter().map(compare).collect::<Option<Vec<_>>>();
        let d = d.and_then(|all| {
            all.into_iter().reduce(|a, b| {
                let text = [a.text, b.text].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
                crate::diff::Diff { added: a.added + b.added, removed: a.removed + b.removed, text }
            })
        });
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
    if let Some(f) = record.files.iter().find(|f| f.shared) {
        bail!("another chat may have changed {} too, so this reply's own change can't be tested", config::plain_path(&f.path).display());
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
    let undone = review::undone(chat_dir, turns);
    let parts = match undone.is_empty() {
        true => String::new(),
        false => format!(
            "The user looked through your changes and undid some of them in the files below, whatever the conversation says. \
             Read these files again before relying on their content, and don't make the undone changes again unless the user asks.\n{}",
            file_list(&undone, cwd)
        ),
    };
    let files = reverted(chat_dir, turns);
    if files.is_empty() {
        return parts;
    }
    let whole = format!(
        "The user reverted changes you made to files earlier in this conversation: the files below went back to what \
         they were before that reply, whatever the conversation says. Read them again before relying on their content, \
         and don't make the reverted changes again unless the user asks.\n{}",
        file_list(&files, cwd)
    );
    [whole, parts].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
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
    journal::forget(chat);
    let _ = std::fs::remove_dir_all(chat_dir(chat));
}

/// Every chat was deleted.
pub fn forget_all() {
    journal::forget_all();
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

    #[cfg(unix)]
    #[test]
    fn what_comes_back_is_as_private_as_before_and_can_be_run() {
        use std::os::unix::fs::PermissionsExt;
        let (base, chat, ws) = setup("modes");
        let (script, key, new) = (ws.join("run.sh"), ws.join("key"), ws.join("x/new.sh"));
        let give = |p: &Path, mode| std::fs::set_permissions(p, PermissionsExt::from_mode(mode)).unwrap();
        let modes = || [&script, &key, &new].map(|p| std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777));
        let go = std::sync::atomic::AtomicBool::new(false);
        let command = |r: &mut Recorder, run: &dyn Fn()| {
            let c = crate::checkpoint::take(&ws, &go).unwrap().unwrap();
            r.command_starts(c.clone());
            run();
            r.command_ended(&c, c.changes());
        };
        for (p, mode) in [(&script, 0o644), (&key, 0o600)] {
            std::fs::write(p, "x").unwrap();
            give(p, mode);
        }
        let mut r = Recorder::new(&chat);
        // The folder was looked at before this, and what the file holds stays the same.
        command(&mut r, &|| give(&script, 0o755));
        let changes: &dyn Fn() = &|| {
            [&script, &key].iter().for_each(|p| std::fs::remove_file(p).unwrap());
            std::fs::create_dir(ws.join("x")).unwrap();
            std::fs::write(&new, "n").unwrap();
        };
        command(&mut r, changes);
        assert_eq!(r.rollback(), Vec::<String>::new());
        assert_eq!(modes(), [0o755, 0o600, 0]);
        command(&mut r, changes);
        command(&mut r, &|| give(&new, 0o700));
        let id = r.finish("").0.unwrap();
        for _ in 0..2 {
            revert(&chat, &id, &ws, false, false).unwrap();
            assert_eq!(modes(), [0o755, 0o600, 0]);
            revert(&chat, &id, &ws, true, false).unwrap();
            assert_eq!(modes(), [0, 0, 0o700]);
        }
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

    impl Recorder {
        /// Its checkpoint is there already.
        fn command_starts(&mut self, folder: Arc<Checkpoint>) -> Arc<Run> {
            let run = self.command_comes(folder.root());
            self.command_begins(run, Some(folder))
        }
    }

    /// Two chats in one folder.
    fn two(name: &str) -> (PathBuf, PathBuf, [PathBuf; 2]) {
        let (base, _, ws) = setup(name);
        let chats = ["a", "b"].map(|c| base.join(format!("{name}-{c}")));
        (base, ws, chats)
    }

    /// What `tools::Changing` does.
    fn tool(r: &mut Recorder, p: &Path, content: &str) {
        let file = journal::hold(p);
        let (found, left) = (r.touch(p).unwrap(), Some(content));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
        let (tick, _) = journal::wrote(&r.chat, &file, fingerprint(&found), fingerprint(&left));
        r.left(&file.path, &left, tick);
    }

    /// What it does itself is written with `std::fs` until `ends` is called.
    fn starts(r: &mut Recorder, ws: &Path) -> Arc<Run> {
        r.command_starts(checkpoint::take(ws, &std::sync::atomic::AtomicBool::new(false)).unwrap().unwrap())
    }

    /// The names of the files that are booked to the command.
    fn ends(r: &mut Recorder, run: &Run) -> Vec<String> {
        let folder = run.folder.as_ref().unwrap();
        r.command_ended(folder, folder.changes());
        let mut names: Vec<_> = r.news().iter().map(|(p, k)| format!("{k:?} {}", p.file_name().unwrap().to_string_lossy()).to_lowercase()).collect();
        names.sort();
        names
    }

    /// The files of a finished reply, with a "*" when shared.
    fn listed(chat: &Path, r: Recorder, ws: &Path) -> (String, Vec<String>) {
        let (id, problems) = r.finish("");
        assert_eq!(problems, Vec::<String>::new());
        let id = id.unwrap_or_default();
        let mut files: Vec<_> = view(chat, &id, ws).map(|v| v.files).unwrap_or_default();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        (id, files.iter().map(|f| format!("{} {}{}", f.kind, f.path, if f.shared { "*" } else { "" })).collect())
    }

    /// Revert, and why files were left alone.
    fn left_alone(chat: &Path, id: &str, ws: &Path, undo: bool) -> Vec<String> {
        let steps = revert(chat, id, ws, undo, false).unwrap();
        steps.into_iter().filter_map(|s| Some(format!("{}: {}", s.path, s.skipped?))).collect()
    }

    #[test]
    fn what_another_chat_wrote_during_a_command_is_not_listed() {
        let (base, ws, [a, b]) = two("spans");
        let (f, own, new) = (ws.join("f.txt"), ws.join("own.txt"), ws.join("d/new.txt"));
        std::fs::write(&f, "f0").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        let run = starts(&mut ra, &ws);
        tool(&mut rb, &f, "b1");
        std::fs::write(&own, "command").unwrap();
        tool(&mut rb, &f, "b2");
        tool(&mut rb, &new, "b");
        assert_eq!(ends(&mut ra, &run), ["created own.txt"]);
        let (ida, files) = listed(&a, ra, &ws);
        assert_eq!(files, ["created own.txt"]);
        let (idb, files) = listed(&b, rb, &ws);
        assert_eq!(files, ["created d/new.txt", "edited f.txt"]);
        assert!(left_alone(&a, &ida, &ws, false).is_empty());
        assert_eq!((text(&f), text(&new), own.exists()), ("b2".into(), "b".into(), false));
        assert!(left_alone(&b, &idb, &ws, false).is_empty());
        assert_eq!((text(&f), new.exists()), ("f0".into(), false));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_command_and_another_chats_tool_on_one_file() {
        let (base, ws, [a, b]) = two("both");
        let files = ["1.txt", "2.txt", "3.txt", "4.txt"].map(|n| ws.join(n));
        let [after, first, gone, made] = &files;
        for p in [after, first, gone] {
            std::fs::write(p, "0").unwrap();
        }
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        let run = starts(&mut ra, &ws);
        tool(&mut rb, after, "b");
        std::fs::write(after, "b and the command").unwrap();
        std::fs::write(first, "the command").unwrap();
        tool(&mut rb, first, "the command and b");
        tool(&mut rb, gone, "b");
        std::fs::remove_file(gone).unwrap();
        tool(&mut rb, made, "b");
        std::fs::write(made, "b, changed").unwrap();
        assert_eq!(ends(&mut ra, &run), ["created 4.txt", "deleted 3.txt", "edited 1.txt", "edited 2.txt"]);
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["edited 1.txt*", "edited 2.txt*", "deleted 3.txt*", "created 4.txt*"]);
        let (idb, list) = listed(&b, rb, &ws);
        assert_eq!(list, ["edited 1.txt", "edited 2.txt", "edited 3.txt", "created 4.txt"]);

        let now = || files.each_ref().map(|p| text(p));
        let then = now();
        let why = left_alone(&a, &ida, &ws, false);
        assert_eq!(why.len(), 4);
        assert!(why.iter().all(|w| w.ends_with(".txt: another chat may have changed it too, left as it is")), "{why:?}");
        assert_eq!(now(), then);
        // b's own part is certain, where nobody came after it.
        assert_eq!(left_alone(&b, &idb, &ws, false).len(), 3);
        assert_eq!(text(first), "the command");
        assert!(serde_json::to_string(&view(&a, &ida, &ws).unwrap()).unwrap().contains(r#""shared":true"#));
        assert!(!serde_json::to_string(&view(&b, &idb, &ws).unwrap()).unwrap().contains("shared"));
        assert!(!std::fs::read_to_string(b.join(&idb).join("record.json")).unwrap().contains("shared"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_file_that_two_chats_write_in_turns_is_shared() {
        let (base, ws, [a, b]) = two("turns");
        let (f, g) = (ws.join("f.txt"), ws.join("g.txt"));
        std::fs::write(&f, "0").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        tool(&mut ra, &f, "a");
        tool(&mut ra, &f, "aa");
        tool(&mut rb, &f, "aa b");
        tool(&mut ra, &f, "aa b a");
        tool(&mut ra, &g, "a");
        // Its own command, which began before another chat's change.
        let run = starts(&mut ra, &ws);
        std::fs::write(&g, "a, formatted").unwrap();
        assert_eq!(ends(&mut ra, &run), ["edited g.txt"]);
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["edited f.txt*", "created g.txt"]);
        let e = to_prove(&a, &ida).err().unwrap().to_string();
        assert!(e.starts_with("another chat may have changed ") && e.ends_with("f.txt too, so this reply's own change can't be tested"), "{e}");
        assert_eq!(left_alone(&a, &ida, &ws, false), ["f.txt: another chat may have changed it too, left as it is"]);
        assert_eq!((text(&f), g.exists()), ("aa b a".into(), false));
        assert_eq!(left_alone(&a, &ida, &ws, true), Vec::<String>::new());
        assert_eq!((text(&f), text(&g)), ("aa b a".into(), "a, formatted".into()));
        let (idb, list) = listed(&b, rb, &ws);
        assert_eq!(list, ["edited f.txt"]);
        assert_eq!(left_alone(&b, &idb, &ws, false), ["f.txt: changed since, left as it is"]);

        // Something that the user did in between is no reason, as ever.
        let mut ra = Recorder::new(&a);
        tool(&mut ra, &g, "a1");
        std::fs::write(&g, "a1 user").unwrap();
        tool(&mut ra, &g, "a2");
        assert_eq!(listed(&a, ra, &ws).1, ["edited g.txt"]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_reply_only_answers_for_what_it_left() {
        let (base, ws, [a, b]) = two("left");
        let (f, g) = (ws.join("f.rs"), ws.join("g.rs"));
        std::fs::write(&f, "old\n").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        tool(&mut ra, &f, "of a\n");
        tool(&mut ra, &g, "of a\n");
        let state = ra.state();
        ra.add_runs(proof::runs("cargo test", Some(0), "test result: ok. 1 passed"), state.clone(), "");
        tool(&mut rb, &f, "of b\n");
        // Even while b's command runs, nobody knows more than that it may have been it.
        let run = starts(&mut rb, &ws);
        std::fs::write(&g, "of b's command\n").unwrap();
        assert_eq!(ra.state(), state);
        assert_eq!(ra.evidence("").unwrap().0.status(), "passed", "a's tests saw a's code");
        let cut = ra.so_far().unwrap();
        ends(&mut rb, &run);
        assert_eq!(ra.so_far().as_ref(), Some(&cut));
        for id in [cut, listed(&a, ra, &ws).0] {
            let files = diff(&a, &[TurnMark { id: id.clone(), start: 0, end: 1 }], &ws);
            assert!(files.len() == 2 && files.iter().all(|f| f.diff.contains("+of a") && !f.diff.contains("of b")), "{files:?}");
            assert_eq!(left_alone(&a, &id, &ws, false), ["f.rs: changed since, left as it is", "g.rs: changed since, left as it is"]);
        }
        assert_eq!((text(&f), text(&g)), ("of b\n".into(), "of b's command\n".into()));
        // Once b's changes are taken back, a's can go too.
        let (idb, _) = listed(&b, rb, &ws);
        assert!(left_alone(&b, &idb, &ws, false).is_empty());
        let id = std::fs::read_dir(&a).unwrap().flatten().next().unwrap().file_name().into_string().unwrap();
        assert!(left_alone(&a, &id, &ws, false).is_empty());
        assert_eq!((text(&f), g.exists()), ("old\n".into(), false));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_failed_attempt_does_not_take_another_chats_work_along() {
        let (base, ws, [a, b]) = two("climb");
        let names = ["own", "since", "mixed", "made", "gone", "server"];
        let [own, since, mixed, made, gone, server] = names.map(|n| ws.join(format!("{n}.py")));
        for p in [&own, &since, &mixed, &gone] {
            std::fs::write(p, "0").unwrap();
        }
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        // A server of b, which has been looked at.
        let running = starts(&mut rb, &ws);
        running.goes_on();
        assert!(ends(&mut rb, &running).is_empty());

        for p in [&own, &since, &made] {
            tool(&mut ra, p, "bad");
        }
        let run = starts(&mut ra, &ws);
        std::fs::remove_file(&gone).unwrap();
        std::fs::write(&server, "x").unwrap();
        tool(&mut rb, &mixed, "b");
        std::fs::write(&mixed, "b and a's command").unwrap();
        assert_eq!(ends(&mut ra, &run), ["created server.py", "deleted gone.py", "edited mixed.py"]);
        tool(&mut rb, &since, "bad, then b");
        tool(&mut rb, &made, "bad, then b");
        tool(&mut rb, &gone, "back");
        let mut problems = ra.rollback();
        problems.sort();
        let said: Vec<_> = problems.iter().map(|p| p.rsplit(['/', '\\']).next().unwrap()).collect();
        assert_eq!(said, [
            "gone.py was left as it is: another chat may have changed it since",
            "made.py was left as it is: another chat may have changed it since",
            "mixed.py was left as it is: another chat may have changed it too",
            "server.py was left as it is: a command of another chat ran at the same time and may have changed it",
            "since.py was left as it is: another chat may have changed it since",
        ]);
        let now = || [&own, &since, &mixed, &made, &gone, &server].map(|p| text(p));
        assert_eq!(now(), ["0", "bad, then b", "b and a's command", "bad, then b", "back", "x"]);
        assert!(ra.evidence("").is_none(), "the next attempt has changed nothing yet");

        // It starts from there, and what it does itself can be undone.
        tool(&mut ra, &own, "bad again");
        tool(&mut ra, &server, "y");
        assert!(ra.evidence("").is_some());
        assert_eq!(ra.rollback(), Vec::<String>::new());
        assert_eq!(now(), ["0", "bad, then b", "b and a's command", "bad, then b", "back", "x"]);

        // The files that still hold something of the first attempt stay in the list.
        tool(&mut ra, &own, "good");
        tool(&mut ra, &since, "b and good");
        drop(running);
        let (id, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["deleted gone.py", "created made.py", "edited mixed.py*", "edited own.py", "created server.py", "edited since.py*"]);
        let why = left_alone(&a, &id, &ws, false);
        assert_eq!(why.len(), 4, "{why:?}");
        assert_eq!(now(), ["0", "b and good", "b and a's command", "bad, then b", "back", "(none)"]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_server_and_another_chats_command() {
        let (base, ws, [a, b]) = two("server");
        let (package, log, late) = (ws.join("package.json"), ws.join("server.log"), ws.join("late.txt"));
        std::fs::write(&package, "{}").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        let server = starts(&mut ra, &ws);
        server.goes_on();
        std::fs::write(&log, "up").unwrap();
        // In its first seconds nobody can tell.
        let run = starts(&mut rb, &ws);
        std::fs::write(&late, "x").unwrap();
        assert_eq!(ends(&mut rb, &run), ["created late.txt"]);
        assert_eq!(ends(&mut ra, &server), ["created late.txt", "created server.log"]);
        // An hour later.
        let run = starts(&mut rb, &ws);
        std::fs::write(&package, "installed").unwrap();
        std::fs::write(&log, "up\nGET /").unwrap();
        assert_eq!(ends(&mut rb, &run), ["edited package.json", "edited server.log"]);
        // It is stopped, while its reply still runs.
        std::fs::write(ws.join("bye.txt"), "x").unwrap();
        server.over(false);
        assert_eq!(ends(&mut ra, &server), ["created bye.txt", "created server.log"]);
        let (idb, list) = listed(&b, rb, &ws);
        assert_eq!(list, ["created late.txt*", "edited package.json", "edited server.log*"]);
        assert_eq!(listed(&a, ra, &ws).1, ["created bye.txt", "created late.txt*", "created server.log*"]);
        assert_eq!(left_alone(&b, &idb, &ws, false).len(), 2);
        assert_eq!(text(&package), "{}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_stopped_command_is_looked_at_with_other_chats_in_mind() {
        let (base, ws, [a, b]) = two("stopped");
        let (f, g, h) = (ws.join("f.txt"), ws.join("g.txt"), ws.join("h.txt"));
        std::fs::write(&f, "0").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        starts(&mut ra, &ws);
        std::fs::write(&g, "command").unwrap();
        tool(&mut rb, &f, "b");
        // Until somebody has looked, it may have written what b's command finds.
        let run = starts(&mut rb, &ws);
        std::fs::write(&h, "b's command").unwrap();
        ends(&mut rb, &run);
        assert_eq!(listed(&a, ra, &ws).1, ["created g.txt", "created h.txt*"]);
        assert_eq!(listed(&b, rb, &ws).1, ["edited f.txt", "created h.txt*"]);
        // It is over now, so the next one is alone.
        let mut rb = Recorder::new(&b);
        let run = starts(&mut rb, &ws);
        std::fs::write(&h, "again").unwrap();
        ends(&mut rb, &run);
        assert_eq!(listed(&b, rb, &ws).1, ["edited h.txt"]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_command_that_moves_what_another_chat_works_on() {
        let (base, ws, [a, b]) = two("moved");
        let (old, new) = (ws.join("old"), ws.join("new"));
        let name = |r: &str| ws.join(r);
        let begin = |files: &[&str]| {
            let _ = std::fs::remove_dir_all(&new);
            std::fs::create_dir_all(&old).unwrap();
            files.iter().for_each(|f| std::fs::write(old.join(f), "0").unwrap());
            (Recorder::new(&a), Recorder::new(&b))
        };
        // Alone, all of it goes back.
        let (mut ra, _) = begin(&["x.txt", "y.txt"]);
        let run = starts(&mut ra, &ws);
        std::fs::rename(&old, &new).unwrap();
        ends(&mut ra, &run);
        assert_eq!(ra.rollback(), Vec::<String>::new());
        assert!(old.join("x.txt").exists() && !new.exists());

        // b changed a file in it, and the only copy of that is at the new place now.
        let (mut ra, mut rb) = begin(&["x.txt", "y.txt"]);
        let run = starts(&mut ra, &ws);
        tool(&mut rb, &name("old/x.txt"), "b");
        std::fs::rename(&old, &new).unwrap();
        ends(&mut ra, &run);
        assert_eq!(ra.rollback().len(), 3);
        assert_eq!((text(&name("new/x.txt")), text(&name("old/y.txt"))), ("b".into(), "0".into()));
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["created new/x.txt*", "created new/y.txt*", "deleted old/x.txt*"]);
        assert_eq!(left_alone(&a, &ida, &ws, false).len(), 3);
        assert_eq!(text(&name("new/x.txt")), "b");

        // b made a file in it, which no checkpoint has ever seen there.
        let _ = std::fs::remove_dir_all(&old);
        let (mut ra, mut rb) = begin(&["y.txt"]);
        let run = starts(&mut ra, &ws);
        tool(&mut rb, &name("old/made.txt"), "b");
        std::fs::rename(&old, &new).unwrap();
        ends(&mut ra, &run);
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["created new/made.txt*", "created new/y.txt*", "deleted old/y.txt"]);
        assert_eq!(left_alone(&a, &ida, &ws, false).len(), 2);
        assert_eq!((text(&name("new/made.txt")), text(&name("old/y.txt"))), ("b".into(), "0".into()));

        // The command put it where another file was.
        let _ = std::fs::remove_dir_all(&old);
        let kept = name("kept.txt");
        std::fs::write(&kept, "kept").unwrap();
        let (mut ra, mut rb) = begin(&["x.txt", "y.txt"]);
        let run = starts(&mut ra, &ws);
        tool(&mut rb, &name("old/x.txt"), "b");
        std::fs::rename(old.join("x.txt"), &kept).unwrap();
        std::fs::remove_file(old.join("y.txt")).unwrap();
        ends(&mut ra, &run);
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["edited kept.txt*", "deleted old/x.txt*", "deleted old/y.txt"]);
        assert_eq!(left_alone(&a, &ida, &ws, false).len(), 2);
        assert_eq!((text(&kept), text(&name("old/y.txt"))), ("b".into(), "0".into()));
        std::fs::remove_file(&kept).unwrap();

        // What b had done before the command is in its checkpoint, so it can go back too.
        let _ = std::fs::remove_dir_all(&old);
        let (mut ra, mut rb) = begin(&["x.txt"]);
        tool(&mut rb, &name("old/x.txt"), "b");
        let run = starts(&mut ra, &ws);
        std::fs::rename(&old, &new).unwrap();
        ends(&mut ra, &run);
        let (ida, _) = listed(&a, ra, &ws);
        assert!(left_alone(&a, &ida, &ws, false).is_empty());
        assert_eq!((text(&name("old/x.txt")), new.exists()), ("b".into(), false));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn what_a_command_moved_is_not_lost() {
        let (base, ws, [a, b]) = two("only");
        let (old, new) = (ws.join("old.txt"), ws.join("new.txt"));
        let begin = || {
            let _ = std::fs::remove_file(&new);
            std::fs::write(&old, "user").unwrap();
            (Recorder::new(&a), Recorder::new(&b))
        };
        let moves = |r: &mut Recorder| {
            let run = starts(r, &ws);
            std::fs::rename(&old, &new).unwrap();
            run
        };
        let both = || (text(&old), text(&new));
        // b puts something in the old place, so what was there is only at the new one.
        let (mut ra, mut rb) = begin();
        let run = moves(&mut ra);
        ends(&mut ra, &run);
        tool(&mut rb, &old, "b");
        let left = ra.rollback();
        assert!(left.iter().any(|l| l.ends_with("new.txt was left as it is: it holds the only copy of what was in another file")), "{left:?}");
        assert_eq!((left.len(), both()), (2, ("b".into(), "user".into())));

        // The same with Revert, which says it before it does anything.
        let (mut ra, mut rb) = begin();
        let run = moves(&mut ra);
        ends(&mut ra, &run);
        let (ida, list) = listed(&a, ra, &ws);
        assert_eq!(list, ["created new.txt", "deleted old.txt"]);
        tool(&mut rb, &old, "b");
        let why = ["old.txt: changed since, left as it is", "new.txt: holds the only copy of what was in another file, left as it is"];
        let dry: Vec<_> = revert(&a, &ida, &ws, false, true).unwrap().into_iter().map(|s| format!("{}: {}", s.path, s.skipped.unwrap())).collect();
        assert_eq!((dry, left_alone(&a, &ida, &ws, false), both()), (why.map(String::from).to_vec(), why.map(String::from).to_vec(), ("b".into(), "user".into())));
        // When b's is gone again, all of it can go back.
        std::fs::remove_file(&old).unwrap();
        assert!(left_alone(&a, &ida, &ws, false).is_empty());
        assert_eq!(both(), ("user".into(), "(none)".into()));
        // Now b takes the new place, and the change can't be brought back.
        tool(&mut rb, &new, "b");
        assert_eq!(left_alone(&a, &ida, &ws, true).len(), 2);
        assert_eq!(both(), ("user".into(), "b".into()));

        // It is b's work that was moved, and a itself took the place while its command ran.
        let (mut ra, mut rb) = begin();
        tool(&mut rb, &old, "b");
        let run = moves(&mut ra);
        tool(&mut ra, &old, "a");
        ends(&mut ra, &run);
        assert_eq!((ra.rollback().len(), both()), (1, ("(none)".into(), "b".into())));
        // The same when the command itself put something else in the old place.
        let (mut ra, mut rb) = begin();
        let run = starts(&mut ra, &ws);
        tool(&mut rb, &old, "b");
        std::fs::rename(&old, &new).unwrap();
        std::fs::write(&old, "a").unwrap();
        ends(&mut ra, &run);
        ra.rollback();
        assert_eq!(text(&new), "b");
        // A copy of b's work is no reason: that is still where b left it.
        let (mut ra, mut rb) = begin();
        tool(&mut rb, &old, "b");
        let run = starts(&mut ra, &ws);
        std::fs::copy(&old, &new).unwrap();
        ends(&mut ra, &run);
        assert_eq!((ra.rollback().len(), both()), (0, ("b".into(), "(none)".into())));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn what_a_command_holds_for_a_moment_is_never_brought_back() {
        let (base, ws, [a, b]) = two("moment");
        let (f, tmp, own) = (ws.join("f.txt"), ws.join("f.txt.tmp"), ws.join("own.txt"));
        std::fs::write(&f, "0").unwrap();
        // b's command does something with the file and puts it back, and a's begins in between.
        // Returns what a's rollback left alone.
        let play = |there: &dyn Fn(), back: &dyn Fn()| {
            let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
            let of_b = starts(&mut rb, &ws);
            there();
            let of_a = starts(&mut ra, &ws);
            back();
            assert_eq!(ends(&mut rb, &of_b), Vec::<String>::new(), "all is as it was");
            std::fs::write(&own, "a").unwrap();
            ends(&mut ra, &of_a);
            let mut left = ra.rollback();
            left.sort();
            left.iter().map(|l| l.rsplit(['/', '\\']).next().unwrap().to_string()).collect::<Vec<_>>()
        };
        let why = |f: &str| format!("{f} was left as it is: another chat may have changed it too");
        assert_eq!(play(&|| std::fs::write(&f, "half").unwrap(), &|| std::fs::write(&f, "0").unwrap()), [why("f.txt")]);
        assert_eq!((text(&f), own.exists()), ("0".into(), false));
        // Now a file is gone that a's command saw, and it could have moved that one. So what
        // it wrote stays as well.
        assert_eq!(play(&|| std::fs::rename(&f, &tmp).unwrap(), &|| std::fs::rename(&tmp, &f).unwrap()), [why("f.txt"), why("f.txt.tmp"), why("own.txt")]);
        assert_eq!((text(&f), tmp.exists(), text(&own)), ("0".into(), false, "a".into()));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_chats_diff_leaves_out_what_another_one_did_in_between() {
        let (base, ws, [a, b]) = two("between");
        let f = ws.join("f.txt");
        let lines = |marks: &[(usize, &str)]| -> String {
            (1..=30).map(|n| marks.iter().find(|(at, _)| *at == n).map_or(format!("{n}\n"), |(_, m)| format!("{m}\n"))).collect()
        };
        std::fs::write(&f, lines(&[])).unwrap();
        let reply = |chat: &Path, content: String| {
            let mut r = Recorder::new(chat);
            tool(&mut r, &f, &content);
            TurnMark { id: listed(chat, r, &ws).0, start: 0, end: 1 }
        };
        let mut turns = vec![reply(&a, lines(&[(3, "a1")])), reply(&a, lines(&[(3, "a2")]))];
        // What the user does in between counts as before.
        std::fs::write(&f, lines(&[(3, "a2"), (10, "user")])).unwrap();
        turns.push(reply(&a, lines(&[(3, "a2"), (10, "user"), (12, "a3")])));
        let of_b = reply(&b, lines(&[(3, "a2"), (10, "user"), (12, "a3"), (20, "b")]));
        turns.push(reply(&a, lines(&[(3, "a2"), (10, "user"), (12, "a3"), (20, "b"), (28, "a4")])));
        let d = diff(&a, &turns, &ws);
        assert_eq!((d.len(), d[0].kind, d[0].added, d[0].removed), (1, "edited", 4, 4));
        let changed: Vec<_> = d[0].diff.lines().filter(|l| l.starts_with(['+', '-', '@'])).collect();
        assert_eq!(changed, ["@@ -1 +1 @@", "-3", "+a2", "@@ -7 +7 @@", "-10", "+user", "-12", "+a3", "@@ -25 +25 @@", "-28", "+a4"]);
        assert_eq!(diff(&b, &[of_b], &ws)[0].added, 1);
        // Taken back by the next reply: nothing is left of it.
        turns.push(reply(&a, lines(&[(3, "a2"), (10, "user"), (12, "a3"), (20, "b")])));
        assert_eq!(diff(&a, &turns, &ws)[0].added, 3);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_regenerated_reply_starts_anew_where_another_chat_was() {
        let (base, ws, [a, b]) = two("again");
        let (f, g) = (ws.join("f.txt"), ws.join("g.txt"));
        for p in [&f, &g] {
            std::fs::write(p, "0").unwrap();
        }
        let (mut one, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        tool(&mut one, &f, "a");
        tool(&mut rb, &f, "a b");
        tool(&mut one, &f, "a b a");
        tool(&mut one, &g, "a");
        let (one, list) = listed(&a, one, &ws);
        assert_eq!(list, ["edited f.txt*", "edited g.txt"]);
        // Not touched again: it stays as it is.
        let mut two = Recorder::new(&a);
        two.take_over(&a, &[one.clone()]).unwrap();
        tool(&mut two, &g, "aa");
        let (two, list) = listed(&a, two, &ws);
        assert_eq!(list, ["edited f.txt*", "edited g.txt"]);
        // Changed again: this reply's own part can be reverted.
        let mut three = Recorder::new(&a);
        three.take_over(&a, &[two]).unwrap();
        tool(&mut three, &f, "a b a a");
        let (three, list) = listed(&a, three, &ws);
        assert_eq!(list, ["edited f.txt", "edited g.txt"]);
        assert!(left_alone(&a, &three, &ws, false).is_empty());
        assert_eq!((text(&f), text(&g)), ("a b a".into(), "0".into()));
        assert!(!std::fs::read_dir(a.join(&three)).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "found")));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_revert_is_known_to_the_other_chats() {
        let (base, ws, [a, b]) = two("revert-seen");
        let f = ws.join("f.txt");
        std::fs::write(&f, "0").unwrap();
        let (mut ra, mut rb) = (Recorder::new(&a), Recorder::new(&b));
        tool(&mut ra, &f, "a");
        let (ida, _) = listed(&a, ra, &ws);
        let run = starts(&mut rb, &ws);
        assert!(left_alone(&a, &ida, &ws, false).is_empty());
        assert_eq!(ends(&mut rb, &run), Vec::<String>::new());
        assert_eq!(text(&f), "0");
        // Deleted while b's reply runs: its command still isn't blamed.
        let run = starts(&mut rb, &ws);
        assert!(left_alone(&a, &ida, &ws, true).is_empty());
        journal::forget(&chat_of(&a));
        assert_eq!(ends(&mut rb, &run), Vec::<String>::new());
        assert_eq!(text(&f), "a");
        let _ = std::fs::remove_dir_all(base);
    }
}
