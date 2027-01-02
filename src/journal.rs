//! Which chat changed which file, for as long as this Noesys runs.
//!
//! Several chats can work in one folder at the same time. What a reply lists as its
//! changes, "Revert" and the rollback of Climb must cover what that chat did, and never
//! what another one did meanwhile. So a change is booked to a chat as far as that is
//! certain, and only certain changes are reverted. The others are listed as shared.
//!
//! A tool says what it writes, so its changes are certain: it knows what the file held
//! and what it left, and no other chat's tool gets to the file in between (see `hold`).
//!
//! What a command changed is found by comparing the folder before and after (see
//! checkpoint.rs), and that shows what others did meanwhile as well:
//! - What certain changes of others explain, without a gap, is theirs and not the command's.
//! - Where another chat changed the file too, it is shared.
//! - Where a command of another chat may have done it, it is shared: one that ran at the
//!   same time in a folder that holds the file, unless it began later, when the file already
//!   looked like that.
//! - One that has ended has told what it changed, but not what it put back. If a file was
//!   different for a moment just when the checkpoint was taken, that moment is no state to
//!   go back to: it is shared as well.
//! - When a file is gone that another chat was working on, the command may have moved it. So
//!   whatever it wrote is shared, or a revert could undo the other chat's work there.
//! - What a command moved without changing it can go back, but not when another chat has put
//!   something else in the old place. Then it stays at the new one (see changes.rs).
//!
//! A command in the background can run for hours, like a server. If it counted like the
//! others, nothing that commands of other chats do could be reverted until it ends. So it
//! counts in full until the first look at what it did, some seconds after its start. From
//! then on it counts for the files that it had changed by then, and for the folders in which
//! those were many (a cache, a build). It counts in full again when it ended by itself and
//! nobody looked: servers don't do that. What is left is a server that writes another file
//! just while a command of another chat runs, which is then booked to that chat. "Revert"
//! shows its files first and can be taken back, so there this is good enough. Climb asks
//! nobody, so it leaves such files alone.
//!
//! Locks are taken in this order, and never the other way: a chat's recorder
//! (`ToolCtx::changes`), a file (`hold`), the journal itself.

use crate::checkpoint::{Checkpoint, Look};
use crate::permissions::{asked_path, real_path};
use crate::tools::ToolCtx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::SystemTime;

/// Files that are remembered. Beyond that, those that were changed longest ago go.
const MAX_FILES: usize = 20_000;
/// Chats that are remembered for one file.
const MAX_CHATS: usize = 16;
/// Commands that are remembered because nobody saw what they did.
const MAX_ENDED: usize = 100;
/// A server that changed more files than this in one folder has others there, too.
const FEW: usize = 5;

/// What happened to a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Created,
    Edited,
    Deleted,
}

/// The newest change that a chat made to a file.
#[derive(Clone, Debug)]
pub struct Touch {
    pub chat: String,
    pub kind: Kind,
    /// In ms, like `now_ms` of the web UI.
    pub at: i64,
    /// The chat that asks hasn't read the file since.
    pub unseen: bool,
}

/// The newest change of `path` by each other chat, newest first. The user may not have been asked
/// about it yet.
pub fn by_others(ctx: &ToolCtx, path: &Path) -> Vec<Touch> {
    if ctx.chat.is_empty() { Vec::new() } else { by_others_at(ctx, &asked_path(path, &ctx.cwd)) }
}

/// The same for a path that is the real one already. It doesn't look at the disk when no other
/// chat changed the file: a command can change thousands.
pub fn by_others_at(ctx: &ToolCtx, real: &Path) -> Vec<Touch> {
    let key = key(real);
    if ctx.chat.is_empty() || journal().by_others(&ctx.chat, &key, None).is_empty() {
        return Vec::new(); // also in the terminal, which has one chat only
    }
    let seen = ctx.last_seen(real);
    journal().by_others(&ctx.chat, &key, seen)
}

/// What a file holds, short enough to keep. None when it doesn't exist.
pub type Print = Option<u64>;

/// Counts what happens, to know what came first: the computer's clock can be set back, and
/// files can come with an old date.
static TICK: AtomicU64 = AtomicU64::new(0);

pub fn tick() -> u64 {
    TICK.fetch_add(1, Ordering::SeqCst) + 1
}

/// One name for each file. `real` comes from `real_path`, or from a checkpoint.
pub fn key(real: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) { real.to_string_lossy().to_lowercase().into() } else { real.to_path_buf() }
}

/// None when nothing did.
pub fn kind(found: Print, left: Print) -> Option<Kind> {
    match (found, left) {
        (None, Some(_)) => Some(Kind::Created),
        (Some(_), None) => Some(Kind::Deleted),
        _ if found == left => None,
        _ => Some(Kind::Edited),
    }
}

// ---------------------------------------------------------------- one at a time

/// The files that somebody works on right now.
static BUSY: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static FREED: Condvar = Condvar::new();

/// Until it is dropped, the tools of other chats don't get to the file. For the work on the
/// file alone: not across an await, and never two at the same time.
pub struct Held {
    pub path: PathBuf,
    key: PathBuf,
}

pub fn hold(path: &Path) -> Held {
    Held::new(real_path(path))
}

impl Held {
    /// For a path that is the real one already.
    pub fn new(path: PathBuf) -> Held {
        let key = key(&path);
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        while !busy.insert(key.clone()) {
            busy = FREED.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        Held { path, key }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        BUSY.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        FREED.notify_all();
    }
}

// ---------------------------------------------------------------- what is known

struct Change {
    /// Empty when the chat was deleted.
    chat: String,
    kind: Kind,
    at: i64,
    tick: u64,
    /// The file right after it; None when it was gone.
    look: Option<Look>,
    /// What the file held then; None when that is not known.
    left: Option<Print>,
}

/// Certain changes in a row, each of which found what the one before it left.
struct Row {
    /// The first one was made after this.
    since: u64,
    /// What the file held then.
    found: Print,
}

struct File {
    /// The newest change of each chat, oldest first. Never empty.
    by: Vec<Change>,
    /// What the last one left; None when that is not known.
    left: Option<Print>,
    /// The changes that led there; None when the last one is not certain.
    row: Option<Row>,
}

impl File {
    fn last(&self) -> u64 {
        self.by.last().map_or(0, |c| c.tick)
    }

