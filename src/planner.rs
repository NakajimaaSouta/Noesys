//! The planner: the user's tasks and events, kept in ~/.noesys/planner/planner.json.
//! The model looks things up and changes them with the Planner tool, so nothing of
//! it is sent along with every message. What it deletes goes to a trash.
//!
//! Dates are the user's local ones, without a time zone: "2026-12-25" for a whole
//! day, "2026-12-25T15:00" with a time. Written this way they sort as text.

pub mod reminders;
mod repeat;
mod tool;

pub use tool::{prompt_section, run_tool, tool_spec};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const MAX_ITEMS: usize = 10_000;
pub const MAX_TITLE: usize = 300;
pub const MAX_NOTES: usize = 10_000;
pub const MAX_TAGS: usize = 10;
const MAX_TAG: usize = 40;
/// Tags in the whole planner.
const MAX_ALL_TAGS: usize = 500;
const MAX_SUBTASKS: usize = 100;
const MAX_COMMENTS: usize = 200;
const MAX_COMMENT: usize = 5_000;
/// The colours a tag can have; the page has a shade of each for every theme.
pub const COLORS: &[&str] = &["blue", "green", "orange", "purple", "red", "yellow", "pink", "brown", "gray"];

/// Serialises read-modify-write of planner.json.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Task,
    Event,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Todo,
    Doing,
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    #[default]
    None,
    Low,
    Medium,
    High,
}

/// What the model may do with the planner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Off,
    Read,
    #[default]
    Write,
}

/// A step of a task. It has no date or status of its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subtask {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub text: String,
    pub created: i64,
    /// "user" or "noesys", as in `Item`.
    #[serde(deserialize_with = "crate::memory::read_source")]
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    /// One of `COLORS`.
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    /// When work on a task starts. An event starts at `when`.
    #[serde(default)]
    pub start: Option<String>,
    /// When a task is due or an event starts.
    #[serde(default)]
    pub when: Option<String>,
    /// When an event ends; the last day of one that takes whole days.
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<repeat::Repeat>,
    /// The last day on which it may repeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The first day of what repeats: the days are counted from here, or a task of the 31st
    /// would stay on the 28th after February.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Days on which a repeating event is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<String>,
    /// Of a task; events leave it alone.
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The id of a project of the web UI, "" for none.
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub subtasks: Vec<Subtask>,
    /// Oldest first.
    #[serde(default)]
    pub comments: Vec<Comment>,
    pub created: i64,
    pub updated: i64,
    /// "user" or "noesys" (added by the model).
    #[serde(deserialize_with = "crate::memory::read_source")]
    pub source: String,
    /// When it was put in the trash.
    #[serde(default)]
    pub deleted: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub reminders: reminders::Settings,
    /// The number of the newest id, of items, subtasks and comments. Ids are short, because
    /// models copy them.
    #[serde(default)]
    last_id: u64,
    #[serde(default)]
    pub items: Vec<Item>,
    /// Every tag in use, and those made for later.
    #[serde(default)]
    pub tags: Vec<Tag>,
}

