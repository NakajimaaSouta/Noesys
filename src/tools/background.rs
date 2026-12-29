//! Commands that run on while the model works: servers, watchers, long builds.
//!
//! They belong to their chat. They end when it is deleted, when Noesys closes, or when the
//! model or the user stops them. A Stop of the reply leaves them alone: the user may be
//! looking at the page that they serve.

use super::shell::{self, ProcessTree};
use super::{clip, ToolCtx, ToolOutput};
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::oneshot;

/// Output kept of each command: its end.
const KEEP: usize = 256 * 1024;
/// A model that starts more than this has lost track of them.
const MAX_RUNNING: usize = 8;
/// Commands that have ended are listed until this many came after them.
const MAX_ENDED: usize = 8;
/// How long a new command is watched. Most servers have said by then where they listen,
/// or why they can't.
const FIRST_LOOK: Duration = Duration::from_secs(6);
/// Said something, then nothing for this long: it is up.
const SETTLED: Duration = Duration::from_millis(1500);
/// The longest wait for a command to end, in milliseconds. Some models wait for servers.
const MAX_WAIT: u64 = 120_000;
/// How long to wait for a command that was told to end.
const STOP: Duration = Duration::from_secs(10);
/// How much of its output the model gets at once.
const MAX_SHOWN: usize = 30_000;
const NOTHING: &str = "(no new output)";

/// The background commands of a chat.
#[derive(Default)]
pub struct Background {
    jobs: Mutex<Vec<Job>>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    /// With its exit code.
    Ended(i32),
    Stopped,
}

/// What a command printed, and how much of it the model has seen.
#[derive(Default)]
struct Log {
    kept: VecDeque<u8>,
    /// Bytes printed in all, and how many of those the model has got.
    total: u64,
    seen: u64,
    last: Option<Instant>,
}

impl Log {
    fn push(&mut self, data: &[u8]) {
        self.kept.extend(data);
        let over = self.kept.len().saturating_sub(KEEP);
        self.kept.drain(..over);
        self.total += data.len() as u64;
        self.last = Some(Instant::now());
    }

    /// The last `n` bytes, and how many of them were left out at the end because they are
    /// only the start of a character.
    fn end(&self, n: usize) -> (String, usize) {
        let bytes: Vec<u8> = self.kept.iter().skip(self.kept.len().saturating_sub(n)).copied().collect();
        let half = match std::str::from_utf8(&bytes) {
            Err(e) if e.error_len().is_none() => bytes.len() - e.valid_up_to(),
            _ => 0,
        };
        (shell::tidy(&String::from_utf8_lossy(&bytes[..bytes.len() - half])), half)
    }

    /// What was printed since the last time. `ended`: nothing follows.
    fn new(&mut self, ended: bool) -> String {
        let new = (self.total - self.seen) as usize;
        let (text, half) = self.end(new);
        self.seen = self.total - if ended { 0 } else { half as u64 };
        match new.saturating_sub(self.kept.len()) {
            0 => text,
            lost => format!("… [{lost} bytes dropped] …\n{text}"),
        }
    }
}

struct Job {
    id: u32,
    command: String,
    started: Instant,
    ended: Arc<Mutex<Option<Instant>>>,
    state: Arc<Mutex<State>>,
    log: Arc<Mutex<Log>>,
    /// Has the model heard that it ended?
    told: bool,
    by_user: bool,
    /// Ends the command: when it is used, and when it is dropped with the job.
    stop: Option<oneshot::Sender<()>>,
}

/// A command as the page and the terminal list it.
#[derive(Serialize)]
pub struct View {
    pub id: u32,
    pub command: String,
    pub running: bool,
    /// The exit code; None while it runs, and when it was stopped.
    pub code: Option<i32>,
    pub seconds: u64,
    /// The end of what it printed.
    pub output: String,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn time(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds} s"),
        120..=7199 => format!("{} min", seconds / 60),
        _ => format!("{} h", seconds / 3600),
    }
}

/// The first line of a command, short.
fn title(command: &str) -> String {
    let line = command.trim().lines().next().unwrap_or("");
    let short: String = line.chars().take(80).collect();
    if short.len() < command.trim().len() { format!("{short}…") } else { short }
}

