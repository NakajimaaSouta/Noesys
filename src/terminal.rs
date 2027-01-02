//! The user's own terminals in the app: real shells, with whatever runs in them. They belong to
//! the user. The assistant has its own commands (tools/shell.rs); here it can only read, and only
//! when the user lets it.

#[cfg_attr(windows, path = "terminal/windows.rs")]
#[cfg_attr(unix, path = "terminal/unix.rs")]
mod pty;
pub mod screen;
mod width;

use crate::browser::tool::About;
use crate::tools::ToolOutput;
use crate::types::ToolSpec;
use anyhow::{bail, Context, Result};
use pty::Pty;
use screen::{Screen, Seen};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// More than these at once is an accident.
const MOST: usize = 12;
/// A shell that ends sooner didn't start as it should: then its message stays.
const TOO_SOON: Duration = Duration::from_secs(2);
/// Lines that the assistant gets when it doesn't say how many.
const LINES: usize = 200;

pub struct Terminal {
    pub id: u32,
    /// When it was started, in milliseconds. After a restart of Noesys the numbers begin anew, this not.
    pub born: u64,
    /// Its shell.
    name: &'static str,
    folder: PathBuf,
    screen: Mutex<Screen>,
    pty: Pty,
    started: Instant,
    /// The shell has ended, with this code.
    over: Mutex<Option<u32>>,
}

#[derive(Default)]
struct Desk {
    list: Vec<Arc<Terminal>>,
    /// How many there ever were. A number isn't used twice.
    count: u32,
    /// The one the user typed in last.
    last: u32,
}

static DESK: LazyLock<Mutex<Desk>> = LazyLock::new(Mutex::default);
/// Something changed in one of them.
static NEWS: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);
static OFFERED: AtomicBool = AtomicBool::new(false);

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

fn tell() {
    NEWS.send_modify(|n| *n += 1);
}

/// Changes whenever something changed in a terminal, or one came or went.
pub fn news() -> watch::Receiver<u64> {
    NEWS.subscribe()
}

/// A program in one of the folders of the PATH.
fn find(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|p| p.join(name)).find(|p| p.is_file())
}

/// The shells there are, as [{id, name}].
pub fn shells() -> Value {
    pty::shells().iter().map(|(id, name, ..)| json!({"id": id, "name": name})).collect()
}

/// All that are open, for the page.
pub fn list() -> Value {
    let all = lock(&DESK).list.clone();
    all.iter().map(|t| json!({"id": t.id, "name": t.name, "title": t.title(), "folder": t.folder, "over": *lock(&t.over)})).collect()
}

pub fn get(id: u32) -> Option<Arc<Terminal>> {
    lock(&DESK).list.iter().find(|t| t.id == id).cloned()
}