/// What to change; None leaves a field as it is, "" clears a date. Subtasks and comments
/// are changed one by one, so that two windows, or the user and the model, don't undo each other.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    pub kind: Option<Kind>,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub start: Option<String>,
    pub when: Option<String>,
    pub end: Option<String>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    pub tags: Option<Vec<String>>,
    pub project: Option<String>,
    /// One of `repeat::NAMES`.
    pub repeat: Option<String>,
    pub until: Option<String>,
    /// Days to leave out of a repeating event, and to put back.
    pub skip: Vec<String>,
    pub unskip: Vec<String>,
    /// Titles.
    pub add_subtasks: Vec<String>,
    pub set_subtasks: Vec<SubtaskChange>,
    /// Ids.
    pub delete_subtasks: Vec<String>,
    /// Text to add.
    pub comment: Option<String>,
    pub set_comments: Vec<CommentChange>,
    /// Ids.
    pub delete_comments: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SubtaskChange {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    done: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CommentChange {
    id: String,
    text: String,
}

/// One change by the model, so that Climb can take it back.
pub struct Change {
    before: Option<Item>,
    after: Item,
    /// Tags that didn't exist before.
    new_tags: Vec<String>,
}

// ---------------------------------------------------------------- storage

fn path() -> PathBuf {
    crate::config::home_dir().join("planner").join("planner.json")
}

/// A damaged file is an error, so it is never overwritten with an empty one.
pub fn read() -> Result<Store> {
    let p = path();
    if !p.exists() {
        return Ok(Store::default());
    }
    let mut s: Store =
        serde_json::from_str(&std::fs::read_to_string(&p)?).map_err(|e| anyhow!("{} is damaged ({e}); fix it or move it away first", p.display()))?;
    s.list_used_tags();
    Ok(s)
}

/// Wait until no other Noesys, such as the one in a terminal, is changing the planner.
/// The lock ends with the file. It isn't in the planner's folder: a backup reads all
/// files there, and Windows refuses to read a locked one.
fn lock_file(wait: Duration) -> Result<std::fs::File> {
    let p = crate::config::home_dir().join("planner.lock");
    std::fs::create_dir_all(crate::config::home_dir())?;
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&p).with_context(|| format!("opening {}", p.display()))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < wait => std::thread::sleep(Duration::from_millis(10)),
            Err(std::fs::TryLockError::WouldBlock) => bail!("another Noesys is changing the schedule; try again"),
            Err(std::fs::TryLockError::Error(e)) => return Err(e).context("could not lock the schedule"),
        }
    }
}

/// Change the store under the lock and save it.
pub fn update<T>(f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file = lock_file(Duration::from_secs(5))?;
    let mut s = read()?;
    let out = f(&mut s)?;
    crate::config::write_file(&path(), serde_json::to_vec_pretty(&s)?)?;
    Ok(out)
}

/// Off when the file can't be read: who turned it off must not be overruled.
pub fn access() -> Access {
    read().map(|s| s.access).unwrap_or(Access::Off)
}

/// Does the user get reminders?
pub fn reminds() -> bool {
    reminders::available() && read().is_ok_and(|s| s.reminders.on)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------- dates

const DAY: &str = "%Y-%m-%d";
const MINUTE: &str = "%Y-%m-%dT%H:%M";

/// A date as it is stored, or None for "".
fn clean_when(s: &str) -> Result<Option<String>> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if let Ok(d) = NaiveDate::parse_from_str(t, DAY) {
        return Ok(Some(d.format(DAY).to_string()));
    }
    let t = t.replacen(' ', "T", 1);
    [MINUTE, "%Y-%m-%dT%H:%M:%S"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(&t, f).ok())
        .map(|d| Some(d.format(MINUTE).to_string()))
        .ok_or_else(|| anyhow!("`{s}` is not a date: write 2026-12-25, or 2026-12-25T15:00 with a time (local, without a time zone)"))
}

fn has_time(when: &str) -> bool {
    when.contains('T')
}

/// The date of "2026-12-25T15:00".
fn day(when: &str) -> &str {
    when.split('T').next().unwrap_or(when)
}

fn moment(when: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(when, MINUTE).ok().or_else(|| Some(NaiveDate::parse_from_str(when, DAY).ok()?.and_time(NaiveTime::MIN)))
}

/// "Fri 2026-12-25 15:00": models often get the day of the week wrong.
fn shown(when: &str) -> String {
    match moment(when) {
        Some(d) if has_time(when) => d.format("%a %Y-%m-%d %H:%M").to_string(),
        Some(d) => d.format("%a %Y-%m-%d").to_string(),
        None => when.to_string(),
    }
}

/// The end of an event that moved from `from` to `to`: it stays as long as it was.
fn moved_end(from: &str, to: &str, end: &str) -> Option<String> {
    if has_time(from) != has_time(to) {
        return None;
    }
    let end = moment(end)?.checked_add_signed(moment(to)? - moment(from)?)?;
    Some(end.format(if has_time(to) { MINUTE } else { DAY }).to_string())
}

