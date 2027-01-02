//! Checkpoints: what a folder looked like before a command or an MCP tool ran, so
//! that changes.rs can record what it changed.
//!
//! Nothing announces what a command will write. So Noesys copies the folder's files
//! before the first one, and before each later one only those that look different
//! (size or time). Afterwards it looks again and compares. Files that Git ignores,
//! installed packages and caches are left out. The copies are in
//! ~/.noesys/checkpoints and last until Noesys closes.
//!
//! What others change in the folder while a command runs is found as well. As far as that
//! were other chats, journal.rs tells it apart.

use crate::config;
use crate::permissions::real_path;
use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Folders with more files than this get no checkpoints.
const MAX_FILES: usize = 30_000;
/// No copy is kept of a bigger file.
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Nor of more than this in one folder.
const MAX_BYTES: u64 = 300 * 1024 * 1024;
/// Changed files recorded for one command.
const MAX_CHANGED: usize = 2_000;
/// Folders whose copies are kept at the same time.
const MAX_STORES: usize = 4;
/// Copying is mostly waiting for the disk and the virus scanner.
const THREADS: usize = 8;

/// Left out also where Git doesn't ignore them.
pub const SKIP: [&str; 10] =
    [".git", ".hg", ".svn", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"];

// ---------------------------------------------------------------- the copies

/// The folder that holds a store's copies; it goes with the last of them.
struct Dir {
    path: PathBuf,
    /// Held while in use, so that another Noesys doesn't clean it up.
    lock: Option<File>,
}

impl Dir {
    fn new(root: &Path) -> Result<Dir> {
        let path = root.join(crate::providers::new_id("c"));
        std::fs::create_dir_all(&path)?;
        let lock = File::create(path.join("lock"))?;
        lock.try_lock().context("could not lock the folder for checkpoints")?;
        Ok(Dir { path, lock: Some(lock) })
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        self.lock.take();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A copy of one file; deleted when no checkpoint needs it any more.
struct Blob {
    path: PathBuf,
    _dir: Arc<Dir>,
}

impl Drop for Blob {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// How long a file is, and when it was written.
pub type Look = (u64, Option<SystemTime>);

pub fn look(m: &Metadata) -> Look {
    (m.len(), m.modified().ok())
}

/// Who may read, write and run a file. Windows doesn't keep that with the file.
pub fn mode(m: &Metadata) -> Option<u32> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::mode(m) & 0o777);
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

#[derive(Clone)]
struct Entry {
    look: Look,
    mode: Option<u32>,
    /// None when no copy could be kept.
    blob: Option<Arc<Blob>>,
}

/// A folder as it was at one moment.
pub struct Checkpoint {
    /// When it was begun and when it was ready, on the clock of journal.rs.
    pub since: u64,
    pub ready: u64,
    root: PathBuf,
    files: HashMap<PathBuf, Entry>,
    dirs: HashSet<PathBuf>,
    /// What decides which files are ignored, apart from the files in the folder.
    rules: Vec<Option<Look>>,
    taken: SystemTime,
}

#[derive(Default)]
struct Scan {
    files: Vec<(PathBuf, Look, Option<u32>)>,
    dirs: HashSet<PathBuf>,
}

fn scan(root: &Path, cancel: Option<&AtomicBool>) -> Result<Scan> {
    let own = real_path(&config::home_dir());
    let inside = root.starts_with(&own);
    let top = root.to_path_buf();
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(move |e| {
            if e.path() == top || !e.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            !SKIP.iter().any(|s| e.file_name() == *s) && (inside || e.path() != own) && !e.path().join("CACHEDIR.TAG").exists()
        })
        .build();
    let mut out = Scan::default();
    // What can't be read is not covered; `changes` never takes it for deleted.
    for e in walk.flatten() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            bail!("interrupted");
        }
        let Some(t) = e.file_type() else { continue };
        if t.is_dir() {
            out.dirs.insert(e.into_path());
        } else if t.is_file() {
            let (look, mode) = e.metadata().map(|m| (look(&m), mode(&m))).unwrap_or(((0, None), None));
            out.files.push((e.into_path(), look, mode));
            if out.files.len() > MAX_FILES {
                bail!("it has more than {MAX_FILES} files, not counting ignored ones");
            }
        }
    }
    Ok(out)
}

fn rules(root: &Path) -> Vec<Option<Look>> {
    let meta = |p: PathBuf| std::fs::metadata(p).ok();
    root.ancestors()
        .flat_map(|a| {
            // A repository's edge is where the ignore files of the folders above end.
            let edge = meta(a.join(".git")).map(|_| (0, None));
            let file = |f: &str| meta(a.join(f)).map(|m| look(&m));
            [edge, file(".git/info/exclude"), file(".gitignore"), file(".ignore")]
        })
        .collect()
}

/// The copies of one folder, shared by the chats that work in it.
struct Store {
    root: PathBuf,
    dir: Arc<Dir>,
    last: Option<Arc<Checkpoint>>,
}

impl Store {
    fn new(home: &Path, root: &Path) -> Result<Store> {
        Ok(Store { root: root.to_path_buf(), dir: Arc::new(Dir::new(home)?), last: None })
    }

    fn take(&mut self, cancel: &AtomicBool) -> Result<Arc<Checkpoint>> {
        static N: AtomicU64 = AtomicU64::new(0);
        let (since, taken, rules) = (crate::journal::tick(), SystemTime::now(), rules(&self.root));
        let scan = scan(&self.root, Some(cancel))?;
        let mut files = HashMap::with_capacity(scan.files.len());
        let (mut todo, mut bytes) = (Vec::new(), 0);
        for (path, look, mode) in scan.files {
            let known = self.last.as_ref().and_then(|c| c.files.get(&path)).filter(|e| e.look == look && look.1.is_some());
            let blob = known.and_then(|e| e.blob.clone());
            let fits = look.0 <= MAX_FILE_BYTES && bytes + look.0 <= MAX_BYTES;
            if blob.is_some() || fits {
                bytes += look.0;
            }
            if blob.is_none() && fits {
                todo.push(path.clone());
            }
            files.insert(path, Entry { look, mode, blob });
        }
        let copy = |path: &PathBuf| {
            // One that is locked or just went away gets no copy.
            let content = std::fs::read(path).ok()?;
            let to = self.dir.path.join(N.fetch_add(1, Ordering::Relaxed).to_string());
            let blob = Blob { path: to, _dir: self.dir.clone() };
            std::fs::write(&blob.path, content).ok()?;
            Some((path.clone(), Arc::new(blob)))
        };
        let work = |paths: &[PathBuf]| paths.iter().take_while(|_| !cancel.load(Ordering::Relaxed)).filter_map(copy).collect::<Vec<_>>();
        let work = &work;
        let copies: Vec<_> = std::thread::scope(|s| {
            let part = todo.len().div_ceil(THREADS).max(1);
            let threads: Vec<_> = todo.chunks(part).map(|c| s.spawn(move || work(c))).collect();
            threads.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
        });
        for (path, blob) in copies {
            if let Some(e) = files.get_mut(&path) {
                e.blob = Some(blob);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            bail!("interrupted");
        }
        let ready = crate::journal::tick();
        let c = Arc::new(Checkpoint { since, ready, root: self.root.clone(), files, dirs: scan.dirs, rules, taken });
        self.last = Some(c.clone());
        Ok(c)
    }
}

fn home() -> PathBuf {
    config::home_dir().join("checkpoints")
}

/// A folder's store, or None when the folder is too big for one.
type Slot = Arc<Mutex<Option<Store>>>;
/// Most recently used last.
static STORES: Mutex<Vec<(PathBuf, Slot)>> = Mutex::new(Vec::new());

/// Remember what the files in `folder` look like. Ok(None) when it is known to be
/// too big; the first time, that is an error.
pub fn take(folder: &Path, cancel: &AtomicBool) -> Result<Option<Arc<Checkpoint>>> {
    let root = real_path(folder);
    let slot = {
        let mut all = STORES.lock().unwrap_or_else(|e| e.into_inner());
        let old = all.iter().position(|(r, _)| *r == root).map(|i| all.remove(i).1);
        let slot = match old {
            Some(s) => s,
            None => Arc::new(Mutex::new(Some(Store::new(&home(), &root)?))),
        };
        all.push((root, slot.clone()));
        let extra = all.len().saturating_sub(MAX_STORES);
        let gone: Vec<_> = all.drain(..extra).collect();
        drop(all);
        drop(gone); // deletes many files
        slot
    };
    let mut store = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = store.as_mut() else { return Ok(None) };
    match s.take(cancel) {
        Ok(c) => Ok(Some(c)),
        Err(e) => {
            if !cancel.load(Ordering::Relaxed) {
                *store = None;
            }
            Err(e)
        }
    }
}

/// Every chat was deleted.
pub fn forget_all() {
    let all = std::mem::take(&mut *STORES.lock().unwrap_or_else(|e| e.into_inner()));
    drop(all);
}

/// Delete the copies of a Noesys that has closed.
pub fn prune() {
    prune_in(&home(), Duration::from_secs(60));
}

fn prune_in(home: &Path, age: Duration) {
    for e in std::fs::read_dir(home).into_iter().flatten().flatten() {
        // A new one may not be locked yet.
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a >= age);
        let free = || File::open(e.path().join("lock")).map_or(true, |f| f.try_lock().is_ok());
        if old && free() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

// ---------------------------------------------------------------- what changed

pub struct Changed {
    pub path: PathBuf,
    /// The content at the checkpoint; None when the file didn't exist.
    pub before: Option<Vec<u8>>,
    /// See `mode`, at the checkpoint too.
    pub mode: Option<u32>,
    /// Folders on the way to it that didn't exist.
    pub dirs: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Found {
    /// When the folder was looked at, on the clock of journal.rs.
    pub at: u64,
    pub changed: Vec<Changed>,
    /// Changed files that can't be recorded, and why.
    pub lost: Vec<(PathBuf, &'static str)>,
}

/// When a file was made, if the system knows.
#[cfg(not(target_os = "linux"))]
fn made(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.created().ok()
}

#[cfg(target_os = "linux")]
fn made(path: &Path) -> Option<SystemTime> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` ends with a zero byte, and `about` has room for all that statx writes.
    let mut about: libc::statx = unsafe { std::mem::zeroed() };
    let done = unsafe { libc::statx(libc::AT_FDCWD, path.as_ptr(), 0, libc::STATX_BTIME, &mut about) } == 0;
    if !done || about.stx_mask & libc::STATX_BTIME == 0 {
        return None; // not every file system records it
    }
    let t = about.stx_btime;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(t.tv_sec.try_into().ok()?, t.tv_nsec))
}

const NO_COPY: &str = "they are too large, or could not be read before";
const NOT_A_FILE: &str = "they are no longer ordinary files";
pub const UNSURE: &str = "the ignore rules changed too, and they may have been there before";
const TOO_MANY: &str = "too many files were changed at once";

impl Checkpoint {
    /// One that saw these files at that time, without copies.
    #[cfg(test)]
    pub fn of(root: &Path, files: &[(&str, Option<Look>)], (since, ready): (u64, u64)) -> Arc<Checkpoint> {
        let files = files.iter().filter_map(|(p, look)| Some((p.into(), Entry { look: (*look)?, mode: None, blob: None }))).collect();
        Arc::new(Checkpoint { since, ready, root: root.into(), files, dirs: HashSet::new(), rules: Vec::new(), taken: SystemTime::now() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// What a file looked like; None when it wasn't there, or was ignored.
    pub fn look(&self, path: &Path) -> Option<Look> {
        self.files.get(path).map(|e| e.look)
    }

    /// What is different in the folder now.
    pub fn changes(&self) -> Result<Found> {
        let mut out = Found { at: crate::journal::tick(), ..Found::default() };
        let now = scan(&self.root, None)?;
        let mut created = Vec::new();
        let mut unseen: HashMap<&PathBuf, &Entry> = self.files.iter().collect();
        let mut same_rules = self.rules == rules(&self.root);
        let is_rule = |p: &Path| p.file_name().is_some_and(|n| n == ".gitignore" || n == ".ignore");
        for (path, look, _) in now.files {
            let Some(e) = unseen.remove(&path) else {
                same_rules &= !is_rule(&path);
                created.push(path);
                continue;
            };
            if e.look != look || look.1.is_none() {
                same_rules &= !is_rule(&path);
                self.compare(path, e, &mut out);
            }
        }
        // Gone, or only ignored now.
        for (path, e) in &unseen {
            same_rules &= !is_rule(path);
            match std::fs::symlink_metadata(path) {
                Ok(m) if !m.is_file() => out.lost.push((path.to_path_buf(), NOT_A_FILE)),
                Ok(m) if look(&m) == e.look => {}
                Ok(_) => self.compare(path.to_path_buf(), e, &mut out),
                Err(e) if !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
                Err(_) => self.compare(path.to_path_buf(), e, &mut out),
            }
        }
        // On Windows a.txt and A.txt are one file: renaming it creates nothing.
        let lower = |p: &Path| p.to_string_lossy().to_lowercase();
        let renamed: HashSet<String> = if cfg!(windows) { unseen.keys().map(|p| lower(p)).collect() } else { HashSet::new() };
        for path in created {
            if renamed.contains(&lower(&path)) {
                continue;
            }
            let m = std::fs::metadata(&path).ok();
            // Reverting deletes it, so be sure that it wasn't there, just ignored.
            if !same_rules && !made(&path).is_some_and(|t| t >= self.taken) {
                out.lost.push((path, UNSURE));
            } else if m.is_some_and(|m| m.len() > MAX_FILE_BYTES) {
                out.lost.push((path, NO_COPY));
            } else {
                let dirs = path.ancestors().skip(1).take_while(|d| *d != self.root && !self.dirs.contains(*d)).map(Path::to_path_buf).collect();
                out.changed.push(Changed { path, before: None, mode: None, dirs });
            }
        }
        out.changed.sort_by(|a, b| (a.before.is_none(), &a.path).cmp(&(b.before.is_none(), &b.path)));
        if out.changed.len() > MAX_CHANGED {
            out.lost.extend(out.changed.drain(MAX_CHANGED..).map(|c| (c.path, TOO_MANY)));
        }
        out.lost.sort();
        Ok(out)
    }

    /// A file that looks different: is it?
    fn compare(&self, path: PathBuf, e: &Entry, out: &mut Found) {
        let Some(before) = e.blob.as_ref().and_then(|b| std::fs::read(&b.path).ok()) else {
            out.lost.push((path, NO_COPY));
            return;
        };
        let now = std::fs::metadata(&path).ok();
        if now.as_ref().is_some_and(|m| m.len() > MAX_FILE_BYTES) {
            out.lost.push((path, NO_COPY));
        } else if now.is_none_or(|m| m.len() != before.len() as u64) || std::fs::read(&path).map_or(true, |b| b != before) {
            out.changed.push(Changed { path, before: Some(before), mode: e.mode, dirs: Vec::new() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store for a workspace in a fresh temporary folder.
    fn setup(name: &str) -> (PathBuf, PathBuf, Store) {
        let base = std::env::temp_dir().join(format!("noesys-test-checkpoint-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("ws")).unwrap();
        let ws = real_path(&base.join("ws"));
        let store = Store::new(&base.join("copies"), &ws).unwrap();
        (base, ws, store)
    }

    fn write(p: PathBuf, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// "name: content before", and the lost ones as "name!".
    fn seen(ws: &Path, c: &Checkpoint) -> Vec<String> {
        let found = c.changes().unwrap();
        let name = |p: &Path| p.strip_prefix(ws).unwrap().display().to_string().replace('\\', "/");
        let changed = found.changed.iter().map(|f| match &f.before {
            Some(b) => format!("{}: {}", name(&f.path), String::from_utf8_lossy(b)),
            None => format!("{}: new", name(&f.path)),
        });
        changed.chain(found.lost.iter().map(|(p, _)| format!("{}!", name(p)))).collect()
    }

    const GO: AtomicBool = AtomicBool::new(false);

    #[test]
    fn sees_every_kind_of_change() {
        let (base, ws, mut store) = setup("kinds");
        for f in ["edit.txt", "delete.txt", "same.txt", "touched.txt", "sub/move.txt", "skip.log", "node_modules/x/i.js", "out/o.txt"] {
            write(ws.join(f), "old");
        }
        write(ws.join(".gitignore"), "*.log\n"); // counts without a repository too
        write(ws.join("out/CACHEDIR.TAG"), "");
        let one = store.take(&GO).unwrap();
        assert_eq!(seen(&ws, &one), Vec::<String>::new());

        std::thread::sleep(Duration::from_millis(20));
        write(ws.join("edit.txt"), "new"); // the same size
        write(ws.join("touched.txt"), "old");
        std::fs::remove_file(ws.join("delete.txt")).unwrap();
        std::fs::rename(ws.join("sub/move.txt"), ws.join("moved.txt")).unwrap();
        write(ws.join("a/b/new.txt"), "x");
        for f in ["skip.log", "node_modules/x/i.js", "out/o.txt"] {
            write(ws.join(f), "changed");
        }
        assert_eq!(seen(&ws, &one), ["delete.txt: old", "edit.txt: old", "sub/move.txt: old", "a/b/new.txt: new", "moved.txt: new"]);
        let found = one.changes().unwrap();
        assert_eq!(found.changed[3].dirs, [ws.join("a/b"), ws.join("a")]);

        // The next one starts from here, and the first keeps what it saw.
        let two = store.take(&GO).unwrap();
        assert_eq!(seen(&ws, &two), Vec::<String>::new());
        write(ws.join("edit.txt"), "newer");
        assert_eq!(seen(&ws, &two), ["edit.txt: new"]);
        assert!(seen(&ws, &one).contains(&"edit.txt: old".to_string()));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_file_that_was_only_ignored_is_not_new() {
        let (base, ws, mut store) = setup("rules");
        write(ws.join(".gitignore"), "*.env\n");
        write(ws.join("keys.env"), "secret");
        std::thread::sleep(Duration::from_millis(20));
        let c = store.take(&GO).unwrap();
        std::thread::sleep(Duration::from_millis(20)); // the clock of Linux's files lags a little
        write(ws.join(".gitignore"), "");
        write(ws.join("made.txt"), "x");
        assert_eq!(seen(&ws, &c), [".gitignore: *.env\n", "made.txt: new", "keys.env!"]);

        // The other way round: ignored now is not deleted.
        let c = store.take(&GO).unwrap();
        write(ws.join(".gitignore"), "*.txt\n*.env\n");
        assert_eq!(seen(&ws, &c), [".gitignore: "]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn it_knows_when_it_was_taken_and_what_a_file_looked_like() {
        let (base, ws, mut store) = setup("look");
        write(ws.join("a.txt"), "one");
        let before = crate::journal::tick();
        let c = store.take(&GO).unwrap();
        assert!(before < c.since && c.since < c.ready && c.ready < c.changes().unwrap().at);
        let now = || Some(look(&std::fs::metadata(ws.join("a.txt")).unwrap()));
        assert_eq!((c.look(&ws.join("a.txt")), c.root()), (now(), ws.as_path()));
        write(ws.join("a.txt"), "other");
        assert_ne!(c.look(&ws.join("a.txt")), now());
        assert_eq!(c.look(&ws.join("b.txt")), None);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(windows)]
    #[test]
    fn a_new_spelling_is_not_a_new_file() {
        let (base, ws, mut store) = setup("case");
        write(ws.join("name.txt"), "x");
        let c = store.take(&GO).unwrap();
        std::fs::rename(ws.join("name.txt"), ws.join("Name.txt")).unwrap();
        assert_eq!(seen(&ws, &c), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn big_files_are_reported() {
        let (base, ws, mut store) = setup("big");
        let big = File::create(ws.join("big.bin")).unwrap();
        big.set_len(MAX_FILE_BYTES + 1).unwrap();
        let c = store.take(&GO).unwrap();
        assert_eq!(seen(&ws, &c), Vec::<String>::new());
        big.set_len(5).unwrap();
        File::create(ws.join("big2.bin")).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(seen(&ws, &c), ["big.bin!", "big2.bin!"]);
        drop(big);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn copies_go_when_no_longer_needed() {
        let (base, ws, mut store) = setup("clean");
        write(ws.join("a.txt"), "1");
        let copies = base.join("copies");
        let count = || std::fs::read_dir(&copies).unwrap().flatten().flat_map(|d| std::fs::read_dir(d.path()).unwrap()).count();
        let one = store.take(&GO).unwrap();
        write(ws.join("a.txt"), "22");
        let two = store.take(&GO).unwrap();
        assert_eq!(count(), 3, "the lock and two versions");
        drop(one);
        assert_eq!(count(), 2);

        // In use: left alone, also once only a checkpoint is left of the store.
        prune_in(&copies, Duration::ZERO);
        drop(store);
        write(ws.join("a.txt"), "333");
        assert_eq!(seen(&ws, &two), ["a.txt: 22"]);
        drop(two);
        assert_eq!(count(), 0);
        // Left behind by a crash.
        write(copies.join("c_old/lock"), "");
        prune_in(&copies, Duration::ZERO);
        assert!(!copies.join("c_old").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    #[ignore = "a measurement: NOESYS_BENCH=<folder> cargo test --release bench -- --ignored --nocapture"]
    fn bench() {
        let Ok(dir) = std::env::var("NOESYS_BENCH") else { return };
        let (base, _, _) = setup("bench");
        let mut store = Store::new(&base.join("copies"), &real_path(Path::new(&dir))).unwrap();
        for what in ["first", "second"] {
            let t = std::time::Instant::now();
            let c = store.take(&GO).unwrap();
            let took = t.elapsed();
            let t = std::time::Instant::now();
            let n = c.changes().unwrap().changed.len();
            println!("{what}: {} files, checkpoint {took:?}, compare {:?}, {n} changed", c.files.len(), t.elapsed());
        }
        drop(store);
        let _ = std::fs::remove_dir_all(base);
    }
}