/// Start a shell in a folder. Without a name it is the usual one. Returns its number.
pub fn open(shell: &str, folder: &Path, cols: usize, rows: usize, light: bool) -> Result<u32> {
    let shells = pty::shells();
    let (_, name, program, args) = shells.iter().find(|s| s.0 == shell).or(shells.first()).context("no shell was found on this computer")?;
    if !folder.is_dir() {
        bail!("the folder {} does not exist", folder.display());
    }
    let mut desk = lock(&DESK);
    if desk.list.len() >= MOST {
        bail!("{MOST} terminals are open already. Close one first");
    }
    let (cols, rows) = screen::within(cols, rows);
    let more = [("TERM_PROGRAM", "Noesys"), ("COLORTERM", "truecolor")];
    let mut screen = Screen::new(cols, rows);
    screen.light = light;
    let (pty, mut out) = Pty::start(program, args, folder, &more, cols, rows)?;
    desk.count += 1;
    let (id, name, folder) = (desk.count, *name, folder.to_path_buf());
    let born = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let t = Arc::new(Terminal { id, born, name, folder, screen: Mutex::new(screen), pty, started: Instant::now(), over: Mutex::new(None) });
    desk.list.push(t.clone());
    desk.last = id;
    drop(desk);
    let reader = {
        let t = t.clone();
        std::thread::spawn(move || {
            let mut part = vec![0; 64 * 1024];
            while let Ok(n @ 1..) = out.read(&mut part) {
                let answer = lock(&t.screen).feed(&part[..n]);
                if !answer.is_empty() {
                    let _ = t.pty.write(answer.as_bytes());
                }
                tell();
            }
        })
    };
    std::thread::spawn(move || {
        let code = t.pty.wait();
        let soon = t.started.elapsed() < TOO_SOON;
        t.pty.close();
        // What it wrote last is still on its way. A program that it left running can hold on to the rest.
        for _ in 0..20 {
            if reader.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        *lock(&t.over) = Some(code);
        if !soon {
            lock(&DESK).list.retain(|o| o.id != t.id);
        }
        tell();
    });
    tell();
    Ok(id)
}

/// Close one, with all that runs in it.
pub fn close(id: u32) {
    let mut gone = None;
    lock(&DESK).list.retain(|t| if t.id == id { gone = Some(t.clone()); false } else { true });
    if let Some(t) = gone {
        std::thread::spawn(move || t.pty.close());
        tell();
    }
}

/// The app is closing.
pub fn close_all() {
    let all = std::mem::take(&mut lock(&DESK).list);
    let ends: Vec<_> = all.into_iter().map(|t| std::thread::spawn(move || t.pty.close())).collect();
    ends.into_iter().for_each(|e| drop(e.join()));
}

impl Terminal {
    /// What the user typed or pasted.
    pub fn write(&self, text: &str) -> Result<()> {
        lock(&DESK).last = self.id;
        self.pty.write(text.as_bytes()).context("the shell has ended")
    }

    pub fn resize(&self, cols: usize, rows: usize, light: bool) {
        let (cols, rows) = screen::within(cols, rows);
        // One after the other: both have to end with the same size.
        let mut screen = lock(&self.screen);
        screen.light = light;
        if screen.resize(cols, rows) {
            self.pty.resize(cols, rows);
            drop(screen);
            tell();
        }
    }

    /// What a window hasn't yet. True: the program is in the middle of a picture, ask again soon.
    pub fn frame(&self, seen: &mut Seen) -> (Option<Value>, bool) {
        let screen = lock(&self.screen);
        if screen.is_held() {
            return (None, true);
        }
        let mut frame = screen.frame(seen);
        if let Some(frame) = &mut frame {
            frame["born"] = json!(self.born);
        }
        (frame, false)
    }

    fn title(&self) -> String {
        title_of(&lock(&self.screen).title).to_string()
    }

    fn named(&self) -> String {
        let title = Some(self.title()).filter(|t| !t.is_empty()).map(|t| format!(", \"{t}\"")).unwrap_or_default();
        format!("terminal {} ({} in {}{title})", self.id, self.name, self.folder.display())
    }
}

/// What a program calls itself. Of a shell there is nothing to say: Windows gives the path of its
/// file, and bash its kind and the folder, or who is where.
fn title_of(title: &str) -> &str {
    let title = title.rsplit_once(".exe - ").map_or(title, |(_, program)| program).trim();
    let bash = title.split_once(":/").or(title.split_once(": ")).is_some_and(|(kind, _)| !kind.contains(' ') && (kind.contains('@') || kind.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())));
    if bash || title.to_lowercase().ends_with(".exe") { "" } else { title }
}

// ---------------------------------------------------------------- for the assistant

/// The app is running, so there can be terminals.
pub fn offer() {
    OFFERED.store(true, Ordering::Relaxed);
}

pub fn for_agents() -> bool {
    OFFERED.load(Ordering::Relaxed)
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "TerminalRead".into(),
        description: "Read what the user's own terminal in the app shows, for when they talk about it (\"the error in my terminal\"). The user is asked first. You can't type there; for commands of your own use Bash.".into(),
        input_schema: json!({"type":"object","properties":{
            "terminal":{"type":"integer","description":"Its number. Without it, the one that the user typed in last"},
            "lines":{"type":"integer","description":"How many of the last lines (default 200)"}},
            "additionalProperties":false}),
    }
}

/// The one that is meant.
fn meant(input: &Value) -> Result<Arc<Terminal>> {
    let (all, last) = {
        let desk = lock(&DESK);
        (desk.list.clone(), desk.last)
    };
    let Some(newest) = all.last() else {
        bail!("the user has no terminal open in the app. Run the command yourself with Bash, or ask them to paste what they see");
    };
    let t = match input["terminal"].as_u64() {
        Some(n) => all.iter().find(|t| u64::from(t.id) == n).with_context(|| format!("there is no terminal {n}. There is: {}", all.iter().map(|t| t.named()).collect::<Vec<_>>().join("; ")))?,
        None => all.iter().find(|t| t.id == last).unwrap_or(newest),
    };
    Ok(t.clone())
}

fn many(input: &Value) -> usize {
    input["lines"].as_u64().map_or(LINES, |n| n.clamp(1, 5000) as usize)
}

/// What the user is asked.
pub fn about(input: &Value) -> Result<About> {
    let t = meant(input)?;
    Ok(About {
        which: t.id,
        subject: format!("terminal {}", t.id),
        site: None,
        detail: format!("The last {} lines of {}", many(input), t.named()),
        note: Some("The assistant sees everything that is shown there, also passwords or keys that were printed.".into()),
    })
}