// ---------------------------------------------------------------- changes

fn clean_title(s: &str) -> Result<String> {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        bail!("the title is empty");
    }
    if t.chars().count() > MAX_TITLE {
        bail!("keep the title under {MAX_TITLE} characters; details belong in the notes");
    }
    Ok(t)
}

fn clean_comment(s: &str) -> Result<String> {
    let t = s.trim();
    if t.is_empty() {
        bail!("the comment is empty");
    }
    if t.chars().count() > MAX_COMMENT {
        bail!("keep a comment under {MAX_COMMENT} characters");
    }
    Ok(t.to_string())
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Without the `#`, and without commas: they separate tags where they are typed.
fn clean_tag(t: &str) -> Result<String> {
    let t = t.trim().trim_start_matches('#').replace(',', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > MAX_TAG {
        bail!("keep each tag under {MAX_TAG} characters");
    }
    Ok(t)
}

fn clean_tags(tags: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = clean_tag(t)?;
        if !t.is_empty() && !out.iter().any(|o| same(o, &t)) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        bail!("at most {MAX_TAGS} tags");
    }
    Ok(out)
}

impl Item {
    /// `source`: who does it. `last_id`: see `Store`.
    fn apply(&mut self, f: &Fields, source: &str, last_id: &mut u64) -> Result<()> {
        if let Some(k) = f.kind {
            self.kind = k;
        }
        if let Some(t) = &f.title {
            self.title = clean_title(t)?;
        }
        if self.title.is_empty() {
            bail!("the title is empty");
        }
        if let Some(n) = &f.notes {
            if n.chars().count() > MAX_NOTES {
                bail!("keep the notes under {MAX_NOTES} characters");
            }
            self.notes = n.trim().to_string();
        }
        let was = self.when.clone();
        if let Some(w) = &f.when {
            let new = clean_when(w)?;
            if f.end.is_none() {
                self.end = match (&self.when, &new, &self.end) {
                    (Some(from), Some(to), Some(end)) => moved_end(from, to, end),
                    _ => None,
                };
            }
            self.when = new;
        }
        if let Some(s) = &f.start {
            self.start = clean_when(s)?;
        }
        if let Some(e) = &f.end {
            self.end = clean_when(e)?;
        }
        if let Some(s) = f.status {
            self.status = s;
        }
        if let Some(p) = f.priority {
            self.priority = p;
        }
        if let Some(t) = &f.tags {
            self.tags = clean_tags(t)?;
        }
        if let Some(p) = &f.project {
            self.project = p.clone();
        }
        self.apply_lists(f, source, last_id)?;
        match self.kind {
            Kind::Task => {
                if f.end.is_some() && self.end.is_some() {
                    bail!("a task has no end, only the date it is due (`when`); use an event for a span of time");
                }
                self.end = None;
                if let (Some(start), Some(due)) = (&self.start, &self.when) {
                    let late = if has_time(start) && has_time(due) { start > due } else { day(start) > day(due) };
                    if late {
                        bail!("the task would be due ({}) before it starts ({})", shown(due), shown(start));
                    }
                }
            }
            Kind::Event => {
                if f.start.is_some() && self.start.is_some() {
                    bail!("an event starts at `when`; only tasks have a `start`");
                }
                self.start = None;
                if f.status.is_some() || f.priority.is_some_and(|p| p != Priority::None) {
                    bail!("only tasks have a status and a priority");
                }
                (self.status, self.priority) = Default::default();
                let Some(when) = &self.when else { bail!("an event needs a start (`when`)") };
                if let Some(end) = &self.end {
                    if has_time(when) != has_time(end) {
                        bail!("the start and the end must both have a time, or both have none");
                    }
                    if end < when {
                        bail!("the event would end ({}) before it starts ({})", shown(end), shown(when));
                    }
                }
            }
        }
        self.apply_repeat(f, was.as_deref(), &chrono::Local::now().format(DAY).to_string())
    }

    fn apply_lists(&mut self, f: &Fields, source: &str, last_id: &mut u64) -> Result<()> {
        let mut new_id = |letter: char| {
            *last_id += 1;
            format!("{letter}{last_id}")
        };
        for title in &f.add_subtasks {
            self.subtasks.push(Subtask { id: new_id('s'), title: clean_title(title)?, done: false });
        }
        for c in &f.set_subtasks {
            let s = self.subtasks.iter_mut().find(|s| s.id == c.id).ok_or_else(|| anyhow!("there is no subtask `{}`", c.id))?;
            if let Some(t) = &c.title {
                s.title = clean_title(t)?;
            }
            s.done = c.done.unwrap_or(s.done);
        }
        for id in &f.delete_subtasks {
            let k = self.subtasks.iter().position(|s| s.id == *id).ok_or_else(|| anyhow!("there is no subtask `{id}`"))?;
            self.subtasks.remove(k);
        }
        if self.subtasks.len() > MAX_SUBTASKS {
            bail!("at most {MAX_SUBTASKS} subtasks");
        }
        if let Some(text) = &f.comment {
            self.comments.push(Comment { id: new_id('c'), text: clean_comment(text)?, created: now_ms(), source: source.into() });
        }
        for c in &f.set_comments {
            let old = self.comments.iter_mut().find(|x| x.id == c.id).ok_or_else(|| anyhow!("there is no comment `{}`", c.id))?;
            old.text = clean_comment(&c.text)?;
        }
        for id in &f.delete_comments {
            let k = self.comments.iter().position(|c| c.id == *id).ok_or_else(|| anyhow!("there is no comment `{id}`"))?;
            self.comments.remove(k);
        }
        if self.comments.len() > MAX_COMMENTS {
            bail!("at most {MAX_COMMENTS} comments");
        }
        Ok(())
    }

    /// The last day it takes up.
    fn last(&self) -> Option<&str> {
        self.end.as_deref().or(self.when.as_deref())
    }

    fn open(&self) -> bool {
        self.kind == Kind::Task && self.status != Status::Done
    }

    fn overdue(&self, now: &str) -> bool {
        self.open() && self.when.as_deref().is_some_and(|w| if has_time(w) { w < now } else { w < day(now) })
    }
}

impl Store {
    fn at(&self, id: &str) -> Result<usize> {
        let id = id.trim().trim_matches(['[', ']']);
        self.items.iter().position(|i| i.id == id).ok_or_else(|| anyhow!("nothing in the schedule has the id `{id}`"))
    }

    fn change(&mut self, id: &str, f: impl FnOnce(&mut Item, &mut u64) -> Result<()>) -> Result<Change> {
        let k = self.at(id)?;
        let before = self.items[k].clone();
        let mut after = before.clone();
        f(&mut after, &mut self.last_id)?;
        let new_tags = self.register(&mut after.tags)?;
        after.updated = now_ms();
        self.items[k] = after.clone();
        Ok(Change { before: Some(before), after, new_tags })
    }

    /// Write `tags` the way the list has them, and add those it doesn't. Returns the new ones.
    fn register(&mut self, tags: &mut [String]) -> Result<Vec<String>> {
        let mut new = Vec::new();
        for t in tags {
            match self.tags.iter().find(|x| same(&x.name, t)) {
                Some(known) => *t = known.name.clone(),
                None if self.tags.len() >= MAX_ALL_TAGS => bail!("the schedule has {MAX_ALL_TAGS} tags; delete some first"),
                None => {
                    self.tags.push(Tag { name: t.clone(), color: self.next_color().into() });
                    new.push(t.clone());
                }
            }
        }
        Ok(new)
    }

    /// The colour that the fewest tags have.
    fn next_color(&self) -> &'static str {
        COLORS.iter().min_by_key(|c| self.tags.iter().filter(|t| t.color == **c).count()).unwrap()
    }

    /// Files from before there was a list of tags, or changed by hand.
    fn list_used_tags(&mut self) {
        let used: Vec<String> = self.items.iter().flat_map(|i| i.tags.clone()).collect();
        for t in used {
            if !self.tags.iter().any(|x| same(&x.name, &t)) {
                self.tags.push(Tag { name: t, color: self.next_color().into() });
            }
        }
    }

    fn tag_at(&self, name: &str) -> Result<usize> {
        self.tags.iter().position(|t| same(&t.name, name)).ok_or_else(|| anyhow!("there is no tag `{name}`"))
    }

    fn add_tag(&mut self, name: &str, color: Option<&str>) -> Result<()> {
        let name = clean_tag(name)?;
        if name.is_empty() {
            bail!("the tag is empty");
        }
        if self.tag_at(&name).is_ok() {
            bail!("there is a tag `{name}` already");
        }
        self.register(&mut [name.clone()])?;
        self.edit_tag(&name, None, color)
    }

    /// Rename a tag everywhere, or change its colour. The name of another tag joins the two.
    fn edit_tag(&mut self, name: &str, new_name: Option<&str>, color: Option<&str>) -> Result<()> {
        let k = self.tag_at(name)?;
        if let Some(c) = color {
            if !COLORS.contains(&c) {
                bail!("`{c}` is not one of the colours: {}", COLORS.join(", "));
            }
            self.tags[k].color = c.into();
        }
        let Some(new) = new_name else { return Ok(()) };
        let new = clean_tag(new)?;
        if new.is_empty() {
            bail!("the tag is empty");
        }
        let old = self.tags[k].name.clone();
        let other = self.tags.iter().position(|t| same(&t.name, &new)).filter(|o| *o != k);
        let new = match other {
            Some(o) => {
                let kept = self.tags[o].name.clone();
                self.tags.remove(k);
                kept
            }
            None => {
                self.tags[k].name = new.clone();
                new
            }
        };
        for i in &mut self.items {
            if let Some(at) = i.tags.iter().position(|t| same(t, &old)) {
                i.tags.remove(at);
                if !i.tags.iter().any(|t| same(t, &new)) {
                    i.tags.insert(at, new.clone());
                }
            }
        }
        Ok(())
    }

    fn delete_tag(&mut self, name: &str) -> Result<()> {
        let k = self.tag_at(name)?;
        let old = self.tags.remove(k).name;
        self.items.iter_mut().for_each(|i| i.tags.retain(|t| !same(t, &old)));
        Ok(())
    }
}