    /// The certain changes lead to `left` from what the file held at `since`.
    fn unbroken(&self, since: u64, found: Print) -> bool {
        self.row.as_ref().is_some_and(|r| self.last() > since && (r.since <= since || r.found == found))
    }
}

/// How far a command has been looked at.
enum Stage {
    /// It hasn't begun: the checkpoint is being taken.
    Waiting,
    /// Not at all.
    New,
    /// It runs on after a look. These files are its own, and all that are in these folders.
    Server(HashSet<PathBuf>),
    /// It ended by itself after that look.
    Unseen,
    /// What it changed is booked.
    Done,
}

impl Stage {
    fn suspicion(&self, key: &Path) -> Suspicion {
        match self {
            Stage::Waiting | Stage::Done => Suspicion::None,
            Stage::Server(own) if !own.contains(key) && !key.parent().is_some_and(|p| own.contains(p)) => Suspicion::Slight,
            _ => Suspicion::Strong,
        }
    }
}

struct Running {
    id: u64,
    chat: String,
    root: PathBuf,
    folder: Option<Arc<Checkpoint>>,
    stage: Stage,
    /// It goes on after the first look.
    background: bool,
    /// When the program ended, if somebody said so.
    over: u64,
    /// The folders of other chats' commands that ran when its checkpoint was taken, and have
    /// ended since. Each as it was before that command.
    before: Vec<Arc<Checkpoint>>,
}

/// A command of which nobody saw all that it did.
struct Ended {
    chat: String,
    root: PathBuf,
    until: u64,
    stage: Stage,
}

/// May a command of another chat have changed a file?
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Suspicion {
    None,
    /// Only one that looks like a server ran.
    Slight,
    Strong,
}

/// Whose is a change that was found after a command?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Whose {
    /// It is booked already, to whoever made it.
    Booked,
    Own,
    /// Its own as far as anybody can tell, but another chat's server ran as well.
    Likely,
    /// Another chat changed the file too, or may have.
    Shared,
}

/// A file that is not as it was.
struct Place<'a> {
    real: &'a Path,
    key: &'a Path,
    /// What it looks like now.
    look: Option<Look>,
    /// When it was looked at before that: between these two.
    then: (u64, u64),
}

#[derive(Default)]
struct Journal {
    files: HashMap<PathBuf, File>,
    runs: Vec<Running>,
    ended: Vec<Ended>,
    /// When the newest change was made that is no longer remembered, for the two chats
    /// with the newest ones: enough to know it for "any chat but this one".
    lost: Vec<(String, u64)>,
}

static JOURNAL: LazyLock<Mutex<Journal>> = LazyLock::new(Mutex::default);

fn journal() -> MutexGuard<'static, Journal> {
    JOURNAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `Journal::note` writes down.
struct Entry<'a> {
    chat: &'a str,
    key: &'a Path,
    kind: Kind,
    /// The file held this at that time.
    since: u64,
    found: Print,
    /// None: not known.
    left: Option<Print>,
    look: Option<Look>,
    certain: bool,
    tick: u64,
}

impl Journal {
    fn note(&mut self, e: Entry) {
        let change = Change { chat: e.chat.to_string(), kind: e.kind, at: now_ms(), tick: e.tick, look: e.look, left: e.left };
        let new = Row { since: e.since, found: e.found };
        let mut old = None;
        match self.files.get_mut(e.key) {
            Some(f) => {
                let goes_on = f.left == Some(e.found) || f.unbroken(e.since, e.found);
                f.row = match f.row.take().filter(|_| goes_on) {
                    _ if !e.certain => None,
                    Some(row) => Some(row),
                    // Something since then was not certain. The row begins after that.
                    None if f.last() > e.since => f.left.map(|found| Row { since: f.last(), found }),
                    None => Some(new),
                };
                f.left = e.left;
                f.by.retain(|c| c.chat != e.chat);
                f.by.push(change);
                if f.by.len() > MAX_CHATS {
                    old = Some(f.by.remove(0));
                }
            }
            None => {
                self.files.insert(e.key.to_path_buf(), File { by: vec![change], left: e.left, row: e.certain.then_some(new) });
                self.bound(MAX_FILES);
            }
        }
        old.into_iter().for_each(|c| self.lose(c.chat, c.tick));
    }

    /// Forget the quarter that was changed longest ago when there are more than `most`.
    fn bound(&mut self, most: usize) {
        if self.files.len() <= most {
            return;
        }
        let mut ticks: Vec<u64> = self.files.values().map(File::last).collect();
        let last = most / 4 + self.files.len() - most - 1;
        let (_, until, _) = ticks.select_nth_unstable(last);
        let until = *until;
        let mut lost = Vec::new();
        self.files.retain(|_, f| {
            let stays = f.last() > until;
            if !stays {
                lost.extend(f.by.drain(..).map(|c| (c.chat, c.tick)));
            }
            stays
        });
        lost.into_iter().for_each(|(chat, tick)| self.lose(chat, tick));
    }

    fn lose(&mut self, chat: String, tick: u64) {
        match self.lost.iter_mut().find(|(c, _)| *c == chat) {
            Some((_, t)) => *t = tick.max(*t),
            None => self.lost.push((chat, tick)),
        }
        self.lost.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
        self.lost.truncate(2);
    }

