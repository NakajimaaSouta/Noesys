//! Bash tool: runs a command in the platform shell with a timeout.

use super::background::{self, Begun, Log};
use super::{clip, ToolCtx, ToolOutput};
use anyhow::{anyhow, Result};
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// Output kept in memory per stream: this much of its start and of its end.
const KEEP: usize = 512 * 1024;
/// How long to wait for the rest of the output once the shell has exited.
const DRAIN: Duration = Duration::from_secs(2);

/// Not on every Linux: Alpine and NixOS only have `sh` there.
pub fn has_bash() -> bool {
    Path::new("/bin/bash").exists()
}

/// In front of a command that uses `ls -la`, `| tail -20` and the like, which Windows
/// PowerShell doesn't know: small functions with these names. Empty for all others.
fn unix_names(cmd: &str) -> String {
    static USED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(?:^|[\s;|&({])(?:ls|pwd|head|tail|touch|which|grep)(?:[\s;|&)}]|$)").expect("valid pattern"));
    if !USED.is_match(cmd) {
        return String::new();
    }
    include_str!("unix.ps1").lines().filter(|l| !l.starts_with('#')).map(|l| format!("{l}\n")).collect()
}

fn shell_command(cmd: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        // Force UTF-8 output so non-ASCII survives the pipe. The encoding for text piped to
        // programs has no byte order mark: they would get it as part of the text.
        // A console that reads UTF-8 already (`chcp 65001`) would add one of its own.
        // The command has a line of its own, which is the one that an error shows.
        let script = format!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=[System.Text.UTF8Encoding]::new($false); if ([Console]::InputEncoding.CodePage -eq 65001) {{ [Console]::InputEncoding=$OutputEncoding }}\n{}{cmd}",
            unix_names(cmd)
        );
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]);
        c
    } else {
        let shell = if has_bash() { "/bin/bash" } else { "/bin/sh" };
        let mut c = Command::new(shell);
        c.args(["-c", cmd]);
        c
    }
}

fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    kill_family(pid);
}

/// Linux and macOS, like `taskkill /T`: the program and everything it started. No process
/// group of its own, so that Ctrl+C in a terminal still reaches the command.
#[cfg_attr(windows, allow(dead_code))]
fn kill_family(pid: u32) {
    let mut table = parents(Path::new("/proc"));
    if table.is_empty() {
        let ps = std::process::Command::new("ps").args(["-A", "-o", "pid=", "-o", "ppid="]).stderr(Stdio::null()).output();
        table = ps.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    }
    let pids: Vec<String> = family(&table, pid).iter().map(u32::to_string).collect();
    // `kill` is part of every shell, not of every system.
    let _ = std::process::Command::new("sh").args(["-c", &format!("kill -s KILL {}", pids.join(" "))]).stderr(Stdio::null()).status();
}

/// Lines of "pid parent" from Linux's /proc: containers often have no `ps`.
#[cfg_attr(windows, allow(dead_code))]
fn parents(proc: &Path) -> String {
    let line = |e: std::fs::DirEntry| {
        let stat = std::fs::read(e.path().join("stat")).ok()?;
        // "12 (name) S 1 …": the name can have spaces and brackets, and be cut within a letter.
        let stat = String::from_utf8_lossy(&stat);
        let (pid, _) = stat.split_once(' ')?;
        let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
        Some(format!("{pid} {parent}\n"))
    };
    std::fs::read_dir(proc).into_iter().flatten().flatten().filter_map(line).collect()
}

/// `pid` and its descendants, from lines of "pid parent".
#[cfg_attr(windows, allow(dead_code))]
fn family(table: &str, pid: u32) -> Vec<u32> {
    let pairs: Vec<(u32, u32)> = table
        .lines()
        .filter_map(|l| {
            let mut n = l.split_whitespace().map(|n| n.parse().ok());
            Some((n.next()??, n.next()??))
        })
        .collect();
    let mut found = vec![pid];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        for &(child, of) in &pairs {
            if of == parent && !found.contains(&child) {
                found.push(child);
            }
        }
        next += 1;
    }
    found
}

static RUNNING: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

