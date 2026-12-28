//! Spending: a ledger of every model call with what it cost, and a monthly limit.
//!
//! The router books each call here when it ends, under the model that answered, so
//! chats, Climb, sub-agents, summaries, titles, the gateway and the terminal are all
//! counted once. It only does so inside `scope`, which says who is asking.
//!
//! ~/.noesys/usage holds one file per month, `2026-12.jsonl`, a line per call: time,
//! model, chat id, tokens and dollars, never what was said. The dollars are an
//! estimate made at the time of the call, so a later price change leaves them alone.

use crate::climb;
use crate::config;
use crate::router::Router;
use crate::types::{Completion, Usage};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

pub fn dir() -> PathBuf {
    config::home_dir().join("usage")
}

/// This month as "2026-12", on the user's calendar.
pub fn this_month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

pub fn valid_month(m: &str) -> bool {
    m.len() == 7 && m.bytes().enumerate().all(|(i, b)| if i == 4 { b == b'-' } else { b.is_ascii_digit() })
}

/// Held while a file in the folder is written.
fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- booking calls

/// One model call. No tokens at all means that the provider reported none, as when
/// a reply is stopped half-way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Local time with its offset, so a call keeps its day when the user travels.
    pub at: String,
    /// The "provider/model" that answered.
    pub model: String,
    /// The chat's id, "api" for the gateway or "terminal".
    pub chat: String,
    #[serde(flatten)]
    pub tokens: Usage,
    /// Estimated dollars; None when the price or the tokens aren't known.
    #[serde(default)]
    pub usd: Option<f64>,
}

impl Entry {
    fn uncounted(&self) -> bool {
        self.tokens.input_tokens + self.tokens.output_tokens == 0
    }
}

/// Where the calls of the running task are booked, and for whom.
#[derive(Clone)]
struct Book {
    dir: PathBuf,
    chat: String,
}

tokio::task_local! {
    static BOOK: Book;
}

/// Run `f` and book its model calls under `chat`. A task spawned inside needs its own.
pub async fn scope<F: Future>(chat: &str, f: F) -> F::Output {
    scope_in(dir(), chat, f).await
}

pub(crate) async fn scope_in<F: Future>(dir: PathBuf, chat: &str, f: F) -> F::Output {
    BOOK.scope(Book { dir, chat: chat.to_string() }, f).await
}

/// Why the running task may not call a model now, if so.
pub fn refusal() -> Option<String> {
    BOOK.try_with(|b| blocked_in(&b.dir)).ok().flatten()
}

/// A request to a model. It is booked when the answer is complete, or when it ends
/// in any other way after the model had begun: that costs money too.
pub struct Call<'a> {
    book: Option<Book>,
    router: &'a Router,
    /// What was asked for (perhaps an alias with a price of its own), and what it stands for.
    spec: &'a str,
    target: &'a str,
    begun: AtomicBool,
}

impl<'a> Call<'a> {
    pub fn new(router: &'a Router, spec: &'a str, target: &'a str) -> Self {
        Call { book: BOOK.try_with(Book::clone).ok(), router, spec, target, begun: AtomicBool::new(false) }
    }

    /// The model has sent something.
    pub fn begin(&self) {
        self.begun.store(true, Ordering::Relaxed);
    }

    pub fn answered(mut self, c: &Completion) {
        // Claude may hand a request to another model, and names itself with a date.
        let same = climb::undated(&c.served_by) == climb::undated(self.target);
        let (model, spec) = if same { (self.target, self.spec) } else { (c.served_by.as_str(), c.served_by.as_str()) };
        self.book(model, spec, c.usage);
    }

    fn book(&mut self, model: &str, spec: &str, tokens: Usage) {
        let Some(book) = self.book.take() else { return };
        let mut e = Entry { at: now(), model: model.to_string(), chat: book.chat, tokens, usd: climb::cost(self.router, spec, &[tokens]) };
        if e.uncounted() {
            // Whatever it was, a free model's call cost nothing.
            let some = Usage { input_tokens: 1, output_tokens: 1, ..Default::default() };
            e.usd = climb::cost(self.router, spec, &[some]).filter(|d| *d == 0.0);
        }
        // The reply matters more than its line in the ledger.
        if let Err(err) = append(&book.dir, &e) {
            eprintln!("note: could not note what a model call cost: {err:#}");
        }
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        if self.begun.load(Ordering::Relaxed) {
            self.book(self.target, self.spec, Usage::default());
        }
    }
}

fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

fn month_file(dir: &Path, month: &str) -> PathBuf {
    dir.join(format!("{month}.jsonl"))
}

fn append(dir: &Path, e: &Entry) -> Result<()> {
    let line = serde_json::to_string(e)? + "\n";
    let _g = lock();
    std::fs::create_dir_all(dir)?;
    let path = month_file(dir, e.at.get(..7).context("a time without a month")?);
    let mut f = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
    // After a crash the last line can be cut off: don't lose this one with it.
    let mut last = [b'\n'];
    if f.seek(SeekFrom::End(-1)).is_ok() {
        f.read_exact(&mut last)?;
    }
    let line = if last == *b"\n" { line } else { format!("\n{line}") };
    // One write to a file opened for appending: another Noesys can't get in between.
    Ok(f.write_all(line.as_bytes())?)
}

