//! Conversation persistence in ~/.noesys/sessions/<id>.json.

use crate::types::{Message, Usage};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    pub model: String,
    pub updated: String,
    pub usage: Usage,
    pub messages: Vec<Message>,
}

fn dir() -> PathBuf {
    crate::config::home_dir().join("sessions")
}

/// With the number of the process: of two that start in the same second, the one
/// that ends last would replace the other's session.
pub fn new_id() -> String {
    format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), std::process::id())
}

/// Windows opens a folder in any spelling and keeps the one it was given.
fn same_folder(a: &str, b: &str) -> bool {
    a == b || cfg!(windows) && a.to_lowercase() == b.to_lowercase()
}

impl Session {
    pub fn save(&self) -> Result<()> {
        crate::config::write_file(&dir().join(format!("{}.json", self.id)), serde_json::to_vec(self)?)
    }

    pub fn load(id: &str) -> Result<Session> {
        let path = dir().join(format!("{id}.json"));
        let data = std::fs::read(&path).with_context(|| format!("no session {id}"))?;
        Ok(serde_json::from_slice(&data)?)
    }

    /// All sessions, the last used first: (id, cwd, first user line).
    pub fn list() -> Vec<(String, String, String)> {
        Self::list_in(&dir())
    }

    fn list_in(dir: &Path) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(data) = std::fs::read(&p) {
                    if let Ok(s) = serde_json::from_slice::<Session>(&data) {
                        let title = s.messages.first().map(|m| m.text()).unwrap_or_default();
                        let title: String = title.lines().next().unwrap_or("").chars().take(70).collect();
                        // Compared as text, the times are wrong when the clocks change.
                        let updated = chrono::DateTime::parse_from_rfc3339(&s.updated).ok();
                        out.push((updated, s.id, s.cwd, title));
                    }
                }
            }
        }
        out.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
        out.into_iter().map(|(_, id, cwd, title)| (id, cwd, title)).collect()
    }

    pub fn latest_for(cwd: &str) -> Option<Session> {
        Self::list().into_iter().find(|(_, c, _)| same_folder(c, cwd)).and_then(|(id, _, _)| Self::load(&id).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_used_session_comes_first() {
        let dir = std::env::temp_dir().join(format!("noesys-test-sessions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (id, updated) in [
            ("20260101-100000", "2026-10-25T02:10:00+01:00"), // resumed last, after the clocks went back
            ("20260301-100000", "2026-10-25T02:50:00+02:00"),
            ("20260201-100000", "not a time"),
        ] {
            let messages = vec![Message::user_text(format!("hi\n{id}"))];
            let s = Session { id: id.into(), cwd: "E:\\Code".into(), model: "a/m".into(), updated: updated.into(), usage: Usage::default(), messages };
            std::fs::write(dir.join(format!("{id}.json")), serde_json::to_vec(&s).unwrap()).unwrap();
        }
        std::fs::write(dir.join("damaged.json"), "{").unwrap();
        let found = Session::list_in(&dir);
        assert_eq!(found.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["20260101-100000", "20260301-100000", "20260201-100000"]);
        assert_eq!((found[0].1.as_str(), found[0].2.as_str()), ("E:\\Code", "hi"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_is_found_in_another_spelling() {
        assert!(same_folder("E:\\Code", "E:\\Code") && !same_folder("E:\\Code", "E:\\Code2"));
        assert_eq!(same_folder("E:\\Code", "e:\\code"), cfg!(windows));
    }
}
