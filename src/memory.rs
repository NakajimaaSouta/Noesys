//! Memory, like ChatGPT's and Claude's: short facts about the user (preferences,
//! background, ongoing work) that Noesys keeps across chats. They are added to the
//! system prompt of every chat; the model saves, updates and forgets them with the
//! Memory tool, and the user manages them in Settings → Personalization or with
//! /memory and /remember. Stored in ~/.noesys/memory.json.

use crate::tools::ToolOutput;
use crate::types::ToolSpec;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;

/// All memories together are sent with every message, so they are capped.
pub const MAX_TOTAL_CHARS: usize = 8_000;
pub const MAX_ITEM_CHARS: usize = 500;

/// Serialises read-modify-write of memory.json.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub created: i64,
    pub updated: i64,
    /// "user" (added by hand) or "noesys" (saved by the model).
    #[serde(default = "user_source", deserialize_with = "read_source")]
    pub source: String,
}

/// Files from when the app was called Lumen have "lumen" for the model.
pub fn read_source<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    Ok(if s == "lumen" { "noesys".into() } else { s })
}

fn user_source() -> String {
    "user".into()
}

fn yes() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Store {
    /// Use memories in chats.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Let the model save and change memories by itself.
    #[serde(default = "yes")]
    pub auto: bool,
    #[serde(default)]
    pub items: Vec<Item>,
}

impl Default for Store {
    fn default() -> Self {
        Store { enabled: true, auto: true, items: Vec::new() }
    }
}

fn path() -> PathBuf {
    crate::config::home_dir().join("memory.json")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn load() -> Store {
    read().unwrap_or_default()
}

/// Like `load`, but a damaged file is an error, so it is never overwritten with
/// an empty one.
pub fn read() -> Result<Store> {
    let p = path();
    if !p.exists() {
        return Ok(Store::default());
    }
    serde_json::from_str(&std::fs::read_to_string(&p)?).map_err(|e| anyhow::anyhow!("{} is damaged ({e}); fix it or move it away first", p.display()))
}

fn save(s: &Store) -> Result<()> {
    crate::config::write_file(&path(), serde_json::to_vec_pretty(s)?)
}

impl Store {
    pub fn used_chars(&self) -> usize {
        self.items.iter().map(|i| i.text.chars().count()).sum()
    }
}

fn clean(text: &str) -> Result<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        bail!("the memory is empty");
    }
    if t.chars().count() > MAX_ITEM_CHARS {
        bail!("keep each memory under {MAX_ITEM_CHARS} characters");
    }
    Ok(t)
}

/// Change the store under the lock and save it.
pub fn update<T>(f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = read()?;
    let out = f(&mut s)?;
    save(&s)?;
    Ok(out)
}

pub fn add(text: &str, source: &str) -> Result<Item> {
    let text = clean(text)?;
    update(|s| {
        if let Some(dup) = s.items.iter().find(|i| i.text.eq_ignore_ascii_case(&text)) {
            return Ok(dup.clone());
        }
        if s.used_chars() + text.chars().count() > MAX_TOTAL_CHARS {
            bail!("memory is full ({MAX_TOTAL_CHARS} characters); merge or delete memories first");
        }
        let t = now_ms();
        let item = Item { id: crate::providers::new_id("mem"), text, created: t, updated: t, source: source.into() };
        s.items.push(item.clone());
        Ok(item)
    })
}

pub fn edit(id: &str, text: &str) -> Result<Item> {
    let text = clean(text)?;
    update(|s| {
        let others: usize = s.items.iter().filter(|i| i.id != id).map(|i| i.text.chars().count()).sum();
        if others + text.chars().count() > MAX_TOTAL_CHARS {
            bail!("memory is full ({MAX_TOTAL_CHARS} characters)");
        }
        let item = s.items.iter_mut().find(|i| i.id == id).ok_or_else(|| anyhow::anyhow!("no memory with id `{id}`"))?;
        item.text = text;
        item.updated = now_ms();
        Ok(item.clone())
    })
}

pub fn remove(id: &str) -> Result<Item> {
    update(|s| {
        let pos = s.items.iter().position(|i| i.id == id).ok_or_else(|| anyhow::anyhow!("no memory with id `{id}`"))?;
        Ok(s.items.remove(pos))
    })
}

/// The system-prompt section with the saved memories ("" when off).
/// with_tool: the model has the Memory tool this turn.
pub fn prompt_section(with_tool: bool) -> String {
    let s = load();
    if !s.enabled {
        return String::new();
    }
    let mut out = String::from("\n# Memory\n");
    if s.items.is_empty() {
        out.push_str("You have no memories about the user yet.\n");
    } else {
        out.push_str(
            "Things you know about the user from earlier conversations. Use them when they are relevant; \
             don't recite them unprompted. If the user corrects one, update it.\n",
        );
        for i in &s.items {
            out.push_str(&format!("- [{}] {}\n", i.id, i.text));
        }
    }
    if s.auto && with_tool {
        out.push_str(
            "Use the Memory tool to save a short fact when the user asks you to remember something, or when they \
             share a durable preference, detail about themselves or ongoing project that will clearly help in \
             future chats. Don't save one-off task details, things already in memory, or secrets (passwords, \
             keys, financial or health details) unless the user explicitly asks. When the user asks you to \
             forget something, delete it. Mention briefly when you saved or changed a memory.\n",
        );
    }
    out
}

/// Whether the model gets the Memory tool.
pub fn tool_enabled() -> bool {
    let s = load();
    s.enabled && s.auto
}

pub fn tool_spec() -> ToolSpec {
    ToolSpec {
        name: "Memory".into(),
        description: "Save, update or delete a memory about the user that persists across chats (see the Memory section of the system prompt). One short fact per memory, written in the third person, e.g. \"Prefers answers in Indonesian\".".into(),
        input_schema: json!({"type":"object","properties":{
            "action":{"type":"string","enum":["add","update","delete"]},
            "text":{"type":"string","description":"The memory (add, update)"},
            "id":{"type":"string","description":"The memory's id (update, delete)"}},
            "required":["action"],"additionalProperties":false}),
    }
}

pub fn run_tool(input: &Value) -> Result<ToolOutput> {
    if !tool_enabled() {
        bail!("memory is turned off in the user's settings");
    }
    let text = input["text"].as_str().unwrap_or("");
    let id = input["id"].as_str().unwrap_or("");
    match input["action"].as_str().unwrap_or("") {
        "add" => {
            let i = add(text, "noesys")?;
            Ok(ToolOutput::ok(format!("Saved memory [{}]: {}", i.id, i.text)))
        }
        "update" => {
            let i = edit(id, text)?;
            Ok(ToolOutput::ok(format!("Updated memory [{}]: {}", i.id, i.text)))
        }
        "delete" => {
            let i = remove(id)?;
            Ok(ToolOutput::ok(format!("Deleted memory: {}", i.text)))
        }
        other => bail!("unknown action `{other}` (add, update or delete)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaning() {
        assert_eq!(clean("  likes   Rust \n").unwrap(), "likes Rust");
        assert!(clean("   ").is_err());
        assert!(clean(&"x".repeat(MAX_ITEM_CHARS + 1)).is_err());
    }

    #[test]
    fn who_saved_it_is_known_from_before_the_rename() {
        let items = r#"{"items":[{"id":"1","text":"a","created":1,"updated":1,"source":"lumen"},{"id":"2","text":"b","created":1,"updated":1}]}"#;
        let s: Store = serde_json::from_str(items).unwrap();
        assert_eq!(s.items.iter().map(|i| i.source.as_str()).collect::<Vec<_>>(), ["noesys", "user"]);
    }
}