// ---------------------------------------------------------------- reading it

/// The calls of a month. Lines that can't be read are skipped.
fn read(dir: &Path, month: &str) -> Vec<Entry> {
    let data = std::fs::read(month_file(dir, month)).unwrap_or_default();
    data.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect()
}

fn spent(dir: &Path, month: &str) -> f64 {
    read(dir, month).iter().filter_map(|e| e.usd).sum()
}

/// What was spent this month, everywhere in Noesys.
pub fn spent_this_month() -> f64 {
    spent(&dir(), &this_month())
}

#[derive(Default, Serialize)]
pub struct Sum {
    pub usd: f64,
    pub calls: u64,
    /// Calls with tokens but no known price, and calls without a token count:
    /// neither is in `usd`.
    pub unpriced: u64,
    pub uncounted: u64,
    pub tokens: Usage,
}

impl Sum {
    fn add(&mut self, e: &Entry) {
        self.calls += 1;
        self.tokens.add(&e.tokens);
        match e.usd {
            Some(d) => self.usd += d,
            None if e.uncounted() => self.uncounted += 1,
            None => self.unpriced += 1,
        }
    }
}

#[derive(Default, Serialize)]
pub struct Month {
    pub total: Sum,
    pub models: BTreeMap<String, Sum>,
    /// By date, such as "2026-12-24"; days without calls are left out.
    pub days: BTreeMap<String, Sum>,
}

pub fn month(dir: &Path, month: &str) -> Month {
    let mut m = Month::default();
    for e in read(dir, month) {
        m.total.add(&e);
        m.models.entry(e.model.clone()).or_default().add(&e);
        m.days.entry(e.at.chars().take(10).collect()).or_default().add(&e);
    }
    m
}

/// The months there is something to show for, the newest first; always this one.
pub fn months(dir: &Path) -> Vec<String> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut all: Vec<String> =
        files.filter_map(|f| Some(f.file_name().to_str()?.strip_suffix(".jsonl")?.to_string())).filter(|m| valid_month(m)).collect();
    all.push(this_month());
    all.sort_by(|a, b| b.cmp(a));
    all.dedup();
    all
}

/// Put back a month from a backup. The calls made since stay: they were paid too.
pub fn restore(file: &Path, backup: &[u8]) -> Result<()> {
    let _g = lock();
    let mut data = std::fs::read(file).unwrap_or_default();
    let here: HashSet<Vec<u8>> = data.split(|b| *b == b'\n').map(<[u8]>::to_vec).collect();
    if data.last().is_some_and(|b| *b != b'\n') {
        data.push(b'\n');
    }
    for line in backup.split(|b| *b == b'\n').filter(|l| !l.is_empty() && !here.contains(*l)) {
        data.extend_from_slice(line);
        data.push(b'\n');
    }
    config::write_file(file, data)
}

// ---------------------------------------------------------------- the monthly limit

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub dollars: f64,
    /// Refuse to call models once it is reached, instead of only saying so.
    pub stop: bool,
}

/// How this month stands against the limit.
#[derive(Debug, PartialEq, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub limit: Limit,
    pub spent: f64,
    pub over: bool,
}

/// A file of its own, read at every use: a new limit counts at once, also for
/// replies that are running and for a Noesys in the terminal.
fn limit_file(dir: &Path) -> PathBuf {
    dir.join("limit.json")
}

