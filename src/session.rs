//! Conversation persistence in ~/.lumen/sessions/<id>.json.

use crate::types::{Message, Usage};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

pub fn new_id() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

impl Session {
    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(dir())?;
        let path = dir().join(format!("{}.json", self.id));
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn load(id: &str) -> Result<Session> {
        let path = dir().join(format!("{id}.json"));
        let data = std::fs::read(&path).with_context(|| format!("no session {id}"))?;
        Ok(serde_json::from_slice(&data)?)
    }

    /// All sessions, newest first: (id, cwd, first user line).
    pub fn list() -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir()) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(data) = std::fs::read(&p) {
                    if let Ok(s) = serde_json::from_slice::<Session>(&data) {
                        let title = s.messages.first().map(|m| m.text()).unwrap_or_default();
                        let title: String = title.lines().next().unwrap_or("").chars().take(70).collect();
                        out.push((s.id, s.cwd, title));
                    }
                }
            }
        }
        out.sort_by(|a, b| b.0.cmp(&a.0));
        out
    }

    pub fn latest_for(cwd: &str) -> Option<Session> {
        Self::list().into_iter().find(|(_, c, _)| c == cwd).and_then(|(id, _, _)| Self::load(&id).ok())
    }
}