impl Job {
    fn state(&self) -> State {
        *lock(&self.state)
    }

    fn seconds(&self) -> u64 {
        lock(&self.ended).unwrap_or_else(Instant::now).duration_since(self.started).as_secs()
    }

    fn status(&self) -> String {
        let time = time(self.seconds());
        match self.state() {
            State::Running => format!("running for {time}"),
            State::Ended(code) => format!("ended after {time} with exit code {code}"),
            State::Stopped if self.by_user => format!("stopped by the user after {time}"),
            State::Stopped => format!("stopped after {time}"),
        }
    }

    /// False when it has ended, or is about to.
    fn end(&mut self) -> bool {
        self.state() == State::Running && self.stop.take().is_some_and(|stop| stop.send(()).is_ok())
    }

    fn line(&self) -> String {
        format!("{} (`{}`, {})", self.id, title(&self.command), self.status())
    }
}

/// Wait for a command to end, but not longer than this.
async fn over(state: Arc<Mutex<State>>, most: Duration) {
    let _ = tokio::time::timeout(most, async {
        while *lock(&state) == State::Running {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

impl Background {
    fn jobs(&self) -> MutexGuard<'_, Vec<Job>> {
        lock(&self.jobs)
    }

    pub fn list(&self) -> Vec<View> {
        let view = |j: &Job| View {
            id: j.id,
            command: j.command.clone(),
            running: j.state() == State::Running,
            code: if let State::Ended(code) = j.state() { Some(code) } else { None },
            seconds: j.seconds(),
            output: lock(&j.log).end(4_000).0.trim_start_matches('\u{FFFD}').to_string(),
        };
        self.jobs().iter().map(view).collect()
    }

    /// The user ends a command. False when there is none with this number that still runs.
    pub async fn stop(&self, id: u32) -> bool {
        let state = {
            let mut jobs = self.jobs();
            let Some(job) = jobs.iter_mut().find(|j| j.id == id) else { return false };
            if !job.end() {
                return false;
            }
            job.by_user = true;
            job.state.clone()
        };
        over(state, STOP).await;
        true
    }

    /// End and forget those that were started after number `last`, and wait until they are
    /// gone: what they still wrote is known then.
    pub async fn end_after(&self, last: u32) {
        let (kept, gone): (Vec<Job>, Vec<Job>) = std::mem::take(&mut *self.jobs()).into_iter().partition(|j| j.id <= last);
        *self.jobs() = kept;
        for mut job in gone {
            job.end();
            over(job.state.clone(), STOP).await;
        }
    }

    /// End and forget all of them.
    pub fn end_all(&self) {
        self.jobs().clear();
    }

    /// The highest number so far.
    pub fn last(&self) -> u32 {
        self.jobs().last().map_or(0, |j| j.id)
    }

    /// Commands that ended by themselves since the model last looked, for the end of
    /// another tool's result: a server that broke is not noticed otherwise.
    pub fn news(&self) -> Option<String> {
        let mut news = String::new();
        for job in self.jobs().iter_mut().filter(|j| !j.told && j.state() != State::Running) {
            job.told = true;
            let (state, printed) = (job.state(), lock(&job.log).end(3_000).0);
            news.push_str(&format!("\n\n[Background command {} (`{}`) {}.", job.id, title(&job.command), job.status()));
            news.push_str(&match (state, clip(printed.trim(), 1_500)) {
                (State::Ended(1.. | ..=-1), text) if !text.is_empty() => format!(" The end of its output:]\n{text}"),
                (State::Ended(_), _) => format!(" BashOutput with id {} shows what it printed.]", job.id),
                _ => "]".into(),
            });
        }
        (!news.is_empty()).then_some(news)
    }
}

fn follow(mut pipe: impl AsyncRead + Unpin + Send + 'static, log: &Arc<Mutex<Log>>) -> tokio::task::JoinHandle<()> {
    let log = log.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut buf).await {
            lock(&log).push(&buf[..n]);
        }
    })
}