fn limit(dir: &Path) -> Result<Option<Limit>> {
    let path = limit_file(dir);
    match std::fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data).map(Some).with_context(|| {
            format!("The monthly spending limit in {} can't be read. Set it again in Settings → Spending", path.display())
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn set_limit(dir: &Path, limit: Option<Limit>) -> Result<()> {
    let _g = lock();
    match limit {
        Some(l) => config::write_file(&limit_file(dir), serde_json::to_vec(&l)?),
        None => match std::fs::remove_file(limit_file(dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
    }
}

/// None without a limit.
pub fn status(dir: &Path) -> Result<Option<Status>> {
    let Some(limit) = limit(dir)? else { return Ok(None) };
    let spent = spent(dir, &this_month());
    // Many tiny amounts don't add up exactly.
    Ok(Some(Status { limit, spent, over: spent + 1e-9 >= limit.dollars }))
}

/// Why no model may be called now: the limit is reached and set to stop.
pub fn blocked() -> Option<String> {
    blocked_in(&dir())
}

fn blocked_in(dir: &Path) -> Option<String> {
    match status(dir) {
        Ok(Some(s)) if s.over && s.limit.stop => Some(format!(
            "The monthly spending limit is reached: about {} of {}. Raise it in Settings → Spending, or wait for next month.",
            money(s.spent),
            money(s.limit.dollars)
        )),
        Ok(_) => None,
        // Spending on without a limit is the worse mistake.
        Err(e) => Some(format!("{e:#}")),
    }
}

pub fn money(dollars: f64) -> String {
    if dollars > 0.0 && dollars < 0.01 {
        return "less than $0.01".into();
    }
    format!("${dollars:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("noesys-test-spending-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn entry(at: &str, model: &str, input_tokens: u64, usd: Option<f64>) -> Entry {
        Entry { at: at.into(), model: model.into(), chat: "c_1".into(), tokens: Usage { input_tokens, ..Default::default() }, usd }
    }

    #[test]
    fn a_month_adds_up_by_model_and_day() {
        let d = temp("sum");
        for e in [
            entry("2026-11-30T23:59:59.000+01:00", "a/x", 1, Some(9.0)),
            entry("2026-12-01T00:00:00.000+01:00", "a/x", 10, Some(1.0)),
            entry("2026-12-01T10:00:00.000+01:00", "b/y", 20, None),
            entry("2026-12-31T23:00:00.000-08:00", "a/x", 30, Some(2.0)),
            entry("2026-12-31T23:00:01.000-08:00", "a/x", 0, None),
        ] {
            append(&d, &e).unwrap();
        }
        let m = month(&d, "2026-12");
        assert_eq!((m.total.usd, m.total.calls, m.total.unpriced, m.total.uncounted, m.total.tokens.input_tokens), (3.0, 4, 1, 1, 60));
        assert_eq!(m.models.iter().map(|(k, s)| (k.as_str(), s.usd, s.calls)).collect::<Vec<_>>(), [("a/x", 3.0, 3), ("b/y", 0.0, 1)]);
        assert_eq!(m.days.keys().collect::<Vec<_>>(), ["2026-12-01", "2026-12-31"]);
        assert_eq!(months(&d).iter().filter(|m| m.as_str() < "2027").rev().take(2).collect::<Vec<_>>(), ["2026-11", "2026-12"]);
        assert!(valid_month("2026-12") && !valid_month("../../x") && !valid_month("2026-1") && !valid_month("2026/12"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_cut_off_line_costs_only_itself() {
        let d = temp("damaged");
        let e = entry("2026-12-01T00:00:00.000+01:00", "a/x", 10, Some(1.0));
        append(&d, &e).unwrap();
        let file = month_file(&d, "2026-12");
        let mut data = std::fs::read(&file).unwrap();
        data.extend_from_slice(b"{\"at\":\"2026-12-01T");
        std::fs::write(&file, data).unwrap();
        append(&d, &e).unwrap();
        assert_eq!(read(&d, "2026-12"), [e.clone(), e]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn calls_at_the_same_time_are_all_kept() {
        let d = temp("threads");
        std::thread::scope(|s| {
            for t in 0..8 {
                let d = &d;
                s.spawn(move || (0..50).for_each(|i| append(d, &entry("2026-12-01T00:00:00.000+01:00", "a/x", t * 100 + i + 1, Some(0.5))).unwrap()));
            }
        });
        let all = read(&d, "2026-12");
        assert_eq!(all.len(), 400);
        assert_eq!(all.iter().map(|e| e.tokens.input_tokens).collect::<HashSet<_>>().len(), 400);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_restore_keeps_the_calls_made_since() {
        let d = temp("restore");
        let e = |s: u32| entry(&format!("2026-12-01T00:00:{s:02}.000+01:00"), "a/x", 10, Some(1.0));
        append(&d, &e(1)).unwrap();
        append(&d, &e(2)).unwrap();
        let file = month_file(&d, "2026-12");
        let backup = std::fs::read(&file).unwrap();
        append(&d, &e(3)).unwrap();
        restore(&file, &backup).unwrap();
        assert_eq!(read(&d, "2026-12"), [e(1), e(2), e(3)]);
        std::fs::remove_file(&file).unwrap();
        restore(&file, &backup).unwrap();
        assert_eq!(read(&d, "2026-12"), [e(1), e(2)]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_limit_warns_or_stops() {
        let d = temp("limit");
        assert_eq!(status(&d).unwrap(), None);
        for _ in 0..3 {
            append(&d, &entry(&now(), "a/x", 1, Some(0.1))).unwrap();
        }
        let set = |dollars, stop| set_limit(&d, Some(Limit { dollars, stop })).unwrap();
        set(0.3, false); // 0.1 three times is a little more or less than 0.3
        assert!(status(&d).unwrap().unwrap().over);
        assert_eq!(blocked_in(&d), None, "it only warns");
        set(0.3, true);
        assert!(blocked_in(&d).unwrap().contains("about $0.30 of $0.30"));
        set(0.31, true);
        assert_eq!(blocked_in(&d), None);
        std::fs::write(limit_file(&d), "{").unwrap();
        assert!(blocked_in(&d).unwrap().contains("Set it again"));
        set_limit(&d, None).unwrap();
        set_limit(&d, None).unwrap();
        assert_eq!(status(&d).unwrap(), None);
        let _ = std::fs::remove_dir_all(d);
    }
}