fn add_to(s: &mut Store, f: &Fields, source: &str) -> Result<Change> {
    if s.items.len() >= MAX_ITEMS {
        bail!("the schedule is full ({MAX_ITEMS} items, with the trash)");
    }
    let t = now_ms();
    let mut item = Item {
        id: String::new(),
        kind: f.kind.unwrap_or(Kind::Task),
        title: String::new(),
        notes: String::new(),
        start: None,
        when: None,
        end: None,
        repeat: None,
        until: None,
        since: None,
        skip: Vec::new(),
        status: Status::Todo,
        priority: Priority::None,
        tags: Vec::new(),
        project: String::new(),
        subtasks: Vec::new(),
        comments: Vec::new(),
        created: t,
        updated: t,
        source: source.into(),
        deleted: None,
    };
    s.last_id += 1;
    item.id = format!("p{}", s.last_id);
    item.apply(f, source, &mut s.last_id)?;
    let new_tags = s.register(&mut item.tags)?;
    s.items.push(item.clone());
    Ok(Change { before: None, after: item, new_tags })
}

fn edit_in(s: &mut Store, id: &str, f: &Fields, source: &str) -> Result<Change> {
    s.change(id, |i, last_id| {
        if i.deleted.is_some() {
            bail!("`{}` is in the trash; restore it first", i.id);
        }
        i.apply(f, source, last_id)
    })
}

