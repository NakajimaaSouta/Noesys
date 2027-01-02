//! Looking through what a chat changed, part by part.
//!
//! For each file there is the version that the user has accepted, and the one on disk. At
//! first the accepted one is what the chat found. What is between the two is left to look at:
//! "Keep" takes a part over into the accepted version, "Undo" puts the accepted lines back on
//! disk. A commit accepts the whole file. Each file's last step can be taken back.
//!
//! Next to the records of the replies, in `review/`: `review.json` and the copies.

use super::*;
use crate::diff::{self, Hunk};
use crate::git::Repo;
use crate::journal::Print;

type Content = Option<Vec<u8>>;

#[derive(Default, Serialize, Deserialize)]
struct Book {
    files: Vec<Entry>,
    /// The next number for copies.
    next: usize,
}

/// What the user decided about a file.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    /// Names the copies: `<n>.kept`, `<n>.last-kept` and `<n>.last-disk`.
    n: usize,
    /// Does the file exist in the accepted version? None: that is what the chat found.
    kept: Option<bool>,
    /// The replies that had changed the file by then.
    seen: Vec<String>,
    /// Something of it was undone.
    undone: bool,
    last: Option<Last>,
}

/// How things were before the last step.
#[derive(Clone, Serialize, Deserialize)]
struct Last {
    kept: Option<bool>,
    undone: bool,
    disk: bool,
    /// What the step left on disk. When something else is there, it can't be taken back.
    left: Print,
}

fn copy(dir: &Path, n: usize, what: &str) -> PathBuf {
    dir.join(format!("{n}.{what}"))
}

fn write_copy(dir: &Path, n: usize, what: &str, content: &Content) -> Result<bool> {
    if let Some(c) = content {
        std::fs::create_dir_all(dir)?;
        std::fs::write(copy(dir, n, what), c)?;
    }
    Ok(content.is_some())
}

fn read_copy(dir: &Path, n: usize, what: &str, exists: bool) -> Result<Content> {
    exists.then(|| std::fs::read(copy(dir, n, what)).context("the saved copy is missing")).transpose()
}

