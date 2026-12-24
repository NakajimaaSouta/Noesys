//! Bash tool: runs a command in the platform shell with a timeout.

use super::{clip, ToolCtx, ToolOutput};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Output kept in memory per stream: this much of its start and of its end.
const KEEP: usize = 512 * 1024;
/// How long to wait for the rest of the output once the shell has exited.
const DRAIN: Duration = Duration::from_secs(2);

fn shell_command(cmd: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        // Force UTF-8 output so non-ASCII survives the pipe.
        let script = format!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=[System.Text.Encoding]::UTF8; {cmd}"
        );
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]);
        c
    } else {
        let shell = if std::path::Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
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
    let _ = pid;
}

static RUNNING: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

fn running(f: impl FnOnce(&mut HashSet<u32>)) {
    f(RUNNING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new))
}

/// End every command and MCP server that is still running: the app is closing.
pub fn kill_all() {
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
}

impl Capture {
    fn push(&mut self, mut data: &[u8]) {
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

/// Run a command and report its own exit code, which Windows PowerShell replaces.
pub async fn run_exact(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>, timeout: Duration) -> Result<Ran> {
    let cmd = if cfg!(windows) {
        format!("{cmd}\n$ok = $?; if ($null -ne $LASTEXITCODE) {{ exit $LASTEXITCODE }}; if (-not $ok) {{ exit 1 }}")
    } else {
        format!("set -o pipefail 2>/dev/null\n{cmd}")
    };
    run(&cmd, cwd, env, timeout).await
}

async fn run(cmd: &str, cwd: &Path, env: &BTreeMap<String, String>, timeout: Duration) -> Result<Ran> {
    let mut c = shell_command(cmd);
    c.current_dir(cwd)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| anyhow!("failed to start shell: {e}"))?;
    let mut tree = ProcessTree::new(child.id());
    // Read the pipes on their own so a killed command still reports what it
    // printed before it was stopped.
    let (stdout, out_task) = capture(child.stdout.take().ok_or_else(|| anyhow!("no stdout pipe"))?);
    let (stderr, err_task) = capture(child.stderr.take().ok_or_else(|| anyhow!("no stderr pipe"))?);
    let code = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(r) => {
            tree.finished();
            Some(r?.code().unwrap_or(-1))
        }
        Err(_) => {
            tree.kill();
            let _ = child.start_kill();
            child.wait().await?;
            None
        }
    };
    // A process the command left behind can hold the pipes open forever.
    let left_open = tokio::time::timeout(DRAIN, async {
        let _ = out_task.await;
        let _ = err_task.await;
    })
    .await
    .is_err();
    let (stdout, stderr) = (stdout.lock().unwrap().text(), stderr.lock().unwrap().text());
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
    Ok(Ran { code, text: s, left_open })
}

pub async fn bash(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let cmd = input["command"].as_str().ok_or_else(|| anyhow!("missing `command`"))?;
    let timeout_ms = input["timeout_ms"].as_u64().unwrap_or(120_000).clamp(1_000, 600_000);
    let folder = ctx.before_command().await;
    let before = match crate::proof::is_check(cmd) {
        true => ctx.changes.lock().unwrap().as_ref().map(|r| r.state()),
        false => None,
    };
    let ran = run(cmd, &ctx.cwd, &ctx.config.env, Duration::from_millis(timeout_ms)).await;
    // First, so that what a check changed itself doesn't make it look outdated.
    ctx.after_command(folder).await;
    let ran = ran?;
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
        None => ToolOutput::err(format!("Command timed out after {timeout_ms} ms and was killed\n{s}")),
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

    #[cfg(windows)]
    #[tokio::test]
    async fn a_background_process_does_not_hold_the_turn() {
        let (ctx, dir) = test_ctx("background");
        let t0 = Instant::now();
        let cmd = "Start-Process -NoNewWindow ping -ArgumentList '-n','25','127.0.0.1'; 'started'";
        let out = bash(&ctx, &json!({"command": cmd})).await.unwrap();
        assert!(t0.elapsed() < Duration::from_secs(20), "waited {:?}", t0.elapsed());
        assert!(out.content.contains("started") && out.content.contains("still running"), "{}", out.content);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn dropping_a_command_kills_what_it_started() {
        let (ctx, dir) = test_ctx("drop");
        let mark = dir.join("mark.txt");
        // The grandchild writes the file only if it outlives the drop.
        let cmd = format!("powershell -NoProfile -Command \"Set-Content ready.txt 1; Start-Sleep 5; Set-Content '{}' x\"", mark.display());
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
}