    /// Another chat made a change to the file after `since`.
    fn others(&self, chat: &str, key: &Path, since: u64) -> bool {
        self.files.get(key).is_some_and(|f| f.by.iter().any(|c| c.chat != chat && c.tick > since))
    }

    /// May a command of another chat have changed the file since it was looked at?
    fn suspicion(&self, chat: &str, file: &Place) -> Suspicion {
        let (since, ready) = file.then;
        if self.lost.iter().any(|(c, t)| c != chat && *t > since) {
            return Suspicion::Strong;
        }
        // It looked like that already when that one began. If that was earlier than `then`, it
        // may have changed it there and back.
        let after = |r: &Running| r.folder.as_ref().is_some_and(|f| f.since > ready && f.look(file.real) == file.look);
        let running = self.runs.iter().filter(|r| r.chat != chat && file.key.starts_with(&r.root) && !after(r)).map(|r| r.stage.suspicion(file.key));
        let ended = self.ended.iter().filter(|e| e.chat != chat && e.until > since && file.key.starts_with(&e.root)).map(|e| e.stage.suspicion(file.key));
        running.chain(ended).max().unwrap_or(Suspicion::None)
    }

    fn run(&self, folder: &Checkpoint) -> Option<usize> {
        self.runs.iter().position(|r| r.folder.as_ref().is_some_and(|f| std::ptr::eq(Arc::as_ptr(f), folder)))
    }

    /// Was the file different when the checkpoint was taken, because a command of another chat
    /// was at work? That command has ended and changed nothing in the end, as far as is known.
    fn halfway(&self, folder: &Checkpoint, file: &Place) -> bool {
        let look = folder.look(file.real);
        let mut before = self.run(folder).into_iter().flat_map(|i| &self.runs[i].before);
        before.any(|f| file.key.starts_with(key(f.root())) && f.look(file.real) != look)
    }

    /// See the function of that name.
    fn whose(&self, chat: &str, file: &Place, folder: &Checkpoint, was: Print, is: Print) -> Whose {
        let (since, known) = (folder.since, self.files.get(file.key));
        // What was done before the command looked at the file is in its checkpoint.
        if let Some(f) = known.filter(|f| f.last() > since && f.left != Some(was)) {
            let own = f.by.last().is_some_and(|c| c.chat == chat);
            if f.left == Some(is) && (own || f.unbroken(since, was)) {
                return Whose::Booked;
            }
            if self.others(chat, file.key, since) {
                return Whose::Shared;
            }
        }
        // Did somebody leave it as the checkpoint saw it?
        if !known.is_some_and(|f| f.left == Some(was) || f.unbroken(since, was)) && self.halfway(folder, file) {
            return Whose::Shared;
        }
        match self.suspicion(chat, file) {
            Suspicion::None => Whose::Own,
            Suspicion::Slight => Whose::Likely,
            Suspicion::Strong => Whose::Shared,
        }
    }

    fn by_others(&self, chat: &str, key: &Path, seen: Option<(u64, Option<Look>)>) -> Vec<Touch> {
        let others = self.files.get(key).into_iter().flat_map(|f| f.by.iter().rev()).filter(|c| c.chat != chat && !c.chat.is_empty());
        // One that a command made is known some time later: then the file says whether it
        // was there already.
        let known = |c: &Change| seen.is_some_and(|(tick, look)| tick >= c.tick || look == c.look);
        others.map(|c| Touch { chat: c.chat.clone(), kind: c.kind, at: c.at, unseen: !known(c) }).collect()
    }

    /// Its changes stay, without its name: a command that runs must still not be taken for
    /// the one that made them.
    fn forget(&mut self, chat: &str) {
        self.files.values_mut().flat_map(|f| f.by.iter_mut()).filter(|c| c.chat == chat).for_each(|c| c.chat.clear());
        self.ended.iter_mut().filter(|e| e.chat == chat).for_each(|e| e.chat.clear());
        let lost: Vec<_> = std::mem::take(&mut self.lost);
        lost.into_iter().for_each(|(c, tick)| self.lose(if c == chat { String::new() } else { c }, tick));
    }

    /// A command of `chat` comes: its checkpoint is taken next.
    fn comes(&mut self, chat: &str, root: PathBuf) -> u64 {
        let id = tick();
        self.runs.push(Running { id, chat: chat.to_string(), root, folder: None, stage: Stage::Waiting, background: false, over: 0, before: Vec::new() });
        id
    }

    fn starts(&mut self, id: u64, folder: Option<Arc<Checkpoint>>) {
        if let Some(r) = self.runs.iter_mut().find(|r| r.id == id) {
            (r.folder, r.stage) = (folder, Stage::New);
        }
    }

    fn goes_on(&mut self, id: u64) {
        if let Some(r) = self.runs.iter_mut().find(|r| r.id == id) {
            r.background = true;
        }
    }

    fn over(&mut self, id: u64, by_itself: bool) {
        if let Some(r) = self.runs.iter_mut().find(|r| r.id == id) {
            (r.background, r.over) = (false, tick());
            if by_itself && matches!(r.stage, Stage::Server(_)) {
                r.stage = Stage::Unseen;
            }
        }
    }

    /// See the function of that name.
    fn looked(&mut self, folder: &Arc<Checkpoint>, at: u64, files: HashSet<PathBuf>) {
        let Some(i) = self.run(folder) else { return };
        let r = &mut self.runs[i];
        if matches!(r.stage, Stage::Done) {
            return; // the last look was faster than the first one
        }
        r.stage = if r.background {
            Stage::Server(with_folders(files))
        } else if r.over > at {
            Stage::Unseen // it ended just then, so there may be more
        } else {
            Stage::Done
        };
        if matches!(r.stage, Stage::Done) {
            // Those whose checkpoint was taken meanwhile can have seen its files half done.
            let (chat, root) = (r.chat.clone(), r.root.clone());
            let near = |r: &Running| r.root.starts_with(&root) || root.starts_with(&r.root);
            let later = |r: &Running| r.folder.as_ref().map_or(matches!(r.stage, Stage::Waiting), |f| f.ready > folder.ready);
            let new = |r: &Running| !r.before.iter().any(|f| Arc::ptr_eq(f, folder));
            self.runs.iter_mut().filter(|r| r.chat != chat && near(r) && later(r) && new(r)).for_each(|r| r.before.push(folder.clone()));
        }
    }