fn open_book(chat_dir: &Path) -> Book {
    std::fs::read(chat_dir.join("review").join("review.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_book(chat_dir: &Path, book: &Book) -> Result<()> {
    let dir = chat_dir.join("review");
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join("review.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(book)?)?;
    std::fs::rename(&tmp, dir.join("review.json"))?;
    Ok(())
}

/// A file that the chat changed.
struct State {
    path: PathBuf,
    /// As the chat found it.
    found: bool,
    accepted: Content,
    disk: Content,
    /// See `FileChange`.
    mode: Option<u32>,
    /// The replies that changed it.
    turns: Vec<String>,
    /// Folders that the chat made for it.
    dirs: Vec<PathBuf>,
    shared: bool,
    entry: Entry,
    /// Is it committed as it is?
    committed: bool,
    /// Can it be committed?
    dirty: bool,
}

/// `turns` changed the file since the user decided last.
fn news(entry: &Entry, turns: &[String]) -> bool {
    turns.iter().any(|t| !entry.seen.contains(t))
}

/// Is it the same, but for the line ends, which Git can change on its way?
fn same_text(a: &[u8], b: &[u8]) -> bool {
    let plain = |c: &[u8]| String::from_utf8_lossy(c).replace("\r\n", "\n");
    a == b || plain(a) == plain(b)
}

/// The records of each file that isn't reverted, oldest first.
fn records(chat_dir: &Path, turns: &[TurnMark]) -> Vec<(PathBuf, Vec<(PathBuf, String, FileChange)>)> {
    let mut files: Vec<(PathBuf, Vec<_>)> = Vec::new();
    for t in turns {
        let Ok(dir) = turn_dir(chat_dir, &t.id) else { continue };
        let Ok(record) = load(&dir) else { continue };
        for f in record.files.into_iter().filter(|f| !f.reverted) {
            let one = (dir.clone(), t.id.clone(), f);
            match files.iter_mut().find(|(p, _)| *p == one.2.path) {
                Some((_, all)) => all.push(one),
                None => files.push((one.2.path.clone(), vec![one])),
            }
        }
    }
    files
}

/// Files that can't be read now are left out.
fn states(chat_dir: &Path, turns: &[TurnMark], repo: Option<&Repo>, only: Option<&[PathBuf]>) -> Vec<State> {
    let (book, chat, dir) = (open_book(chat_dir), chat_of(chat_dir), chat_dir.join("review"));
    let mut files = records(chat_dir, turns);
    files.retain(|(p, _)| only.map_or(true, |o| o.contains(p)));
    let committed = repo.map(|r| r.committed(&files.iter().map(|(p, _)| p.as_path()).collect::<Vec<_>>())).unwrap_or_default();
    let state = |(path, all): (PathBuf, Vec<(PathBuf, String, FileChange)>)| -> Option<State> {
        let entry = book.files.iter().find(|e| e.path == path).cloned().unwrap_or(Entry { path: path.clone(), ..Entry::default() });
        let disk = read(&path).ok()?;
        let kept = entry.kept.and_then(|exists| read_copy(&dir, entry.n, "kept", exists).ok());
        let mut accepted = match kept {
            Some(k) => k,
            None => all[0].2.content(&all[0].0, Side::Before).ok()?,
        };
        let head = committed.get(&path);
        // What a reply since then left, or found, is committed: somebody has accepted that.
        if let Some(head) = head {
            let since = all.iter().rev().filter(|(_, t, _)| !entry.seen.contains(t));
            let mut versions = since.flat_map(|(d, _, f)| [Side::After, Side::Before].map(|side| f.content(d, side).ok().flatten())).flatten();
            accepted = versions.find(|v| same_text(v, head)).or(accepted);
        }
        let dirty = repo.is_some_and(|r| r.dirty(&path));
        Some(State {
            found: all[0].2.before,
            committed: head.is_some() && disk.is_some() && !dirty,
            dirty,
            accepted,
            disk,
            mode: all.iter().rev().find_map(|(_, _, f)| f.mode),
            dirs: all.iter().flat_map(|(_, _, f)| f.dirs.clone()).collect(),
            shared: all.iter().any(|(_, _, f)| f.shared) || journal::last_by_other(&chat, &path),
            turns: all.into_iter().map(|(_, t, _)| t).collect(),
            entry,
            path,
        })
    };
    files.into_iter().filter_map(state).collect()
}

fn text(content: &Content) -> Option<&str> {
    let c = content.as_deref().unwrap_or_default();
    std::str::from_utf8(c).ok().filter(|_| !c.contains(&0))
}

impl State {
    /// Names the versions that are compared, so that nobody decides about other ones.
    fn print(&self) -> String {
        let of = |c| fingerprint(c).map(|p| format!("{p:x}")).unwrap_or_default();
        format!("{}-{}", of(&self.accepted), of(&self.disk))
    }

    /// None when it isn't text.
    fn hunks(&self) -> Option<(Vec<Hunk>, usize, usize)> {
        Some(diff::hunks(text(&self.accepted)?, text(&self.disk)?))
    }

    fn back(&self) -> bool {
        !news(&self.entry, &self.turns) && self.entry.last.as_ref().is_some_and(|l| l.left == fingerprint(&self.disk))
    }

    /// There is something to decide, to commit or to take back.
    fn matters(&self) -> bool {
        !self.committed && self.accepted != self.disk || self.dirty || self.back()
    }
}

#[derive(Debug, Serialize)]
pub struct Part {
    pub diff: String,
}

#[derive(Debug, Serialize)]
pub struct File {
    /// To name it in a request.
    pub file: String,
    /// To show it.
    pub path: String,
    /// "created", "edited" or "deleted".
    pub kind: &'static str,
    pub print: String,
    /// Is there something to decide?
    pub open: bool,
    pub parts: Vec<Part>,
    pub added: usize,
    pub removed: usize,
    /// Why there are no parts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    pub shared: bool,
    /// Can it be committed?
    pub commit: bool,
    pub undone: bool,
    /// Can the last step be taken back?
    pub back: bool,
}

fn name(path: &Path) -> String {
    config::plain_path(path).display().to_string()
}

/// What is left to look at, to commit or to take back.
pub fn list(chat_dir: &Path, turns: &[TurnMark], cwd: &Path, repo: Option<&Repo>) -> Vec<File> {
    let show = |s: State| {
        let open = !s.committed && s.accepted != s.disk;
        let hunks = if open { s.hunks() } else { Some((Vec::new(), 0, 0)) };
        let note = match &hunks {
            _ if !open => None,
            None => Some("Not a text file."),
            Some((h, ..)) if !h.is_empty() => None,
            Some(_) if s.accepted.is_some() && s.disk.is_some() => Some("Only the line endings changed."),
            Some(_) => Some("The file is empty."),
        };
        let (hunks, added, removed) = hunks.unwrap_or_default();
        File {
            file: name(&s.path),
            path: shown(&s.path, cwd),
            kind: match (s.found, s.disk.is_some()) {
                (_, false) => "deleted",
                (false, _) => "created",
                _ => "edited",
            },
            print: s.print(),
            open,
            parts: hunks.into_iter().map(|h| Part { diff: diff::shown(h.text) }).collect(),
            added,
            removed,
            note,
            shared: s.shared,
            commit: s.dirty,
            undone: s.entry.undone && !news(&s.entry, &s.turns),
            back: s.back(),
        }
    };
    states(chat_dir, turns, repo, None).into_iter().filter(State::matters).map(show).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Keep,
    Undo,
    /// Take the last step back.
    Back,
}

/// A file as the page shows it.
#[derive(Clone, Deserialize)]
pub struct Seen {
    pub file: String,
    pub print: String,
}

/// The files that are meant, when they still are what the page showed.
fn meant(chat_dir: &Path, turns: &[TurnMark], repo: Option<&Repo>, files: &[Seen]) -> Result<Vec<State>> {
    let paths: Vec<PathBuf> = records(chat_dir, turns).into_iter().map(|(p, _)| p).filter(|p| files.iter().any(|f| f.file == name(p))).collect();
    let all = states(chat_dir, turns, repo, Some(&paths));
    for f in files {
        match all.iter().find(|s| name(&s.path) == f.file) {
            Some(s) if s.print() == f.print => {}
            _ => bail!("{} was changed meanwhile. Look at it again", f.file),
        }
    }
    if all.is_empty() {
        bail!("no file was chosen");
    }
    Ok(all)
}

/// Decide about files, or with `part` about one part of a file. Returns the files that were
/// changed on disk, also when something went wrong after that.
pub fn decide(chat_dir: &Path, turns: &[TurnMark], repo: Option<&Repo>, files: &[Seen], part: Option<usize>, step: Step) -> (Vec<PathBuf>, Result<()>) {
    let (chat, mut written, mut told) = (chat_of(chat_dir), Vec::new(), Vec::new());
    let result = (|| {
        let mut book = open_book(chat_dir);
        for s in meant(chat_dir, turns, repo, files)? {
            if let Some(kind) = decide_one(chat_dir, &chat, &mut book, &s, part, step)? {
                written.push(s.path.clone());
                told.push((s.path.clone(), kind));
            }
            save_book(chat_dir, &book)?;
        }
        Ok(())
    })();
    tell(&chat, told);
    (written, result)
}

fn decide_one(chat_dir: &Path, chat: &str, book: &mut Book, s: &State, part: Option<usize>, step: Step) -> Result<Option<Kind>> {
    let dir = chat_dir.join("review");
    let mut entry = s.entry.clone();
    if entry.n == 0 {
        book.next += 1;
        entry.n = book.next;
    }
    let (mut accepted, mut disk) = (s.accepted.clone(), s.disk.clone());
    if step == Step::Back {
        let Some(last) = entry.last.take().filter(|_| s.back()) else { bail!("the last step can't be taken back any more") };
        disk = read_copy(&dir, entry.n, "last-disk", last.disk)?;
        accepted = last.kept.map(|exists| read_copy(&dir, entry.n, "last-kept", exists)).transpose()?.flatten();
        (entry.kept, entry.undone) = (last.kept, last.undone);
        write_copy(&dir, entry.n, "kept", &accepted)?;
    } else {
        let hunks = part.map(|i| -> Result<_> {
            let (hunks, ..) = s.hunks().context("this file has no parts")?;
            Ok((hunks.len(), hunks.into_iter().nth(i).context("there is no such part")?))
        });
        let (new_accepted, new_disk) = match hunks.transpose()? {
            Some((2.., h)) => {
                let (a, d) = (text(&accepted).unwrap_or_default(), text(&disk).unwrap_or_default());
                match step {
                    Step::Keep => (Some(diff::splice(a, h.old, d, h.new).into_bytes()), disk.clone()),
                    _ => (accepted.clone(), Some(diff::splice(d, h.new, a, h.old).into_bytes())),
                }
            }
            // The whole file, or its last part: also what isn't seen, such as line ends, is the same then.
            _ if step == Step::Keep => (disk.clone(), disk.clone()),
            _ => (accepted.clone(), accepted.clone()),
        };
        // By its content: the commit or the reply that it comes from can be gone by then.
        write_copy(&dir, entry.n, "last-kept", &accepted)?;
        write_copy(&dir, entry.n, "last-disk", &disk)?;
        entry.last = Some(Last { kept: Some(accepted.is_some()), undone: entry.undone && !news(&entry, &s.turns), disk: disk.is_some(), left: fingerprint(&new_disk) });
        entry.kept = Some(write_copy(&dir, entry.n, "kept", &new_accepted)?);
        entry.undone = step == Step::Undo || entry.last.as_ref().is_some_and(|l| l.undone);
        disk = new_disk;
    }
    entry.seen = s.turns.clone();
    let mut kind = None;
    if disk != s.disk {
        let file = journal::hold(&s.path);
        if read(&file.path)? != s.disk {
            bail!("{} was changed meanwhile. Look at it again", name(&s.path));
        }
        put(&file.path, &disk, s.mode).with_context(|| format!("could not write {}", name(&s.path)))?;
        kind = journal::wrote(chat, &file, fingerprint(&s.disk), fingerprint(&disk)).1;
        if disk.is_none() {
            remove_empty(s.dirs.clone());
        }
    }
    book.files.retain(|e| e.path != entry.path);
    book.files.push(entry);
    Ok(kind)
}

/// Commit these files whole, as they are. Returns the short name of the commit.
pub fn commit(chat_dir: &Path, turns: &[TurnMark], repo: &Repo, files: &[Seen], message: &str) -> Result<String> {
    let all = meant(chat_dir, turns, Some(repo), files)?;
    if let Some(s) = all.iter().find(|s| !s.dirty) {
        bail!("there is nothing to commit in {}", name(&s.path));
    }
    let id = repo.commit(&all.iter().map(|s| s.path.as_path()).collect::<Vec<_>>(), message)?;
    // The commit is made, also when this can't be written down.
    let mut book = open_book(chat_dir);
    for s in &all {
        let mut entry = s.entry.clone();
        if entry.n == 0 {
            book.next += 1;
            entry.n = book.next;
        }
        let undone = entry.undone && !news(&entry, &s.turns);
        // A hook can have put the file into another form.
        let Ok(now) = read(&s.path) else { continue };
        let Ok(kept) = write_copy(&chat_dir.join("review"), entry.n, "kept", &now) else { continue };
        entry = Entry { kept: Some(kept), seen: s.turns.clone(), undone, last: None, ..entry };
        book.files.retain(|e| e.path != entry.path);
        book.files.push(entry);
    }
    let _ = save_book(chat_dir, &book);
    Ok(id)
}

/// These files were put back, or their changes brought back: look at them anew.
pub fn forget(chat_dir: &Path, files: &[PathBuf]) {
    let mut book = open_book(chat_dir);
    let all = book.files.len();
    book.files.retain(|e| !files.contains(&e.path));
    if book.files.len() < all {
        let _ = save_book(chat_dir, &book);
    }
}

/// The files of which something was undone that no reply has changed since.
pub fn undone(chat_dir: &Path, turns: &[TurnMark]) -> Vec<PathBuf> {
    let book = open_book(chat_dir);
    if !book.files.iter().any(|e| e.undone) {
        return Vec::new();
    }
    let changed = records(chat_dir, turns);
    let same = |e: &&Entry| changed.iter().any(|(p, all)| *p == e.path && all.iter().all(|(_, t, _)| e.seen.contains(t)));
    book.files.iter().filter(|e| e.undone).filter(same).map(|e| e.path.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chat {
        base: PathBuf,
        dir: PathBuf,
        ws: PathBuf,
        turns: Vec<TurnMark>,
    }

    impl Chat {
        fn new(name: &str) -> Chat {
            let base = std::env::temp_dir().join(format!("noesys-test-review-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let (dir, ws) = (base.join("chat"), base.join("ws"));
            std::fs::create_dir_all(&ws).unwrap();
            Chat { base, dir, ws, turns: Vec::new() }
        }

        /// A reply that leaves this in the files.
        fn reply(&mut self, files: &[(&str, Option<&str>)]) {
            let mut r = Recorder::new(&self.dir);
            for (name, content) in files {
                let path = self.ws.join(name);
                r.touch(&path).unwrap();
                put(&path, &content.map(|c| c.as_bytes().to_vec()), None).unwrap();
            }
            self.turns.push(TurnMark { id: r.finish("").0.unwrap(), start: 0, end: 1 });
        }

        fn write(&self, name: &str, content: &str) {
            std::fs::write(self.ws.join(name), content).unwrap();
        }

        fn text(&self, name: &str) -> String {
            std::fs::read_to_string(self.ws.join(name)).unwrap_or_else(|_| "(none)".into())
        }

        fn repo(&self) -> Option<Repo> {
            crate::git::open(&self.ws).unwrap()
        }

        fn list(&self) -> Vec<File> {
            list(&self.dir, &self.turns, &self.ws, self.repo().as_ref())
        }

        fn seen(&self, name: &str) -> Seen {
            let f = self.list().into_iter().find(|f| f.path == name).unwrap();
            Seen { file: f.file, print: f.print }
        }

        fn decide(&self, name: &str, part: Option<usize>, step: Step) {
            decide(&self.dir, &self.turns, self.repo().as_ref(), &[self.seen(name)], part, step).1.unwrap();
        }

        /// Path, kind, open parts, and whether the last step can be taken back.
        fn short(&self) -> Vec<(String, &'static str, usize, bool)> {
            self.list().into_iter().map(|f| (f.path, f.kind, f.parts.len(), f.back)).collect()
        }

        fn git(&self, args: &[&str]) -> String {
            let who = ["-c", "user.name=T", "-c", "user.email=t@example.test"];
            let out = std::process::Command::new("git").args(who).args(args).current_dir(&self.ws).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        /// A repository in which `a.txt` is committed, with a user of its own.
        fn with_git(name: &str) -> Chat {
            let c = Chat::new(name);
            c.write("a.txt", &long("one", "two"));
            c.git(&["init", "-q"]);
            for (k, v) in [("user.name", "T"), ("user.email", "t@example.test"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
                c.git(&["config", k, v]);
            }
            c.git(&["add", "."]);
            c.git(&["commit", "-qm", "first"]);
            c
        }
    }

    impl Drop for Chat {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// Two lines so far apart that a change in each makes two parts.
    fn long(first: &str, last: &str) -> String {
        format!("{first}\n{}{last}\n", (0..20).map(|n| format!("{n}\n")).collect::<String>())
    }

    #[test]
    fn each_part_is_kept_or_undone() {
        let mut c = Chat::new("parts");
        c.write("a.txt", &long("one", "two"));
        c.reply(&[("a.txt", Some(&long("ONE", "TWO")))]);
        assert_eq!(c.short(), [("a.txt".into(), "edited", 2, false)]);
        c.decide("a.txt", Some(0), Step::Keep);
        assert_eq!((c.text("a.txt"), c.short()), (long("ONE", "TWO"), vec![("a.txt".into(), "edited", 1, true)]));
        c.decide("a.txt", Some(0), Step::Undo);
        assert_eq!(c.text("a.txt"), long("ONE", "two"));
        assert!(note(&c.dir, &c.turns, &c.ws).contains("undid some of them in the files below"));
        // One step back, and no further.
        c.decide("a.txt", None, Step::Back);
        assert_eq!((c.text("a.txt"), c.short()), (long("ONE", "TWO"), vec![("a.txt".into(), "edited", 1, false)]));
        assert_eq!(note(&c.dir, &c.turns, &c.ws), "");
        c.decide("a.txt", None, Step::Undo);
        // The next reply starts from what was accepted.
        c.reply(&[("a.txt", Some(&long("ONE", "three")))]);
        let files = c.list();
        assert!(files[0].parts.len() == 1 && files[0].parts[0].diff.contains("-two\n+three") && !files[0].undone);
        assert_eq!(note(&c.dir, &c.turns, &c.ws), "", "the model has read it since");
        c.decide("a.txt", None, Step::Keep);
        assert_eq!(c.list()[0].parts.len(), 0);
    }

    #[test]
    fn whole_files_come_and_go() {
        let mut c = Chat::new("files");
        c.write("gone.txt", "here\r\n");
        c.write("ends.txt", "a\r\nb\r\n");
        c.reply(&[("x/new.txt", Some("n\n")), ("gone.txt", None), ("ends.txt", Some("a\nb\n")), ("empty", Some(""))]);
        let found: Vec<_> = c.list().iter().map(|f| (f.kind, f.parts.len(), f.note)).collect();
        assert_eq!(found, [("created", 1, None), ("deleted", 1, None), ("edited", 0, Some("Only the line endings changed.")), ("created", 0, Some("The file is empty."))]);
        c.decide("x/new.txt", Some(0), Step::Undo);
        assert!(!c.ws.join("x").exists(), "the folder it made is gone too");
        c.decide("x/new.txt", None, Step::Back);
        assert_eq!(c.text("x/new.txt"), "n\n");
        c.decide("gone.txt", Some(0), Step::Undo);
        c.decide("ends.txt", None, Step::Undo);
        c.decide("empty", None, Step::Undo);
        assert_eq!((c.text("gone.txt"), c.text("ends.txt"), c.text("empty")), ("here\r\n".into(), "a\r\nb\r\n".into(), "(none)".into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_script_that_was_deleted_can_be_run_again_when_it_is_back() {
        use std::os::unix::fs::PermissionsExt;
        let mut c = Chat::new("mode");
        c.write("run.sh", "x");
        std::fs::set_permissions(c.ws.join("run.sh"), PermissionsExt::from_mode(0o750)).unwrap();
        c.reply(&[("run.sh", None)]);
        for _ in 0..2 {
            c.decide("run.sh", None, Step::Undo);
            assert_eq!(std::fs::metadata(c.ws.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o750);
            c.decide("run.sh", None, Step::Back);
            assert_eq!(c.text("run.sh"), "(none)");
        }
    }

    #[test]
    fn nothing_is_decided_about_a_file_that_changed_meanwhile() {
        let mut c = Chat::new("stale");
        c.write("a.txt", "one\n");
        c.reply(&[("a.txt", Some("two\n"))]);
        let seen = c.seen("a.txt");
        c.write("a.txt", "two\nmine\n");
        let (written, result) = decide(&c.dir, &c.turns, None, std::slice::from_ref(&seen), None, Step::Undo);
        assert!(written.is_empty() && result.unwrap_err().to_string().contains("changed meanwhile"));
        assert_eq!(c.text("a.txt"), "two\nmine\n");
        // Files that the chat didn't change can't be named.
        let other = Seen { file: name(&real_path(&c.ws).join("other.txt")), print: seen.print };
        assert!(decide(&c.dir, &c.turns, None, &[other], None, Step::Undo).1.is_err());
        // A step can't be taken back over somebody's work.
        c.decide("a.txt", None, Step::Undo);
        c.write("a.txt", "mine\n");
        assert!(!c.list()[0].back);
    }

    #[test]
    fn reverting_a_reply_starts_the_review_anew() {
        let mut c = Chat::new("revert");
        c.write("a.txt", "one\n");
        c.reply(&[("a.txt", Some("two\n"))]);
        c.reply(&[("a.txt", Some("three\n"))]);
        c.decide("a.txt", None, Step::Keep);
        let last = c.turns[1].id.clone();
        revert(&c.dir, &last, &c.ws, false, false).unwrap();
        forget(&c.dir, &paths(&c.dir, &last));
        assert!(c.list()[0].parts[0].diff.contains("-one\n+two"));
    }

    #[test]
    fn a_commit_takes_the_chosen_files_and_nothing_else() {
        let mut c = Chat::with_git("commit");
        c.write("staged.txt", "s\n");
        c.git(&["add", "staged.txt"]);
        c.write("mine.txt", "m\n");
        c.reply(&[("a.txt", Some(&long("ONE", "TWO"))), ("[new] b.txt", Some("n\n")), ("later.txt", Some("l\n"))]);
        assert!(c.list().iter().all(|f| f.commit));
        assert_eq!(c.repo().unwrap().dirty_count(), 5);
        c.decide("a.txt", Some(1), Step::Undo);
        let id = commit(&c.dir, &c.turns, &c.repo().unwrap(), &[c.seen("a.txt"), c.seen("[new] b.txt")], "Say \"it\"\n\nWhy").unwrap();
        assert_eq!(c.git(&["log", "-1", "--format=%h %s|%b"]), format!("{id} Say \"it\"|Why"));
        assert_eq!(c.git(&["show", "--format=", "--name-only", "HEAD"]), "[new] b.txt\na.txt");
        assert_eq!(c.git(&["status", "--porcelain"]), "A  staged.txt\n?? later.txt\n?? mine.txt");
        assert_eq!(c.short(), [("later.txt".into(), "created", 1, false)]);
        // Only what came since is left to look at.
        c.reply(&[("a.txt", Some(&long("ONE", "three")))]);
        let a = c.list().into_iter().find(|f| f.path == "a.txt").unwrap();
        assert!(a.parts.len() == 1 && a.parts[0].diff.contains("-two\n+three"));
    }

    #[test]
    fn what_the_agent_commits_itself_is_accepted() {
        let mut c = Chat::with_git("agent");
        c.reply(&[("a.txt", Some(&long("ONE", "two")))]);
        c.git(&["commit", "-qam", "by the agent"]);
        assert_eq!(c.short(), []);
        c.reply(&[("a.txt", Some(&long("ONE", "TWO")))]);
        let files = c.list();
        assert!(files[0].parts.len() == 1 && files[0].parts[0].diff.contains("+TWO") && files[0].commit);
    }

    #[test]
    fn a_commit_that_fails_leaves_everything_as_it_was() {
        let mut c = Chat::with_git("hook");
        let hook = c.ws.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\necho the tests fail >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        c.reply(&[("new.txt", Some("n\n"))]);
        let e = commit(&c.dir, &c.turns, &c.repo().unwrap(), &[c.seen("new.txt")], "No").unwrap_err();
        assert!(e.to_string().contains("the tests fail"), "{e:#}");
        assert_eq!(c.git(&["status", "--porcelain"]), "?? new.txt");
        assert_eq!(c.short(), [("new.txt".into(), "created", 1, false)]);
    }

    #[test]
    fn the_first_commit_of_a_repository() {
        let mut c = Chat::with_git("first");
        std::fs::remove_dir_all(c.ws.join(".git")).unwrap();
        c.git(&["init", "-q"]);
        c.git(&["config", "user.name", "T"]);
        c.git(&["config", "user.email", "t@example.test"]);
        c.reply(&[("new.txt", Some("n\n"))]);
        commit(&c.dir, &c.turns, &c.repo().unwrap(), &[c.seen("new.txt")], "First").unwrap();
        assert_eq!(c.git(&["show", "--format=%s", "--name-only", "HEAD"]), "First\n\nnew.txt");
    }
}