fn running(f: impl FnOnce(&mut HashSet<u32>)) {
    f(RUNNING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new))
}

/// End every command, MCP server and terminal that is still running: the app is closing.
pub fn kill_all() {
    crate::terminal::close_all();
    let mut pids = HashSet::new();
    running(|r| pids = std::mem::take(r));
    let kills: Vec<_> = pids.into_iter().map(|pid| std::thread::spawn(move || kill_tree(pid))).collect();
    for k in kills {
        let _ = k.join();
    }
}

/// Kills the whole process tree when dropped unfinished. `kill_on_drop` only
/// reaps the program itself; on Windows the commands it started (`npm run`,
/// `cargo build`, …) would keep running after a timeout or a Stop. Drop it
/// before the `Child`, which keeps the pid from being reused.
pub struct ProcessTree {
    pid: Option<u32>,
}

impl ProcessTree {
    pub fn new(pid: Option<u32>) -> Self {
        if let Some(pid) = pid {
            running(|r| {
                r.insert(pid);
            });
        }
        ProcessTree { pid }
    }

    /// The program ended by itself; leave what it started alone.
    pub fn finished(&mut self) {
        if let Some(pid) = self.pid.take() {
            running(|r| {
                r.remove(&pid);
            });
        }
    }

    pub fn kill(&mut self) {
        if let Some(pid) = self.pid {
            kill_tree(pid);
            self.finished();
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The start and the end of a stream of any length.
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
    /// The command went to the background: the rest goes there.
    onward: Option<Arc<Mutex<Log>>>,
}

impl Capture {
    fn push(&mut self, mut data: &[u8]) {
        if let Some(log) = &self.onward {
            return background::lock(log).push(data);
        }
        let room = (KEEP - self.head.len()).min(data.len());
        self.head.extend_from_slice(&data[..room]);
        data = &data[room..];
        self.tail.extend(data);
        let over = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..over);
        self.dropped += over;
    }

    fn text(&self) -> String {
        let (a, b) = self.tail.as_slices();
        let tail = [a, b].concat();
        if self.dropped == 0 {
            return String::from_utf8_lossy(&[self.head.as_slice(), &tail].concat()).into_owned();
        }
        format!("{}\n… [{} bytes dropped] …\n{}", String::from_utf8_lossy(&self.head), self.dropped, String::from_utf8_lossy(&tail))
    }
}

/// Read a pipe in the background until it closes. The task is left running when
/// a background process keeps the pipe open, so that process can go on writing.
fn capture(mut pipe: impl AsyncRead + Unpin + Send + 'static) -> (Arc<Mutex<Capture>>, tokio::task::JoinHandle<()>) {
    let cap = Arc::new(Mutex::new(Capture::default()));
    let out = cap.clone();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut buf).await {
            out.lock().unwrap().push(&buf[..n]);
        }
    });
    (cap, task)
}

/// How a command ended.
pub struct Ran {
    /// None when it took too long and was killed.
    pub code: Option<i32>,
    /// What it printed.
    pub text: String,
    /// Something it started still holds its output open.
    left_open: bool,
}

/// The command in the words of this system's shell, as far as it was written for another.
pub(super) fn fitted(cmd: &str) -> Cow<'_, str> {
    if cfg!(windows) { super::powershell::translate(cmd) } else { Cow::Borrowed(cmd) }
}

/// What a terminal would show in the end: no colours, and only the last state of a line
/// that a progress bar wrote over again and again.
pub(super) fn tidy(text: &str) -> String {
    static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[()][0-9A-Za-z]|[@-Z\\^_=>])").expect("valid pattern")
    });
    if !text.contains(['\x1b', '\r', '\x08']) {
        return text.into();
    }
    let line = |l: &str| {
        let l = l.trim_end_matches('\r');
        let l = l.rsplit('\r').find(|part| !part.trim().is_empty()).unwrap_or("");
        let mut out = String::with_capacity(l.len());
        for c in l.chars() {
            if c == '\x08' {
                out.pop();
            } else {
                out.push(c);
            }
        }
        out
    };
    ESCAPES.replace_all(text, "").split('\n').map(line).collect::<Vec<_>>().join("\n")
}

