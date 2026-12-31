//! What the review of a chat's changes needs from Git: which files are not committed yet, what
//! the last commit holds, and a commit of chosen files. It runs the user's own `git`.

use crate::journal;
use crate::permissions::real_path;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const QUICK: Duration = Duration::from_secs(60);
/// The hooks of a commit can run the tests.
const COMMIT: Duration = Duration::from_secs(10 * 60);

pub struct Repo {
    /// Its folder, a real path.
    top: PathBuf,
    /// What is not committed, by `journal::key`, and whether Git doesn't know the file yet.
    dirty: HashMap<PathBuf, bool>,
}

/// Is the folder in a repository? Says so without starting Git.
fn inside(folder: &Path) -> bool {
    folder.ancestors().any(|d| d.join(".git").exists())
}

fn run(folder: &Path, args: &[&str], input: Vec<u8>, limit: Duration) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    // `--literal-pathspecs`: a file can be called `*`. The monitor is a program that the
    // repository names, and only looking at a folder must not start it.
    cmd.args(["--literal-pathspecs", "-c", "core.fsmonitor=false"]).args(args).current_dir(crate::config::plain_path(folder));
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0");
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("Git is not installed, or not in the PATH"),
        Err(e) => return Err(e).context("could not start Git"),
    };
    let mut stdin = child.stdin.take().expect("piped");
    // On its own: Git answers while it still reads.
    std::thread::spawn(move || stdin.write_all(&input));
    fn all(mut from: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let _ = from.read_to_end(&mut all);
            let _ = tx.send(all);
        });
        rx
    }
    let (out, said) = (all(child.stdout.take().expect("piped")), all(child.stderr.take().expect("piped")));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Git did not finish within {} minutes", limit.as_secs() / 60);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // A program that a hook left running can keep these open.
    let read = |rx: mpsc::Receiver<Vec<u8>>| rx.recv_timeout(Duration::from_secs(5));
    if !status.success() {
        let said = [read(said), read(out)].into_iter().flatten().map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let said = said.filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
        bail!("{}", if said.is_empty() { format!("Git ended with {status}") } else { crate::tools::clip(&said, 2000) });
    }
    read(out).context("Git's answer did not end")
}

/// None when the folder is in no repository.
pub fn open(folder: &Path) -> Result<Option<Repo>> {
    if !inside(folder) {
        return Ok(None);
    }
    let top = run(folder, &["rev-parse", "--show-toplevel"], Vec::new(), QUICK)?;
    let top = real_path(Path::new(String::from_utf8_lossy(&top).trim_end_matches(['\n', '\r'])));
    let status = run(&top, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"], Vec::new(), QUICK)?;
    let mut dirty = HashMap::new();
    for line in status.split(|b| *b == 0).filter(|l| l.len() > 3) {
        let path = String::from_utf8_lossy(&line[3..]);
        let new = line.starts_with(b"??");
        // A file that was removed from the index but is still there has two lines.
        *dirty.entry(journal::key(&top.join(native(&path)))).or_insert(new) |= new;
    }
    Ok(Some(Repo { top, dirty }))
}

fn native(path: &str) -> PathBuf {
    if cfg!(windows) { path.replace('/', "\\").into() } else { path.into() }
}

impl Repo {
    /// Has the file (a real path) changes that are not committed?
    pub fn dirty(&self, file: &Path) -> bool {
        self.dirty.contains_key(&journal::key(file))
    }

    pub fn dirty_count(&self) -> usize {
        self.dirty.len()
    }

    /// The way Git writes it.
    fn name(&self, file: &Path) -> Option<String> {
        let rel = file.strip_prefix(&self.top).ok()?.to_str()?;
        Some(if cfg!(windows) { rel.replace('\\', "/") } else { rel.to_string() })
    }

    /// What the last commit holds of these files; those that are not in it are left out.
    pub fn committed(&self, files: &[&Path]) -> HashMap<PathBuf, Vec<u8>> {
        let asked: Vec<(&Path, String)> = files.iter().filter_map(|f| Some((*f, self.name(f).filter(|n| !n.contains('\n'))?))).collect();
        if asked.is_empty() {
            return HashMap::new();
        }
        let input = asked.iter().map(|(_, n)| format!("HEAD:{n}\n")).collect::<String>();
        // Before the first commit, everything is missing.
        let out = run(&self.top, &["cat-file", "--batch"], input.into_bytes(), QUICK).unwrap_or_default();
        let (mut rest, mut found) = (&out[..], HashMap::new());
        for (file, _) in asked {
            // "<id> blob <size>", the content and a line end, or "<name> missing".
            let Some(end) = rest.iter().position(|b| *b == b'\n') else { break };
            let head = String::from_utf8_lossy(&rest[..end]).into_owned();
            rest = &rest[end + 1..];
            if head.ends_with(" missing") {
                continue;
            }
            let Some(size) = head.rsplit(' ').next().and_then(|n| n.parse::<usize>().ok()).filter(|n| *n < rest.len()) else { break };
            if head.contains(" blob ") {
                found.insert(file.to_path_buf(), rest[..size].to_vec());
            }
            rest = &rest[size + 1..];
        }
        found
    }

    /// Commit these files as they are now, and nothing else: what is staged of others stays
    /// staged. Returns the short name of the commit.
    pub fn commit(&self, files: &[&Path], message: &str) -> Result<String> {
        const LIST: [&str; 2] = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        let names: Option<Vec<String>> = files.iter().map(|f| self.name(f)).collect();
        let names = names.context("a file is not in this repository")?;
        let list = |names: &[&String]| names.iter().flat_map(|n| [n.as_bytes(), b"\0"].concat()).collect::<Vec<u8>>();
        let new: Vec<&String> = files.iter().zip(&names).filter(|(f, _)| self.dirty.get(&journal::key(f)) == Some(&true)).map(|(_, n)| n).collect();
        if !new.is_empty() {
            run(&self.top, &[&["add", "--intent-to-add"], &LIST[..]].concat(), list(&new), QUICK)?;
        }
        let done = run(&self.top, &[&["commit", "--quiet", "--only", "-m", message], &LIST[..]].concat(), list(&names.iter().collect::<Vec<_>>()), COMMIT);
        if let Err(e) = done {
            if !new.is_empty() {
                let _ = run(&self.top, &[&["rm", "--cached", "--quiet", "--force"], &LIST[..]].concat(), list(&new), QUICK);
            }
            return Err(e);
        }
        let id = run(&self.top, &["rev-parse", "--short", "HEAD"], Vec::new(), QUICK)?;
        Ok(String::from_utf8_lossy(&id).trim().to_string())
    }
}