fn trash_in(s: &mut Store, id: &str, trash: bool) -> Result<Change> {
    s.change(id, |i, _| {
        match (trash, i.deleted) {
            (true, Some(_)) => bail!("`{}` is in the trash already", i.id),
            (false, None) => bail!("`{}` is not in the trash", i.id),
            _ => i.deleted = trash.then(now_ms),
        }
        Ok(())
    })
}

pub fn add(f: &Fields) -> Result<Item> {
    update(|s| add_to(s, f, "user")).map(|c| c.after)
}

pub fn edit(id: &str, f: &Fields) -> Result<Item> {
    update(|s| edit_in(s, id, f, "user")).map(|c| c.after)
}

/// Put it in the trash, or take it out.
pub fn trash(id: &str, trash: bool) -> Result<Item> {
    update(|s| trash_in(s, id, trash)).map(|c| c.after)
}

/// Delete something in the trash for good.
pub fn forget(id: &str) -> Result<()> {
    update(|s| {
        let k = s.at(id)?;
        if s.items[k].deleted.is_none() {
            bail!("`{id}` is not in the trash");
        }
        s.items.remove(k);
        Ok(())
    })
}

pub fn add_tag(name: &str, color: Option<&str>) -> Result<()> {
    update(|s| s.add_tag(name, color))
}