/// Run a command and report its own exit code, which Windows PowerShell replaces.
pub async fn run_exact(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>, timeout: Duration) -> Result<Ran> {
    let cmd = fitted(cmd);
    let cmd = if cfg!(windows) {
        format!("{cmd}\n$ok = $?; if ($null -ne $LASTEXITCODE) {{ exit $LASTEXITCODE }}; if (-not $ok) {{ exit 1 }}")
    } else {
        format!("set -o pipefail 2>/dev/null\n{cmd}")
    };
    run(&cmd, cwd, env, timeout).await
}

/// Windows PowerShell calls a program that wrote to stderr a failure once that output is
/// redirected (`cargo build 2>&1`), whatever its exit code. This doesn't use `exit`, which
/// would drop a table that is still being laid out.
pub(super) fn real_result(cmd: &str) -> String {
    if !cfg!(windows) {
        return cmd.to_string();
    }
    format!("{cmd}\nif (-not $? -and -not (($Error | Select-Object -First 1 -ExpandProperty FullyQualifiedErrorId) -like 'NativeCommandError*' -and $LASTEXITCODE -eq 0)) {{ Write-Error . -ErrorAction SilentlyContinue }}")
}

/// Start a command in the shell, with pipes for its output.
pub(super) fn spawn(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Result<Child> {
    let mut c = shell_command(cmd);
    c.current_dir(cwd)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c.spawn().map_err(|e| match e.raw_os_error() {
        // ERROR_FILENAME_EXCED_RANGE: Windows takes about 32,000 characters.
        Some(206) if cfg!(windows) => anyhow!("the command is too long for Windows ({} characters; about 32,000 fit). Write the script or its data to a file, then run that", cmd.len()),
        _ => anyhow!("failed to start shell: {e}"),
    })
}

async fn run(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>, timeout: Duration) -> Result<Ran> {
    let mut running = Running::start(cmd, cwd, env)?;
    match running.over(timeout).await? {
        Some(code) => Ok(running.ran(Some(code)).await),
        None => running.killed().await,
    }
}

/// A command, and what reads its output.
pub(super) struct Running {
    /// Dropped before the child, which keeps the pid from being reused.
    pub tree: ProcessTree,
    pub child: Child,
    /// stdout and stderr
    captures: [Arc<Mutex<Capture>>; 2],
    pub pipes: [tokio::task::JoinHandle<()>; 2],
}

impl Running {
    fn start(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Result<Running> {
        let mut child = spawn(cmd, cwd, env)?;
        let tree = ProcessTree::new(child.id());
        // Read the pipes on their own so a killed command still reports what it
        // printed before it was stopped.
        let (stdout, out_task) = capture(child.stdout.take().ok_or_else(|| anyhow!("no stdout pipe"))?);
        let (stderr, err_task) = capture(child.stderr.take().ok_or_else(|| anyhow!("no stderr pipe"))?);
        Ok(Running { tree, child, captures: [stdout, stderr], pipes: [out_task, err_task] })
    }

    /// Its exit code once it has ended. None when that takes longer than this.
    async fn over(&mut self, most: Duration) -> Result<Option<i32>> {
        let Ok(ended) = tokio::time::timeout(most, self.child.wait()).await else { return Ok(None) };
        self.tree.finished();
        Ok(Some(ended?.code().unwrap_or(-1)))
    }

    async fn killed(mut self) -> Result<Ran> {
        self.tree.kill();
        let _ = self.child.start_kill();
        self.child.wait().await?;
        Ok(self.ran(None).await)
    }

    /// What came of it, now that it has ended.
    async fn ran(self, code: Option<i32>) -> Ran {
        // A process the command left behind can hold the pipes open forever.
        let left_open = tokio::time::timeout(DRAIN, futures_util::future::join_all(self.pipes)).await.is_err();
        let [stdout, stderr] = self.captures.map(|c| tidy(&c.lock().unwrap().text()));
        let mut s = String::new();
        if !stdout.trim().is_empty() {
            s.push_str(stdout.trim_end());
        }
        if !stderr.trim().is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str("[stderr]\n");
            s.push_str(stderr.trim_end());
        }
        Ran { code, text: s, left_open }
    }

    /// Give what it printed to `log`, and what it will print too.
    pub fn onward(&self, log: &Arc<Mutex<Log>>) {
        for capture in &self.captures {
            let mut capture = capture.lock().unwrap();
            background::lock(log).push(capture.text().as_bytes());
            *capture = Capture { onward: Some(log.clone()), ..Default::default() };
        }
    }
}

pub async fn bash(ctx: &Arc<ToolCtx>, input: &Value) -> Result<ToolOutput> {
    let cmd = input["command"].as_str().ok_or_else(|| anyhow!("missing `command`"))?;
    let timeout_ms = input["timeout_ms"].as_u64().unwrap_or(120_000).clamp(1_000, 600_000);
    let mut begun = Begun::now(ctx, cmd).await;
    let mut running = begun.started(ctx, Running::start(&real_result(&fitted(cmd)), &ctx.cwd, &ctx.config.env)).await?;
    let ran = match running.over(Duration::from_millis(timeout_ms)).await? {
        Some(code) => running.ran(Some(code)).await,
        // Killed, it would only be started again from the beginning.
        None if background::has_room(ctx) => return Ok(background::adopt(ctx, begun, running).await),
        None => running.killed().await?,
    };
    // First, so that what a check changed itself doesn't make it look outdated.
    ctx.after_command(begun.run.take()).await;
    let before = begun.reply.filter(|_| crate::proof::is_check(cmd)).map(|(_, state)| state);
    if let (Some(before), Some(r)) = (before, ctx.changes.lock().unwrap().as_mut()) {
        r.add_runs(crate::proof::runs(cmd, ran.code, &ran.text), before, &ran.text);
    }
    let mut s = ran.text;
    if s.is_empty() {
        s.push_str("(no output)");
    }
    if ran.left_open {
        s.push_str("\n[a process started by this command is still running in the background]");
    }
    s.push_str(&format!("\n[exit code {}]", ran.code.unwrap_or(-1)));
    let s = clip(&s, 30_000);
    Ok(match ran.code {
        None => ToolOutput::err(format!(
            "Command timed out after {timeout_ms} ms and was killed, because too many run in the background already to let it go on \
             there. If it needs longer, set timeout_ms (at most 600000), or stop some of them.\n{s}"
        )),
        Some(0) => ToolOutput::ok(s),
        Some(_) => ToolOutput::err(s),
    })
}

#[cfg(test)]
mod tests {
    use super::super::test_ctx;
    use super::*;
    use serde_json::json;
    use std::time::Instant;

    fn ctx(name: &str) -> (Arc<ToolCtx>, std::path::PathBuf) {
        let (ctx, dir) = test_ctx(name);
        (Arc::new(ctx), dir)
    }

    #[test]
    fn capture_keeps_both_ends() {
        let mut c = Capture::default();
        c.push(b"start ");
        c.push(&vec![b'.'; 3 * KEEP]);
        c.push(b" end");
        let t = c.text();
        assert!(t.starts_with("start ") && t.ends_with(" end") && t.contains("bytes dropped"));
        assert!(t.len() < 2 * KEEP + 100);
    }

    #[test]
    fn family_is_the_program_and_all_it_started() {
        let table = "  1     0\n 10     1\n 11    10\n 12    11\n 13     1\n";
        assert_eq!(family(table, 10), [10, 11, 12]);
        assert_eq!(family("", 10), [10]);
    }

    #[test]
    fn parents_are_read_whatever_a_program_is_called() {
        let dir = std::env::temp_dir().join(format!("noesys-test-proc-{}", std::process::id()));
        for (pid, stat) in [("7", &b"7 (sh) S 1 7 7 0"[..]), ("8", b"8 (a) S 99 (b) R 7 7 7 0"), ("9", b"9 (caf\xc3) S 8 7 7 0"), ("net", b"")] {
            std::fs::create_dir_all(dir.join(pid)).unwrap();
            std::fs::write(dir.join(pid).join("stat"), stat).unwrap();
        }
        let table = parents(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(family(&table, 7), [7, 8, 9]);
        assert_eq!(parents(&dir), "");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_command_too_long_for_windows_says_so() {
        let (ctx, dir) = ctx("toolong");
        let input = json!({"command": format!("'{}'", "x".repeat(40_000))});
        let e = bash(&ctx, &input).await.err().expect("an error").to_string();
        assert!(e.contains("too long"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_background_process_does_not_hold_the_turn() {
        let (ctx, dir) = ctx("background");
        let t0 = Instant::now();
        let cmd = if cfg!(windows) { "$p = Start-Process -NoNewWindow -PassThru ping -ArgumentList '-n','25','127.0.0.1'; \"started=$($p.Id)\"" } else { "sleep 25 & echo started=$!" };
        let out = bash(&ctx, &json!({"command": cmd})).await.unwrap();
        // It holds this test's pipes too, until it ends.
        let pid = out.content.lines().find_map(|l| l.strip_prefix("started=")).and_then(|p| p.trim().parse().ok());
        kill_tree(pid.unwrap_or_else(|| panic!("{}", out.content)));
        assert!(t0.elapsed() < Duration::from_secs(20), "waited {:?}", t0.elapsed());
        assert!(out.content.contains("still running"), "{}", out.content);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn output_is_what_a_terminal_shows_in_the_end() {
        for (raw, shown) in [
            ("one\r\ntwo\r\n", "one\ntwo\n"),
            ("\x1b[32m✓\x1b[0m ok\x1b[K\x1b]0;title\x07 now", "✓ ok now"),
            ("a\rLoading 1%\rLoading 100%\r\nnext", "Loading 100%\nnext"),
            ("Loading 100%\r          \r\n", "Loading 100%\n"),
            ("|\x08/\x08-\x08 done", " done"),
            ("tab\tstays [1] 5%", "tab\tstays [1] 5%"),
        ] {
            assert_eq!(tidy(raw), shown, "{raw:?}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn commands_for_bash_run_in_windows_powershell() {
        let (ctx, dir) = ctx("bashisms");
        let run = |cmd: &'static str| {
            let (ctx, input) = (&ctx, json!({"command": cmd}));
            async move { (cmd, bash(ctx, &input).await.unwrap()) }
        };
        // Every start of PowerShell takes a while, so all at once.
        let (good, bad) = tokio::join!(
            futures_util::future::join_all([
                ("echo one && echo two", "one\ntwo\n[exit code 0]"),
                (r#"cmd /c "exit 3" || echo fallback"#, "fallback\n[exit code 0]"),
                (r#"cmd /c "exit 3" && echo never || echo fallback"#, "fallback\n[exit code 0]"),
                (r#"echo a || echo never && echo b"#, "a\nb\n[exit code 0]"),
                // It writes to stderr, but it didn't fail.
                (r#"cmd /c "echo note 1>&2" 2>&1 >$null && echo onward"#, "onward\n[exit code 0]"),
                (r#"cmd /c "echo note 1>&2" 2>/dev/null; echo end"#, "end\n[exit code 0]"),
                ("A_B='x y' cmd /c echo %A_B%", "x y\n[exit code 0]"),
                ("if ($true) { echo in && echo side } && echo out", "in\nside\nout\n[exit code 0]"),
            ].map(|(cmd, says)| async move { (says, run(cmd).await) })),
            futures_util::future::join_all([
                (r#"echo first && cmd /c "exit 3" && echo never"#, "first\n[exit code 1]"),
                (r#"cmd /c "exit 3" || cmd /c "exit 4""#, "(no output)\n[exit code 1]"),
                ("Get-Item nope && echo never", "nope"),
            ].map(|(cmd, says)| async move { (says, run(cmd).await) })),
        );
        for (says, (cmd, out)) in good {
            assert!(!out.is_error && out.content == says, "{cmd}: {}", out.content);
        }
        for (says, (cmd, out)) in bad {
            assert!(out.is_error && out.content.contains(says) && !out.content.contains("never\n"), "{cmd}: {}", out.content);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dropping_a_command_kills_what_it_started() {
        let (ctx, dir) = ctx("drop");
        let mark = dir.join("mark.txt");
        // The grandchild writes the file only if it outlives the drop.
        let cmd = if cfg!(windows) {
            format!("powershell -NoProfile -Command \"Set-Content ready.txt 1; Start-Sleep 5; Set-Content '{}' x\"", mark.display())
        } else {
            format!("sh -c 'echo 1 > ready.txt; sleep 5; echo x > \"{}\"'; echo", mark.display())
        };
        let input = json!({"command": cmd});
        let ready = dir.join("ready.txt");
        tokio::select! {
            _ = bash(&ctx, &input) => panic!("finished early"),
            _ = async { while !ready.exists() { tokio::time::sleep(Duration::from_millis(50)).await } } => {}
        }
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(!mark.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn everyday_unix_commands_run_in_powershell() {
        let (ctx, dir) = ctx("unix-names");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("a.txt"), "one\nTwo\nthree\nfour\n").unwrap();
        std::fs::write(dir.join("src/b.txt"), "two\n").unwrap();
        let mut said = Vec::new();
        for command in [
            "pwd; echo ---; ls -a",
            "ls -la src",
            "head -n 2 a.txt; tail -1 a.txt",
            "Get-Content a.txt | tail -n +3",
            "cat a.txt | grep -in two",
            "grep -rl two .",
            "touch new.txt && ls new.txt | Select-Object -ExpandProperty Length",
            "ls -Filter *.txt | Select-Object -ExpandProperty Name",
        ] {
            let out = bash(&ctx, &json!({ "command": command })).await.unwrap();
            assert!(!out.is_error, "{command}: {}", out.content);
            said.push(out.content.replace("\r", "").replace("\n[exit code 0]", ""));
        }
        assert_eq!(said[0], format!("{}\n---\nsrc/\na.txt", dir.display()));
        assert!(said[1].trim_start().starts_with("4 20") && said[1].ends_with(" b.txt"), "{}", said[1]);
        let list = |s: &str| s.replace('/', "\\").replace(".\\", "");
        assert_eq!([&said[2], &said[3], &said[4], &list(&said[5]), &said[6], &said[7]], ["one\nTwo\nfour", "three\nfour", "2:Two", "src\\b.txt", "0", "a.txt\nnew.txt"]);
        assert!(bash(&ctx, &json!({"command": "head nope.txt"})).await.unwrap().is_error);
        assert!(unix_names("npm test; Get-ChildItem tail.txt").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn exit_codes_and_pipes_of_powershell() {
        let (ctx, dir) = ctx("powershell");
        let run = |cmd: &str| {
            let (ctx, input) = (&ctx, json!({"command": cmd}));
            async move { bash(ctx, &input).await.unwrap() }
        };
        for cmd in [
            r#"cmd /c "echo note 1>&2" 2>&1"#,
            r#"cmd /c "echo a 1>&2 & echo b 1>&2" 2>&1 | Select-Object -Last 5"#,
            r#"cmd /c "echo note 1>&2" 2>$null"#,
        ] {
            let out = run(cmd).await;
            assert!(!out.is_error && out.content.ends_with("[exit code 0]"), "{cmd}: {}", out.content);
        }
        for cmd in [r#"cmd /c "echo note 1>&2 & exit 3" 2>&1"#, r#"cmd /c "exit 3""#, r#"cmd /c "echo note 1>&2" 2>&1; Get-Item nope"#, "Get-Item nope", "exit 3", "if ("] {
            let out = run(cmd).await;
            assert!(out.is_error && !out.content.contains("[exit code 0]"), "{cmd}: {}", out.content);
        }
        let out = run("[pscustomobject]@{one=1;two=2}; Get-Item nope").await;
        assert!(out.is_error && out.content.contains("two"), "{}", out.content);
        // findstr sees a byte order mark as part of the line.
        let out = run("'abc' | findstr /b abc").await;
        assert!(!out.is_error && out.content.starts_with("abc"), "{}", out.content);
        let _ = std::fs::remove_dir_all(dir);
    }
}