/// The Bash tool with `background`.
pub async fn start(ctx: &Arc<ToolCtx>, input: &Value) -> Result<ToolOutput> {
    let cmd = input["command"].as_str().ok_or_else(|| anyhow!("missing `command`"))?;
    {
        let jobs = ctx.background.jobs();
        let running = || jobs.iter().filter(|j| j.state() == State::Running);
        if let Some(same) = running().find(|j| j.command == cmd) {
            bail!("this command is already running in the background as number {} (for {}). Read its output with BashOutput; to start it again, stop it first (BashOutput with stop: true)", same.id, time(same.seconds()));
        }
        if running().count() >= MAX_RUNNING {
            bail!("{MAX_RUNNING} background commands are running already. Stop those that are no longer needed (BashOutput with stop: true): {}", running().map(Job::line).collect::<Vec<_>>().join(", "));
        }
    }
    let folder = ctx.before_command().await;
    // The reply it belongs to, and for a check what the files looked like.
    let reply = ctx.changes.lock().unwrap().as_ref().map(|r| (r.id().to_string(), r.state()));
    let mut child = shell::spawn(&shell::real_result(&shell::fitted(cmd)), &ctx.cwd, &ctx.config.env)?;
    let mut tree = ProcessTree::new(child.id());
    let (state, ended, log) = (Arc::new(Mutex::new(State::Running)), Arc::new(Mutex::new(None)), Arc::new(Mutex::new(Log::default())));
    let pipes = [child.stdout.take().map(|p| follow(p, &log)), child.stderr.take().map(|p| follow(p, &log))];
    let (stop, stopped) = oneshot::channel::<()>();
    let (state_in, ended_in, log_in) = (state.clone(), ended.clone(), log.clone());
    let (ctx_in, folder_in, cmd_in) = (Arc::downgrade(ctx), folder.clone(), cmd.to_string());
    tokio::spawn(async move {
        let end = tokio::select! {
            r = child.wait() => {
                tree.finished();
                State::Ended(r.ok().and_then(|s| s.code()).unwrap_or(-1))
            }
            _ = stopped => {
                // It waits for the programs to be gone, so not on a thread that others need.
                let _ = tokio::task::spawn_blocking(move || tree.kill()).await;
                let _ = child.start_kill();
                let _ = child.wait().await;
                State::Stopped
            }
        };
        *lock(&ended_in) = Some(Instant::now());
        // The last lines, which often say why.
        let _ = tokio::time::timeout(Duration::from_secs(1), futures_util::future::join_all(pipes.into_iter().flatten())).await;
        // As long as the same reply runs, its changes and what it showed count like those
        // of any command.
        if let (Some(ctx), Some((reply, before))) = (ctx_in.upgrade(), reply) {
            let same = |ctx: &ToolCtx| ctx.changes.lock().unwrap().as_ref().is_some_and(|r| r.id() == reply);
            if same(&ctx) {
                ctx.after_command(folder_in).await;
            }
            if let (State::Ended(code), true, true) = (end, crate::proof::is_check(&cmd_in), same(&ctx)) {
                let printed = lock(&log_in).end(KEEP).0;
                if let Some(r) = ctx.changes.lock().unwrap().as_mut() {
                    r.add_runs(crate::proof::runs(&cmd_in, Some(code), &printed), before, &printed);
                }
            }
        }
        *lock(&state_in) = end;
    });
    // Until it is in the list, a Stop of the reply ends it: nobody has its number yet.
    let mut job = Job { id: 0, command: cmd.to_string(), started: Instant::now(), ended, state, log, told: false, by_user: false, stop: Some(stop) };
    while job.state() == State::Running && job.started.elapsed() < FIRST_LOOK {
        if lock(&job.log).last.is_some_and(|t| t.elapsed() > SETTLED) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // What it did until now. The rest is looked for when it ends; not at the end of the
    // reply, because by then the user can have changed files too.
    ctx.after_command(folder).await;
    let mut jobs = ctx.background.jobs();
    job.id = jobs.last().map_or(0, |j| j.id) + 1;
    let out = look(&mut job);
    let ended = jobs.iter().filter(|j| j.state() != State::Running).count();
    let mut old = ended.saturating_sub(MAX_ENDED);
    jobs.retain(|j| j.state() == State::Running || old == 0 || { old -= 1; false });
    let id = job.id;
    let running = job.state() == State::Running;
    jobs.push(job);
    Ok(if running {
        ToolOutput::ok(format!("Started in the background as number {id}. BashOutput with id {id} shows what it prints from now on, and stops it.\n{}", out.content))
    } else {
        out
    })
}

/// What `job` has printed since the last look, and how it is doing.
fn look(job: &mut Job) -> ToolOutput {
    let state = job.state(); // before its output: what comes in between is seen next time
    let text = lock(&job.log).new(state != State::Running);
    job.told |= state != State::Running;
    let text = if text.trim().is_empty() { NOTHING } else { text.trim_end() };
    let s = clip(text, MAX_SHOWN) + &format!("\n[{}]", job.status());
    match state {
        State::Ended(code) if code != 0 => ToolOutput::err(s),
        _ => ToolOutput::ok(s),
    }
}

/// The BashOutput tool.
pub async fn output(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let background = &ctx.background;
    let id = {
        let jobs = background.jobs();
        let known = || jobs.iter().map(Job::line).collect::<Vec<_>>().join(", ");
        // Some write "bash_1".
        let written = || input["id"].as_str()?.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().ok();
        match (input["id"].as_u64().or_else(written), jobs.as_slice()) {
            (_, []) => bail!("no command runs in the background, and none did in this chat since Noesys was started. Start one with Bash and background: true"),
            (Some(id), jobs) => jobs.iter().find(|j| u64::from(j.id) == id).map(|j| j.id).ok_or_else(|| anyhow!("there is no background command {id}. There are: {}", known()))?,
            (None, [job]) => job.id,
            (None, _) => bail!("missing `id`. There are: {}", known()),
        }
    };
    let gone = || anyhow!("the background command {id} is gone");
    let (state, wait) = {
        let mut jobs = background.jobs();
        let job = jobs.iter_mut().find(|j| j.id == id).ok_or_else(gone)?;
        let wait = if input["stop"].as_bool() == Some(true) {
            job.end();
            STOP
        } else {
            Duration::from_millis(input["wait_ms"].as_u64().unwrap_or(0).min(MAX_WAIT))
        };
        (job.state.clone(), wait)
    };
    over(state, wait).await;
    let mut jobs = background.jobs();
    let job = jobs.iter_mut().find(|j| j.id == id).ok_or_else(gone)?;
    let mut out = look(job);
    if wait.is_zero() && out.content.starts_with(NOTHING) && job.state() == State::Running {
        // Some models ask again and again.
        out.content.push_str("\nTo wait until it ends, give wait_ms. A server doesn't end: go on with your work.");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::test_ctx;
    use super::*;
    use serde_json::json;

    fn ctx(name: &str) -> (Arc<ToolCtx>, std::path::PathBuf) {
        let (ctx, dir) = test_ctx(name);
        (Arc::new(ctx), dir)
    }

    /// Prints `first`, then `last` once the file `go` is there, and ends with code 3.
    fn waiting() -> Value {
        json!({"background": true, "command": if cfg!(windows) {
            "'first'; while (-not (Test-Path go)) { Start-Sleep -Milliseconds 50 }; Set-Content made.txt x; 'last'; exit 3"
        } else {
            "echo first; while [ ! -e go ]; do sleep 0.05; done; echo x > made.txt; echo last; exit 3"
        }})
    }

    async fn until(what: impl Fn() -> bool) {
        let begun = Instant::now();
        while !what() {
            assert!(begun.elapsed() < Duration::from_secs(25), "waited too long");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn a_command_goes_on_and_its_output_comes_in_parts() {
        let (ctx, dir) = ctx("bg-parts");
        let read = |input: Value| {
            let ctx = &ctx;
            async move { output(ctx, &input).await }
        };
        assert!(read(json!({"id": 1})).await.err().is_some_and(|e| e.to_string().contains("no command runs")));
        let mut out = start(&ctx, &waiting()).await.unwrap();
        assert!(!out.is_error && out.content.contains("as number 1") && out.content.contains("\n[running for"), "{}", out.content);
        // On a busy computer the shell can take longer to start than the first look.
        if !out.content.contains("\nfirst\n") {
            until(|| lock(&ctx.background.jobs()[0].log).total > 0).await;
            out = read(json!({"id": 1})).await.unwrap();
        }
        assert!(out.content.contains("first\n[running for"), "{}", out.content);
        let again = start(&ctx, &waiting()).await.err().expect("an error").to_string();
        assert!(again.contains("already running in the background as number 1"), "{again}");
        let out = read(json!({"id": 1})).await.unwrap().content;
        assert!(out.starts_with("(no new output)\n[running for") && out.contains("give wait_ms"), "{out}");
        assert!(ctx.background.news().is_none());
        std::fs::write(dir.join("go"), "").unwrap();
        // The only one there is, so the number can be left out.
        let out = read(json!({"wait_ms": 20_000})).await.unwrap();
        assert!(out.is_error && out.content.starts_with("last\n[ended after") && out.content.ends_with("exit code 3]"), "{}", out.content);
        assert!(ctx.background.news().is_none(), "it knows already");
        let list = ctx.background.list();
        assert!(list.len() == 1 && !list[0].running && list[0].code == Some(3) && list[0].output == "first\nlast\n", "{:?}", list[0].output);
        assert!(read(json!({"id": 7})).await.err().is_some_and(|e| e.to_string().contains("There are: 1 (`")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn one_that_ends_unseen_is_news_and_its_changes_count() {
        let (ctx, dir) = ctx("bg-news");
        let chat = dir.join("chat");
        *ctx.changes.lock().unwrap() = Some(crate::changes::Recorder::new(&chat));
        start(&ctx, &waiting()).await.unwrap();
        std::fs::write(dir.join("go"), "").unwrap();
        until(|| !ctx.background.list()[0].running).await;
        let news = ctx.background.news().expect("news");
        assert!(news.contains("[Background command 1 (`") && news.contains(") ended after") && news.contains("exit code 3"), "{news}");
        assert!(news.ends_with("first\nlast"), "{news}");
        assert!(ctx.background.news().is_none(), "only once");
        let state = ctx.changes.lock().unwrap().as_ref().unwrap().state();
        assert!(state.iter().any(|(p, now)| p.ends_with("made.txt") && now.is_some()), "{state:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stopping_ends_all_that_it_started() {
        let (ctx, dir) = ctx("bg-stop");
        let mark = dir.join("mark.txt");
        // The grandchild writes the file only if it outlives the stop.
        let cmd = |n: u32| {
            json!({"command": match cfg!(windows) {
                true => format!("powershell -NoProfile -Command \"Set-Content ready{n}.txt 1; 'up'; Start-Sleep 9; Set-Content mark.txt x\""),
                false => format!("sh -c 'echo 1 > ready{n}.txt; echo up; sleep 9; echo x > mark.txt'; echo"),
            }})
        };
        let (one, two) = (cmd(1), cmd(2));
        let (a, b) = tokio::join!(start(&ctx, &one), start(&ctx, &two));
        assert!(!a.unwrap().is_error && !b.unwrap().is_error);
        until(|| dir.join("ready1.txt").exists() && dir.join("ready2.txt").exists()).await;
        let out = output(&ctx, &json!({"id": "bash_1", "stop": true})).await.unwrap();
        assert!(!out.is_error && out.content.contains("[stopped after"), "{}", out.content);
        assert!(!ctx.background.stop(1).await && ctx.background.last() == 2);
        // What a try of Climb started goes with it.
        ctx.background.end_after(1).await;
        assert_eq!(ctx.background.list().len(), 1);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!mark.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn long_output_is_kept_from_its_end() {
        let mut log = Log::default();
        log.push("a é".as_bytes());
        log.push(&[0xc3]);
        assert_eq!(log.new(false), "a é", "half a letter waits for the rest");
        log.push(&[0xa9, b'!']);
        assert_eq!(log.new(false), "é!");
        assert_eq!(log.new(false), "");
        log.push(&vec![b'.'; KEEP]);
        log.push(b" end");
        let text = log.new(true);
        assert!(text.starts_with("… [4 bytes dropped] …\n...") && text.ends_with(". end"), "{}", &text[..60]);
        assert!(log.kept.len() == KEEP && log.end(4).0 == " end");
    }
}