/// `about`: what the user said yes to. They may have typed in another one meanwhile.
pub fn read(input: &Value, about: Option<&About>) -> Result<ToolOutput> {
    let t = get(about.context("nobody allowed this")?.which).context("the user has closed that terminal")?;
    let text = lock(&t.screen).text(many(input));
    let name = t.named();
    let text = if text.is_empty() { "(It is empty.)" } else { &text };
    let others: Vec<String> = lock(&DESK).list.iter().filter(|o| o.id != t.id).cloned().collect::<Vec<_>>().iter().map(|o| o.named()).collect();
    let others = if others.is_empty() { String::new() } else { format!("\n\nThe user also has {}.", others.join("; ")) };
    Ok(ToolOutput::ok(format!("{}{}:\n\n{text}{others}", name[..1].to_uppercase(), &name[1..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn until(t: &Terminal, what: &str) -> String {
        for _ in 0..600 {
            let text = lock(&t.screen).text(999);
            if text.contains(what) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("{what:?} never came:\n{}", lock(&t.screen).text(999));
    }

    #[test]
    fn a_tab_is_named_after_the_program_and_not_after_the_shell() {
        for shell in [r"C:\Windows\System32\cmd.exe", r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", "MINGW64:/c/Users/me/work", "me@host: ~/work", "me@host:/srv", ""] {
            assert_eq!(title_of(shell), "", "{shell}");
        }
        for (title, name) in [("npm run dev", "npm run dev"), (r"C:\Windows\System32\cmd.exe - npm  run dev", "npm  run dev"), ("main.rs - Vim", "main.rs - Vim"), ("Build: 3 left", "Build: 3 left")] {
            assert_eq!(title_of(title), name);
        }
    }

    /// One after the other in one test: the list is the same for all.
    #[test]
    fn a_shell_runs_is_read_and_ends() {
        assert!(meant(&json!({})).is_err_and(|e| e.to_string().contains("no terminal open")));
        let folder = std::env::temp_dir();
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(open(shell, &folder.join("not-there"), 80, 24, false).is_err());
        let t = get(open(shell, &folder, 80, 24, false).unwrap()).unwrap();
        // What it prints isn't what was typed: so the shell did it.
        t.write(if cfg!(windows) { "echo one-%NUMBER_OF_PROCESSORS:~0,0%two\r" } else { "echo one-$((1+1))two\r" }).unwrap();
        until(&t, if cfg!(windows) { "one-two" } else { "one-2two" });
        t.resize(40, 10, false);
        t.write("echo wide-0123456789-0123456789-0123456789\r").unwrap();
        let text = until(&t, "\nwide-0123456789-0123456789-0123456789");
        let asked = about(&json!({"lines": 999})).unwrap();
        assert!(read(&json!({"lines": 999}), Some(&asked)).unwrap().content.contains(&text), "a line that is broken on the screen is whole for the assistant");
        assert!(read(&json!({}), None).is_err(), "nobody was asked");
        // A second one; the last one that was typed in is meant.
        let other = open(shell, &folder, 80, 24, false).unwrap();
        assert_eq!(meant(&json!({})).unwrap().id, other);
        assert!(read(&json!({}), Some(&asked)).unwrap().content.starts_with(&format!("Terminal {} (", t.id)), "a yes to one is none to the other");
        t.write("\r").unwrap();
        assert_eq!(meant(&json!({})).unwrap().id, t.id);
        assert!(about(&json!({"terminal": other})).unwrap().detail.contains(&format!("terminal {other}")));
        assert!(meant(&json!({"terminal": 99})).is_err_and(|e| e.to_string().contains(&format!("terminal {} (", t.id))));
        // It leaves the list when it ends by itself, and when it is closed.
        std::thread::sleep(TOO_SOON.saturating_sub(t.started.elapsed()));
        t.write("exit\r").unwrap();
        for _ in 0..400 {
            if get(t.id).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(get(t.id).is_none() && lock(&t.over).is_some());
        let second = get(other).unwrap();
        close(other);
        assert_eq!(list(), json!([]));
        second.pty.wait();
        // Also when it is closed before it has come up: nothing of it stays, and nobody holds on to it.
        let closed: Vec<_> = pty::shells().iter().cycle().take(12).map(|shell| {
            let id = open(shell.0, &folder, 80, 24, false).unwrap();
            let t = Arc::downgrade(&get(id).unwrap());
            close(id);
            t
        }).collect();
        let left = || closed.iter().filter(|t| t.strong_count() > 0).count();
        for _ in 0..400 {
            if left() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(left(), 0);
    }
}