    /// Its last handle is gone. Returns what it held, to be dropped without the lock.
    fn end(&mut self, id: u64) -> Option<Running> {
        let mut run = self.runs.remove(self.runs.iter().position(|r| r.id == id)?);
        if !matches!(run.stage, Stage::Waiting | Stage::Done) {
            let stage = std::mem::replace(&mut run.stage, Stage::Done);
            self.ended.push(Ended { chat: run.chat.clone(), root: run.root.clone(), until: tick(), stage });
        }
        if self.ended.len() > MAX_ENDED {
            let old = self.ended.remove(0);
            self.lose(old.chat, old.until);
        }
        Some(run)
    }
}

/// These files, and the folders in which there are many of them.
fn with_folders(mut files: HashSet<PathBuf>) -> HashSet<PathBuf> {
    let mut count: HashMap<PathBuf, usize> = HashMap::new();
    for folder in files.iter().filter_map(|f| f.parent()) {
        *count.entry(folder.to_path_buf()).or_default() += 1;
    }
    files.extend(count.into_iter().filter(|(_, n)| *n > FEW).map(|(folder, _)| folder));
    files
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// None when the file isn't there.
pub fn look(path: &Path) -> Option<Look> {
    std::fs::metadata(path).ok().map(|m| crate::checkpoint::look(&m))
}

/// `chat` itself wrote the file, which held `found` before. Returns when that was, and what
/// happened to the file.
pub fn wrote(chat: &str, file: &Held, found: Print, left: Print) -> (u64, Option<Kind>) {
    let (kind, look) = (kind(found, left), look(&file.path));
    let mut journal = journal();
    let tick = tick();
    if let Some(kind) = kind {
        journal.note(Entry { chat, key: &file.key, kind, since: tick, found, left: Some(left), look, certain: true, tick });
    }
    (tick, kind)
}

/// Whose is it that a file held `was` when a command of `chat` began with this folder, and
/// holds `is` now that it has ended?
pub fn whose(chat: &str, file: &Held, folder: &Checkpoint, was: Print, is: Print) -> Whose {
    let place = Place { real: &file.path, key: &file.key, look: look(&file.path), then: (folder.since, folder.ready) };
    journal().whose(chat, &place, folder, was, is)
}

/// Books that change to `chat`. `is` is None when nobody knows what the file holds now.
/// Returns when that was.
pub fn found(chat: &str, file: &Held, kind: Kind, since: u64, was: Print, is: Option<Print>, certain: bool) -> u64 {
    let look = look(&file.path);
    let mut journal = journal();
    let tick = tick();
    journal.note(Entry { chat, key: &file.key, kind, since, found: was, left: is, look, certain, tick });
    tick
}

/// Has another chat changed the file since then, or may it have? The file looked like
/// `look` at the end of the time that is asked for.
pub fn meddled(chat: &str, real: &Path, since: u64, look: Option<Look>) -> bool {
    let (key, journal) = (key(real), journal());
    let place = Place { real, key: &key, look, then: (since, since) };
    journal.others(chat, &key, since) || journal.suspicion(chat, &place) == Suspicion::Strong
}

/// Is another chat's change the newest one of this file?
pub fn last_by_other(chat: &str, real: &Path) -> bool {
    journal().files.get(&key(real)).and_then(|f| f.by.last()).is_some_and(|c| c.chat != chat)
}

/// The files in this folder where other chats left one of these contents, each with what it was. The names are keys.
pub fn written_by_others(chat: &str, folder: &Path, contents: &HashSet<u64>) -> Vec<(u64, PathBuf)> {
    let (root, journal) = (key(folder), journal());
    let changes = journal.files.iter().filter(|(p, _)| p.starts_with(&root)).flat_map(|(p, f)| f.by.iter().map(move |c| (p, c)));
    let theirs = changes.filter(|(_, c)| c.chat != chat).filter_map(|(p, c)| Some((c.left??, p)));
    let mut found: Vec<_> = theirs.filter(|(content, _)| contents.contains(content)).map(|(content, p)| (content, p.clone())).collect();
    found.sort();
    found
}

/// Is a file gone that another chat wrote in this folder after the checkpoint was begun?
pub fn others_gone(chat: &str, folder: &Checkpoint) -> bool {
    let root = key(folder.root());
    let there = |f: &File| f.last() > folder.since && matches!(f.left, Some(Some(_))) && f.by.last().is_some_and(|c| c.chat != chat);
    let files: Vec<PathBuf> = journal().files.iter().filter(|(p, f)| there(f) && p.starts_with(&root)).map(|(p, _)| p.clone()).collect();
    files.iter().any(|p| !p.exists())
}

/// The last known change of the file was made after `since` and by another chat, and the
/// file still looks like that. For files whose content nobody can compare.
pub fn left_by_other(chat: &str, real: &Path, since: u64) -> bool {
    let look = look(real);
    journal().files.get(&key(real)).and_then(|f| f.by.last()).is_some_and(|c| c.chat != chat && c.tick > since && c.look == look)
}

// ---------------------------------------------------------------- commands

/// A command or MCP tool of a chat. The other chats reckon with it until what it changed is
/// booked, or until this is dropped.
pub struct Run {
    id: u64,
    /// The reply it belongs to.
    pub reply: String,
    /// The folder before it; None when that is not known.
    pub folder: Option<Arc<Checkpoint>>,
}

impl Run {
    /// Call before the checkpoint is taken: a command of another chat can end meanwhile.
    pub fn new(chat: &str, reply: &str, root: &Path) -> Run {
        Run { id: journal().comes(chat, key(root)), reply: reply.to_string(), folder: None }
    }

    /// The checkpoint is there, and the command starts now.
    pub fn starts(mut self, folder: Option<Arc<Checkpoint>>) -> Arc<Run> {
        journal().starts(self.id, folder.clone());
        self.folder = folder;
        Arc::new(self)
    }

    /// It goes on in the background: the next look is not the last one.
    pub fn goes_on(&self) {
        journal().goes_on(self.id);
    }

    /// The program has ended.
    pub fn over(&self, by_itself: bool) {
        journal().over(self.id, by_itself);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let gone = journal().end(self.id);
        drop(gone); // deletes files, so not while the journal is locked
    }
}

/// What the command that began with `folder` had changed when it was looked at, at that time,
/// is booked: these files.
pub fn looked(folder: &Arc<Checkpoint>, at: u64, files: &[(PathBuf, Kind)]) {
    let files = files.iter().map(|(p, _)| key(p)).collect();
    journal().looked(folder, at, files);
}

// ---------------------------------------------------------------- clean-up

/// The chat was deleted.
pub fn forget(chat: &str) {
    journal().forget(chat);
}

/// Every chat was deleted.
pub fn forget_all() {
    let mut journal = journal();
    journal.files.clear();
    journal.ended.clear();
    // A command that is still ending can't be told anything about its files any more.
    journal.lost = vec![(String::new(), tick())];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const F: &str = if cfg!(windows) { r"\\?\C:\ws\a.txt" } else { "/ws/a.txt" };
    const G: &str = if cfg!(windows) { r"\\?\C:\ws\b.txt" } else { "/ws/b.txt" };
    const WS: &str = if cfg!(windows) { r"\\?\C:\ws" } else { "/ws" };

    /// What a file looks like: a different number, a different time.
    fn at(n: u64) -> Option<Look> {
        (n > 0).then(|| (1, Some(SystemTime::UNIX_EPOCH + Duration::from_secs(n))))
    }

    /// The numbers stand for contents. 0: the file isn't there.
    fn print(n: u64) -> Print {
        (n > 0).then_some(n)
    }

    impl Journal {
        fn tool(&mut self, chat: &str, path: &str, found: u64, left: u64) -> u64 {
            let (tick, kind) = (tick(), kind(print(found), print(left)).expect("a change"));
            self.note(Entry { chat, key: &key(path.as_ref()), kind, since: tick, found: print(found), left: Some(print(left)), look: at(left), certain: true, tick });
            tick
        }

        /// A command of `chat`, begun at `since`, is looked at.
        fn ask(&self, chat: &str, path: &str, since: u64, was: u64, is: u64) -> Whose {
            self.ask_of(chat, path, &Checkpoint::of(WS.as_ref(), &[], (since, since)), was, is)
        }

        fn ask_of(&self, chat: &str, path: &str, folder: &Checkpoint, was: u64, is: u64) -> Whose {
            let place = Place { real: path.as_ref(), key: &key(path.as_ref()), look: at(is), then: (folder.since, folder.ready) };
            self.whose(chat, &place, folder, print(was), print(is))
        }

        /// The same, and the answer is booked.
        fn command(&mut self, chat: &str, path: &str, since: u64, was: u64, is: u64) -> Whose {
            let whose = self.ask(chat, path, since, was, is);
            if whose != Whose::Booked {
                let (tick, kind) = (tick(), kind(print(was), print(is)).expect("a change"));
                let entry = Entry { chat, key: &key(path.as_ref()), kind, since, found: print(was), left: Some(print(is)), look: at(is), certain: whose != Whose::Shared, tick };
                self.note(entry);
            }
            whose
        }

        /// A command starts in a folder that nobody has looked at. Returns its number, which is
        /// also when.
        fn begin(&mut self, chat: &str, root: &str) -> u64 {
            let id = self.comes(chat, key(root.as_ref()));
            self.starts(id, None);
            id
        }

        /// One starts that saw these files before it.
        fn begin_with(&mut self, chat: &str, root: &str, files: &[(&str, u64)]) -> (u64, Arc<Checkpoint>) {
            let id = self.comes(chat, key(root.as_ref()));
            let files: Vec<_> = files.iter().map(|(p, n)| (*p, at(*n))).collect();
            let folder = Checkpoint::of(root.as_ref(), &files, (tick(), tick()));
            self.starts(id, Some(folder.clone()));
            (id, folder)
        }

        /// It is looked at, and it had changed these files.
        fn look_at(&mut self, folder: &Arc<Checkpoint>, files: &[&str]) {
            self.looked(folder, tick(), files.iter().map(|f| key(f.as_ref())).collect());
        }

        fn stage(&mut self, id: u64, stage: Stage) {
            self.runs.iter_mut().find(|r| r.id == id).unwrap().stage = stage;
        }

        fn names(&self, chat: &str, path: &str) -> Vec<String> {
            self.by_others(chat, &key(path.as_ref()), None).into_iter().map(|t| format!("{} {:?}", t.chat, t.kind).to_lowercase()).collect()
        }
    }

    /// The path of a file or folder in the folder.
    fn inside(name: &str) -> String {
        name.split('/').fold(PathBuf::from(WS), |p, part| p.join(part)).to_str().unwrap().into()
    }

    #[test]
    fn the_newest_change_of_every_other_chat_is_listed() {
        let mut j = Journal::default();
        assert!(j.names("a", F).is_empty());
        j.tool("a", F, 0, 1);
        j.tool("b", F, 1, 2);
        j.tool("c", F, 2, 0);
        j.tool("b", F, 0, 3);
        j.tool("a", G, 0, 1);
        assert_eq!(j.names("a", F), ["b created", "c deleted"]);
        assert_eq!(j.names("b", F), ["c deleted", "a created"]);
        assert!(j.names("a", G).is_empty(), "its own change is no news");
        if cfg!(windows) {
            assert_eq!(j.names("a", &F.to_uppercase()).len(), 2, "the same file");
        }
    }

    #[test]
    fn a_change_is_unseen_until_the_file_is_read_again() {
        let mut j = Journal::default();
        let before = tick();
        let change = j.tool("b", F, 1, 2);
        let unseen = |j: &Journal, seen| j.by_others("a", &key(F.as_ref()), seen)[0].unseen;
        assert!(unseen(&j, None), "never read");
        assert!(unseen(&j, Some((before, at(1)))));
        assert!(!unseen(&j, Some((tick(), at(2)))));
        // The user or a formatter changed it after that, and the chat read it then.
        assert!(!unseen(&j, Some((tick(), at(9)))));
        // Read before the change, and then only the user changed it: b's is still news.
        assert!(unseen(&j, Some((change - 1, at(1)))));
        // A command's change is booked when it ends. The chat read the file before that,
        // but after the change.
        let read = (tick(), at(5));
        j.command("b", F, before, 2, 5);
        assert!(!unseen(&j, Some(read)));
        // The same when it was gone: the model has been told that there is no such file.
        let read = (tick(), None);
        assert!(!unseen(&j, Some(read)));
        assert_eq!(j.command("b", F, before, 5, 0), Whose::Own);
        assert!(!unseen(&j, Some(read)) && unseen(&j, Some((read.0, at(5)))));
    }

    #[test]
    fn what_tools_of_others_wrote_is_not_a_commands() {
        let mut j = Journal::default();
        // Before the command: it doesn't matter.
        j.tool("b", F, 1, 2);
        let since = tick();
        assert_eq!(j.ask("a", F, since, 2, 3), Whose::Own);
        // Twice while it ran.
        j.tool("b", F, 2, 3);
        assert_eq!(j.ask("a", F, since, 2, 3), Whose::Booked);
        j.tool("b", F, 3, 4);
        assert_eq!(j.ask("a", F, since, 2, 4), Whose::Booked);
        assert_eq!(j.ask("a", F, since, 2, 5), Whose::Shared, "it doesn't look as b left it");
        // Two chats, one after the other.
        j.tool("c", F, 4, 6);
        assert_eq!(j.ask("a", F, since, 2, 6), Whose::Booked);
        // The command changed it between two writes of b.
        j.tool("b", F, 7, 8);
        assert_eq!(j.ask("a", F, since, 2, 8), Whose::Shared);
        // For one that began after that, all is explained again.
        let later = tick();
        j.tool("b", F, 8, 9);
        assert_eq!(j.ask("a", F, later, 8, 9), Whose::Booked);
        assert_eq!(j.ask("a", F, since, 2, 9), Whose::Shared);
    }

    #[test]
    fn a_change_while_the_checkpoint_was_taken_is_in_it() {
        let mut j = Journal::default();
        let since = tick();
        j.tool("b", F, 1, 2);
        assert_eq!(j.ask("a", F, since, 2, 3), Whose::Own);
    }

    #[test]
    fn files_that_come_and_go() {
        let mut j = Journal::default();
        let since = tick();
        j.tool("b", F, 0, 1);
        assert_eq!(j.ask("a", F, since, 0, 1), Whose::Booked);
        j.tool("b", G, 1, 0);
        assert_eq!(j.ask("a", G, since, 1, 0), Whose::Booked);
        // b created it, the command deleted it, and so on.
        assert_eq!(j.ask("a", F, since, 0, 2), Whose::Shared);
        assert_eq!(j.ask("a", G, since, 1, 3), Whose::Shared);
    }

    #[test]
    fn commands_at_the_same_time_can_not_be_told_apart() {
        let mut j = Journal::default();
        let a = j.begin("a", WS);
        let b = j.begin("b", WS);
        assert_eq!(j.command("a", F, a, 1, 2), Whose::Shared);
        j.stage(a, Stage::Done);
        // b's look comes later: a has claimed the file, but can't be sure.
        assert_eq!(j.command("b", F, b, 1, 2), Whose::Shared);
        // Only b's is left, and what a finds at its own is its own.
        j.stage(b, Stage::Done);
        let next = j.begin("a", WS);
        assert_eq!(j.command("a", F, next, 2, 3), Whose::Own);
        // One whose checkpoint is still being taken has done nothing yet.
        let coming = j.comes("b", key(WS.as_ref()));
        assert_eq!(j.ask("a", G, next, 1, 2), Whose::Own);
        j.end(coming);
        assert_eq!(j.ask("a", G, next, 1, 2), Whose::Own);
        // Ended, but nobody saw what it did.
        let c = j.begin("c", WS);
        j.end(c);
        assert_eq!(j.ask("a", G, next, 1, 2), Whose::Shared);
        let later = tick();
        assert_eq!(j.ask("a", G, later, 1, 2), Whose::Own);
    }

    #[test]
    fn a_command_that_can_not_have_done_it_does_not_matter() {
        let mut j = Journal::default();
        let a = j.begin("a", WS);
        // Its own chat, another folder, one whose name only begins the same, a folder in it.
        j.begin("a", WS);
        j.begin("b", &format!("{WS}2"));
        j.begin("b", &inside("sub"));
        assert_eq!(j.ask("a", F, a, 1, 2), Whose::Own);
        assert_eq!(j.ask("a", &inside("sub/x"), a, 1, 2), Whose::Shared);
        // One in a folder above, which began when the file had been changed already.
        let above = Path::new(WS).parent().unwrap().to_str().unwrap();
        j.begin_with("b", above, &[(F, 2)]);
        assert_eq!(j.ask("a", F, a, 1, 2), Whose::Own);
        assert_eq!(j.ask("a", F, a, 1, 3), Whose::Shared);
        assert_eq!(j.ask("a", G, a, 1, 2), Whose::Shared, "it wasn't there then");
    }

    #[test]
    fn a_command_can_change_a_file_there_and_back() {
        // b's makes a file for itself and moves another one away for a moment, just when a's
        // begins. Then everything is as it was.
        let started = |j: &mut Journal| (j.begin_with("b", WS, &[(G, 1)]).1, j.begin_with("a", WS, &[(F, 2)]).1);
        let mut j = Journal::default();
        let (b, a) = started(&mut j);
        assert_eq!(j.ask_of("a", F, &a, 2, 0), Whose::Shared, "while b's still runs");
        assert_eq!(j.ask_of("a", G, &a, 0, 1), Whose::Shared);
        // It has ended, and found nothing to tell.
        j.look_at(&b, &[]);
        assert_eq!(j.ask_of("a", F, &a, 2, 0), Whose::Shared, "a revert would bring the file back");
        assert_eq!(j.ask_of("a", G, &a, 0, 1), Whose::Shared, "a revert would delete it");
        assert_eq!(j.ask_of("a", G, &a, 0, 3), Whose::Shared);
        // Where both saw the same, a's can go back to that.
        assert_eq!(j.ask_of("a", &inside("new"), &a, 0, 1), Whose::Own);
        // And so can one that began after b's was over.
        let (_, late) = j.begin_with("c", WS, &[(G, 1)]);
        assert_eq!(j.ask_of("c", G, &late, 1, 2), Whose::Shared, "a's still runs");
        j.look_at(&a, &[]);
        assert_eq!(j.ask_of("c", F, &late, 0, 2), Whose::Shared, "a saw another state");
        assert_eq!(j.ask_of("c", &inside("new"), &late, 0, 1), Whose::Own);

        // What b's left, or a tool, is no passing state.
        let mut j = Journal::default();
        let (b, a) = started(&mut j);
        assert_eq!(j.command("b", F, b.since, 0, 2), Whose::Own);
        j.look_at(&b, &[F]);
        assert_eq!(j.ask_of("a", F, &a, 2, 3), Whose::Own);
        let mut j = Journal::default();
        let (_, b) = j.begin_with("b", WS, &[(F, 1)]);
        j.tool("a", F, 1, 2);
        let (_, a) = j.begin_with("a", WS, &[(F, 2)]);
        j.look_at(&b, &[]);
        assert_eq!(j.ask_of("a", F, &a, 2, 3), Whose::Own);

        // b's ends while a's checkpoint is being taken.
        let mut j = Journal::default();
        let (_, b) = j.begin_with("b", WS, &[(G, 1)]);
        let id = j.comes("a", key(WS.as_ref()));
        let a = Checkpoint::of(WS.as_ref(), &[], (tick(), tick()));
        j.look_at(&b, &[]);
        j.starts(id, Some(a.clone()));
        assert_eq!(j.ask_of("a", G, &a, 0, 1), Whose::Shared);
        // One of its own chat, or in another folder, is no reason.
        let mut j = Journal::default();
        let own = j.begin_with("a", WS, &[(G, 1)]).1;
        let other = j.begin_with("b", &inside("sub"), &[]).1;
        let a = j.begin_with("a", WS, &[]).1;
        j.look_at(&own, &[]);
        j.look_at(&other, &[]);
        assert_eq!(j.ask_of("a", G, &a, 0, 1), Whose::Own);
    }

    #[test]
    fn a_server_does_not_make_everything_shared() {
        let mut j = Journal::default();
        let (server, folder) = j.begin_with("a", WS, &[(G, 1)]);
        j.goes_on(server);
        let command = j.begin("b", WS);
        assert_eq!(j.ask("b", G, command, 1, 2), Whose::Shared, "nobody has looked at it yet");
        // It has a log, and a folder that it fills.
        let cache = |n: usize| inside(&format!("cache/{n}"));
        let made: Vec<String> = (0..=FEW).map(cache).collect();
        j.look_at(&folder, &[&[F], made.iter().map(|m| m.as_str()).collect::<Vec<_>>().as_slice()].concat());
        assert_eq!(j.ask("b", F, command, 1, 2), Whose::Shared, "it writes this one");
        assert_eq!(j.ask("b", &cache(99), command, 0, 1), Whose::Shared, "and in here");
        assert_eq!(j.command("b", G, command, 1, 2), Whose::Likely);
        // When the server ends, the change is known as b's.
        assert_eq!(j.ask("a", G, server, 1, 2), Whose::Booked);
        // It ended by itself, so it was no server.
        j.over(server, true);
        assert_eq!(j.ask("b", G, command, 2, 3), Whose::Shared);
        j.end(server);
        assert_eq!(j.ask("b", G, command, 2, 3), Whose::Shared);
    }

    #[test]
    fn a_few_files_do_not_make_a_folder_the_servers() {
        let mut j = Journal::default();
        let (server, folder) = j.begin_with("a", WS, &[]);
        j.goes_on(server);
        let command = j.begin("b", WS);
        let made: Vec<String> = (0..FEW).map(|n| inside(&format!("cache/{n}"))).collect();
        j.look_at(&folder, &made.iter().map(|m| m.as_str()).collect::<Vec<_>>());
        assert_eq!(j.ask("b", &made[0], command, 1, 2), Whose::Shared);
        assert_eq!(j.ask("b", &inside("cache/99"), command, 0, 1), Whose::Likely);
    }

    #[test]
    fn a_command_can_end_while_it_is_looked_at() {
        let mut j = Journal::default();
        let (id, folder) = j.begin_with("a", WS, &[]);
        j.goes_on(id);
        let command = j.begin("b", WS);
        // The first look begins, the program writes something more and ends, and then the
        // first look is booked.
        let at = tick();
        j.over(id, true);
        j.looked(&folder, at, HashSet::new());
        assert_eq!(j.ask("b", F, command, 1, 2), Whose::Shared);
        // The last look comes after that, or it was even faster than the first one.
        j.look_at(&folder, &[]);
        assert_eq!(j.ask("b", F, command, 1, 2), Whose::Own);
        j.looked(&folder, at, HashSet::new());
        assert_eq!(j.ask("b", F, command, 1, 2), Whose::Own);
    }

    #[test]
    fn a_server_that_was_stopped_is_soon_forgotten() {
        let mut j = Journal::default();
        let command = j.begin("b", WS);
        let (server, folder) = j.begin_with("a", WS, &[]);
        j.goes_on(server);
        j.look_at(&folder, &[F]);
        j.over(server, false);
        j.end(server);
        assert_eq!(j.ask("b", G, command, 1, 2), Whose::Likely);
        assert_eq!(j.ask("b", F, command, 1, 2), Whose::Shared);
        let later = tick();
        assert_eq!(j.ask("b", G, later, 1, 2), Whose::Own);
    }

    #[test]
    fn a_command_is_not_asked_twice() {
        // The first look at a background command, and the last one.
        let mut j = Journal::default();
        let a = j.begin("a", WS);
        let b = j.begin("b", WS);
        assert_eq!(j.command("a", F, a, 0, 1), Whose::Shared);
        j.stage(b, Stage::Done);
        assert_eq!(j.command("a", F, a, 0, 1), Whose::Booked, "nothing has happened since");
        assert_eq!(j.command("a", F, a, 0, 2), Whose::Own, "and that is new");
        // What tools of its own chat did meanwhile is known as well.
        j.tool("a", F, 2, 3);
        assert_eq!(j.command("a", F, a, 0, 3), Whose::Booked);
        // To another command, all is explained but the first part, which was not certain.
        assert_eq!(j.ask("c", F, a, 1, 3), Whose::Booked);
        assert_eq!(j.ask("c", F, a, 0, 3), Whose::Shared);
        assert_eq!(j.ask("c", F, a - 1, 0, 3), Whose::Shared);
    }

    #[test]
    fn it_does_not_grow_without_end() {
        let mut j = Journal::default();
        let start = tick();
        let name = |i: u64| inside(&i.to_string());
        for i in 0..100 {
            j.tool(if i < 50 { "a" } else { "b" }, &name(i), 1, 2);
        }
        j.bound(99);
        assert_eq!(j.files.len(), 75);
        assert!(j.names("c", &name(24)).is_empty() && j.names("c", &name(25)) == ["a edited"], "the oldest go");
        // Another chat's command that began before can't know what it missed. The chat
        // whose changes they were does.
        assert_eq!(j.ask("c", &name(24), start, 1, 2), Whose::Shared);
        assert_eq!(j.ask("a", &name(24), start, 1, 2), Whose::Own);
        assert_eq!(j.ask("c", &name(24), tick(), 1, 2), Whose::Own);
        j.bound(40);
        assert_eq!(j.files.len(), 30);
        assert_eq!(j.ask("a", &name(60), start, 1, 2), Whose::Shared, "now some of b's are gone");

        let start = tick();
        for i in 0..40 {
            j.tool(&format!("chat{i}"), F, i + 1, i + 2);
        }
        assert_eq!(j.names("a", F).len(), MAX_CHATS);
        assert_eq!(j.ask("a", G, start, 1, 2), Whose::Shared, "it doesn't know any more what the first of them did");
        let first = j.begin("x", WS);
        j.end(first);
        for _ in 0..MAX_ENDED {
            let id = j.begin("y", WS);
            j.end(id);
        }
        assert_eq!(j.ended.len(), MAX_ENDED);
        assert_eq!(j.ask("y", G, first, 1, 2), Whose::Shared, "x's is gone from the list, but not forgotten");
    }

    #[test]
    fn a_deleted_chat_is_forgotten_but_not_its_changes() {
        let mut j = Journal::default();
        let since = tick();
        j.tool("b", F, 1, 2);
        j.tool("c", F, 2, 3);
        j.forget("b");
        j.forget("c");
        assert!(j.names("a", F).is_empty());
        assert_eq!(j.ask("a", F, since, 1, 3), Whose::Booked);
        assert_eq!(j.ask("a", F, since, 1, 4), Whose::Shared);
    }

    #[test]
    fn two_tools_wait_for_each_other() {
        let dir = std::env::temp_dir().join(format!("noesys-test-journal-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("counter.txt");
        std::fs::write(&file, "0").unwrap();
        // The same file under several names, one of them before it was there.
        let mut names = vec![file.clone(), dir.join("sub").join("..").join("counter.txt"), real_path(&file)];
        if cfg!(windows) {
            names.push(dir.join("COUNTER.TXT"));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, dir.join("link.txt")).unwrap();
            names.push(dir.join("link.txt"));
        }
        std::thread::scope(|s| {
            for name in &names {
                s.spawn(move || {
                    for _ in 0..25 {
                        let _held = hold(name);
                        let n: u32 = std::fs::read_to_string(name).unwrap().parse().unwrap();
                        std::fs::write(name, (n + 1).to_string()).unwrap();
                    }
                });
            }
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), (names.len() * 25).to_string());
        // Another file is free, and a panic gives the file back.
        let one = hold(&file);
        drop(hold(&dir.join("other.txt")));
        drop(one);
        let _ = std::thread::spawn({
            let file = file.clone();
            move || {
                let _held = hold(&file);
                panic!("on purpose");
            }
        })
        .join();
        drop(hold(&file));
        let _ = std::fs::remove_dir_all(dir);
    }
}