pub fn edit_tag(name: &str, new_name: Option<&str>, color: Option<&str>) -> Result<()> {
    update(|s| s.edit_tag(name, new_name, color))
}

/// Take a tag off everything that has it.
pub fn delete_tag(name: &str) -> Result<()> {
    update(|s| s.delete_tag(name))
}

/// A project was deleted: what belonged to it stays, without a project.
pub fn leave_project(id: &str) -> Result<()> {
    if !read()?.items.iter().any(|i| i.project == id) {
        return Ok(());
    }
    update(|s| {
        s.items.iter_mut().filter(|i| i.project == id).for_each(|i| i.project.clear());
        Ok(())
    })
}

/// Take back what the model changed, newest first. What the user has changed since
/// stays. Returns what couldn't be taken back.
pub fn undo(changes: Vec<Change>) -> Vec<String> {
    if changes.is_empty() {
        return Vec::new();
    }
    update(|s| Ok(undo_in(s, changes))).unwrap_or_else(|e| vec![format!("the schedule's changes can't be undone: {e:#}")])
}

fn undo_in(s: &mut Store, changes: Vec<Change>) -> Vec<String> {
    let mut problems = Vec::new();
    let new_tags: Vec<String> = changes.iter().flat_map(|c| c.new_tags.clone()).collect();
    for c in changes.into_iter().rev() {
        match s.items.iter().position(|i| i.id == c.after.id) {
            Some(k) if s.items[k] == c.after => match c.before {
                Some(before) => s.items[k] = before,
                None => drop(s.items.remove(k)),
            },
            _ => problems.push(format!("\"{}\" in the schedule was changed meanwhile, so it stays as it is", c.after.title)),
        }
    }
    s.tags.retain(|t| !new_tags.contains(&t.name) || s.items.iter().any(|i| i.tags.contains(&t.name)));
    problems.dedup();
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    pub fn fields(v: Value) -> Fields {
        serde_json::from_value(v).unwrap()
    }

    pub fn store(items: &[Value]) -> Store {
        let mut s = Store::default();
        for i in items {
            add_to(&mut s, &fields(i.clone()), "user").unwrap();
        }
        s
    }

    #[test]
    fn dates_are_checked_and_written_one_way() {
        assert_eq!(clean_when(" 2026-1-5 ").unwrap().unwrap(), "2026-01-05");
        assert_eq!(clean_when("2026-01-05 9:30").unwrap().unwrap(), "2026-01-05T09:30");
        assert_eq!(clean_when("2026-01-05T09:30:59").unwrap().unwrap(), "2026-01-05T09:30");
        assert_eq!(clean_when("").unwrap(), None);
        for bad in ["tomorrow", "2026-02-30", "2026-01-05T25:00", "2026-01-05T09:30Z"] {
            assert!(clean_when(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn moving_an_event_keeps_its_length() {
        let mut s = store(&[json!({"kind": "event", "title": "Dentist", "when": "2026-12-28T10:00", "end": "2026-12-28T10:45"})]);
        let moved = |s: &mut Store, f: Value| edit_in(s, "p1", &fields(f), "user").unwrap().after;
        assert_eq!(moved(&mut s, json!({"when": "2027-01-01T15:30"})).end.unwrap(), "2027-01-01T16:15");
        assert_eq!(moved(&mut s, json!({"when": "2027-01-02"})).end, None); // now a whole day
        assert_eq!(moved(&mut s, json!({"end": "2027-01-04"})).end.unwrap(), "2027-01-04");
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        let mut s = store(&[json!({"title": "Tax", "when": "2026-12-30", "priority": "high"})]);
        for bad in [
            json!({"title": "  "}),
            json!({"kind": "event", "title": "no start"}),
            json!({"kind": "event", "title": "x", "when": "2026-12-30T10:00", "end": "2026-12-30T09:00"}),
            json!({"kind": "event", "title": "x", "when": "2026-12-30T10:00", "end": "2026-12-31"}),
            json!({"kind": "event", "title": "x", "when": "2026-12-30", "status": "done"}),
            json!({"title": "x", "when": "2026-12-30", "end": "2026-12-31"}),
            json!({"title": "x", "when": "2026-12-30", "start": "2026-12-31"}),
            json!({"kind": "event", "title": "x", "when": "2026-12-30", "start": "2026-12-29"}),
            json!({"title": "x", "add_subtasks": [" "]}),
            json!({"title": "x", "set_subtasks": [{"id": "s1"}]}),
        ] {
            assert!(add_to(&mut s, &fields(bad.clone()), "user").is_err(), "{bad}");
        }
        assert!(edit_in(&mut s, "p1", &fields(json!({"when": "soon"})), "user").is_err());
        assert_eq!((s.items.len(), s.items[0].when.as_deref()), (1, Some("2026-12-30")));
        // A task made into an event loses what only tasks have.
        let e = edit_in(&mut s, "[p1]", &fields(json!({"kind": "event"})), "user").unwrap().after;
        assert_eq!(e.priority, Priority::None);
    }

    #[test]
    fn subtasks_and_comments_change_one_by_one() {
        let mut s = store(&[json!({"title": "Move", "add_subtasks": ["Pack", "Rent a van"], "comment": "Budi helps"})]);
        assert_eq!(s.items[0].subtasks.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["s2", "s3"]);
        let ticked = fields(json!({"set_subtasks": [{"id": "s2", "done": true}], "add_subtasks": ["Clean"], "delete_subtasks": ["s3"]}));
        edit_in(&mut s, "p1", &ticked, "user").unwrap();
        edit_in(&mut s, "p1", &fields(json!({"comment": "Booked", "set_comments": [{"id": "c4", "text": "Budi can't"}]})), "noesys").unwrap();
        let i = &s.items[0];
        assert_eq!(i.subtasks.iter().map(|x| (x.title.as_str(), x.done)).collect::<Vec<_>>(), [("Pack", true), ("Clean", false)]);
        assert_eq!(i.comments.iter().map(|c| (c.text.as_str(), c.source.as_str())).collect::<Vec<_>>(), [("Budi can't", "user"), ("Booked", "noesys")]);
        // One wrong id, and nothing changes.
        assert!(edit_in(&mut s, "p1", &fields(json!({"title": "x", "delete_subtasks": ["s3"]})), "user").is_err());
        assert_eq!(s.items[0].title, "Move");
        edit_in(&mut s, "p1", &fields(json!({"delete_comments": ["c4"]})), "user").unwrap();
        assert_eq!(s.items[0].comments.len(), 1);
    }

    #[test]
    fn tags_are_shared() {
        let mut s = store(&[json!({"title": "a", "tags": ["Work", "home, office"]}), json!({"title": "b", "tags": ["#work"]})]);
        let tags = |s: &Store| s.tags.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert_eq!((tags(&s), s.items[1].tags[0].as_str()), (vec!["Work".into(), "home office".into()], "Work"));
        assert_ne!(s.tags[0].color, s.tags[1].color);
        trash_in(&mut s, "p2", true).unwrap();
        s.edit_tag("work", Some("Job"), Some("red")).unwrap();
        assert_eq!((s.items[0].tags[0].as_str(), s.items[1].tags[0].as_str(), s.tags[0].color.as_str()), ("Job", "Job", "red"));
        s.edit_tag("Job", Some("job"), None).unwrap(); // only its case
        assert_eq!(s.items[0].tags, ["job", "home office"]);
        s.edit_tag("job", Some("Home Office"), None).unwrap(); // joins the other
        assert_eq!((tags(&s), &s.items[0].tags, &s.items[1].tags), (vec!["home office".into()], &vec!["home office".into()], &vec!["home office".into()]));
        s.delete_tag("HOME office").unwrap();
        assert!(s.tags.is_empty() && s.items.iter().all(|i| i.tags.is_empty()));
        s.add_tag("#Later", None).unwrap();
        assert!(s.add_tag("later", None).is_err() && s.add_tag(" ", None).is_err() && s.edit_tag("later", None, Some("url(x)")).is_err());
    }

    #[test]
    fn a_file_from_before_the_new_fields_is_read() {
        let old = r#"{"access":"read","last_id":7,"items":[{"id":"p7","kind":"task","title":"Old","notes":"n","when":"2026-12-30","end":null,
            "status":"doing","priority":"high","tags":["Work"],"project":"","created":1,"updated":2,"source":"lumen","deleted":null,
            "comments":[{"id":"c1","text":"Booked","created":1,"source":"lumen"},{"id":"c2","text":"Thanks","created":1,"source":"user"}]}]}"#;
        let mut s: Store = serde_json::from_str(old).unwrap();
        assert_eq!((s.items[0].source.as_str(), s.items[0].comments[0].source.as_str(), s.items[0].comments[1].source.as_str()), ("noesys", "noesys", "user"));
        s.list_used_tags();
        assert_eq!((s.access, s.tags[0].name.as_str(), s.items[0].priority, s.items[0].start.clone()), (Access::Read, "Work", Priority::High, None));
        assert_eq!(add_to(&mut s, &fields(json!({"title": "New"})), "user").unwrap().after.id, "p8");
    }

    #[test]
    fn undo_removes_the_tags_that_came_along() {
        let mut s = store(&[json!({"title": "a", "tags": ["old"]})]);
        let changes = vec![add_to(&mut s, &fields(json!({"title": "b", "tags": ["old", "new"]})), "noesys").unwrap()];
        assert_eq!(s.tags.len(), 2);
        assert!(undo_in(&mut s, changes).is_empty());
        assert_eq!(s.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["old"]);
    }

    #[test]
    fn undo_keeps_what_the_user_changed() {
        let mut s = store(&[json!({"title": "a"}), json!({"title": "b"})]);
        let changes = vec![
            edit_in(&mut s, "p1", &fields(json!({"title": "a2"})), "user").unwrap(),
            trash_in(&mut s, "p1", true).unwrap(),
            add_to(&mut s, &fields(json!({"title": "new"})), "noesys").unwrap(),
            edit_in(&mut s, "p2", &fields(json!({"title": "b2"})), "user").unwrap(),
        ];
        s.items[1].title = "mine".into();
        assert_eq!(undo_in(&mut s, changes).len(), 1);
        let left: Vec<_> = s.items.iter().map(|i| (i.title.as_str(), i.deleted.is_some())).collect();
        assert_eq!(left, [("a", false), ("mine", false)]);
        // A number is never given twice.
        assert_eq!(add_to(&mut s, &fields(json!({"title": "c"})), "user").unwrap().after.id, "p4");
    }
}
