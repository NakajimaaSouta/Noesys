//! The built-in browser: tabs beside the chat, in the app's own window (Windows).
//!
//! The user browses in it, and the assistant can too, in tabs of its own. `view` has the
//! tabs (WebView2), the page (webui/browser) draws what is around them, and `tool` is what
//! the assistant gets. They all ask through the door that the window opens; where there is
//! no such window, as on Linux or with `noesys serve`, there is no door and no browser.

pub mod address;
pub mod reader;
pub mod store;
pub mod tool;
#[cfg(windows)]
pub mod view;

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

/// A tab as the page and the assistant see it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Tab {
    pub id: u32,
    /// Empty: the start page, which the page draws itself.
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub back: bool,
    pub forward: bool,
    pub audio: bool,
    pub muted: bool,
    /// In percent.
    pub zoom: u32,
    /// The chat whose assistant works in it.
    pub chat: Option<String>,
    /// It is the user's, who let that assistant use it.
    pub lent: bool,
    /// The assistant is doing something in it right now.
    pub busy: bool,
    /// The program that showed its page has ended.
    pub dead: bool,
    /// The tab it was opened from.
    #[serde(skip)]
    pub opener: Option<u32>,
    /// How many pages it has begun to load.
    #[serde(skip)]
    pub pages: u64,
    /// Why the last page could not be loaded.
    #[serde(skip)]
    pub failed: Option<String>,
    /// The HTTP status of the last page; 0 when there is none.
    #[serde(skip)]
    pub status: i32,
}

/// Something that the page did while the assistant worked in it, and that it can't see.
#[derive(Clone, Debug)]
pub enum Event {
    /// A line for the console: how bad it is, and the text.
    Console(&'static str, String),
    /// A dialog, which was closed at once: what kind, its text, and whether it got a yes.
    Dialog(&'static str, String, bool),
    /// A download, which was not started.
    Download(String),
    /// It wanted a file of the user's.
    File,
    /// An address that the tab may not open, and why.
    Refused(String, String),
}

pub type Answer<T> = oneshot::Sender<Result<T, String>>;

/// What is asked of the window.
pub enum Ask {
    /// The page: a button, a key, or the room there is for a tab.
    Page(Value),
    /// Something for the page to show.
    Tell(Value),
    /// An empty tab for the assistant of `chat`. Of this computer's files, it may only open
    /// those in `root`.
    Open { chat: String, root: PathBuf, answer: Answer<u32> },
    /// The tab that the user has open becomes the assistant's too, or is taken back (`None`).
    Lend { tab: u32, to: Option<String>, answer: Answer<()> },
    /// Open an address in a tab.
    Go { tab: u32, url: String, answer: Answer<()> },
    Back { tab: u32, forward: bool, answer: Answer<()> },
    Reload { tab: u32, answer: Answer<()> },
    /// The assistant begins or ends something in the tab, which draws its page meanwhile even
    /// when nobody looks.
    Busy { tab: u32, on: bool },
    /// Say yes, and this text, to the dialogs of the page until the assistant is done.
    Dialogs { tab: u32, accept: bool, text: Option<String> },
    /// A call of the Chrome DevTools Protocol.
    Call { tab: u32, method: &'static str, params: Value, answer: Answer<Value> },
    /// What happened in the tab since this was asked last.
    Events { tab: u32, answer: Answer<Vec<Event>> },
    /// Keep what the page writes to its console.
    Listen { tab: u32, answer: Answer<()> },
    Close { tab: u32 },
    /// A minute has passed.
    Tick,
}

/// The way to the window.
type Door = Box<dyn Fn(Ask) + Send>;
static DOOR: Mutex<Option<Door>> = Mutex::new(None);
/// All tabs, as the window last had them, and the one in front.
static TABS: Mutex<(Vec<Tab>, Option<u32>)> = Mutex::new((Vec::new(), None));

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn open_door(to: impl Fn(Ask) + Send + 'static) {
    *held(&DOOR) = Some(Box::new(to));
}

/// Is there a window with a browser in it?
pub fn available() -> bool {
    held(&DOOR).is_some()
}

pub fn ask(what: Ask) -> Result<()> {
    match &*held(&DOOR) {
        Some(door) => door(what),
        None => bail!("the built-in browser is only there in the Noesys app on Windows"),
    }
    Ok(())
}

/// Ask for something that has an answer.
async fn asked<T>(what: impl FnOnce(Answer<T>) -> Ask, wait: Duration) -> Result<T> {
    let (tx, rx) = oneshot::channel();
    ask(what(tx))?;
    match tokio::time::timeout(wait, rx).await {
        Ok(Ok(answer)) => answer.map_err(|e| anyhow!(e)),
        Ok(Err(_)) => bail!("the tab was closed"),
        Err(_) => bail!("the page does not answer; it may be busy"),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn show(tabs: Vec<Tab>, front: Option<u32>) {
    *held(&TABS) = (tabs, front);
}

pub fn tab(id: u32) -> Option<Tab> {
    held(&TABS).0.iter().find(|t| t.id == id).cloned()
}

pub fn tabs() -> Vec<Tab> {
    held(&TABS).0.clone()
}

/// The tab that the user has in front.
pub fn front() -> Option<Tab> {
    let tabs = held(&TABS);
    tabs.0.iter().find(|t| Some(t.id) == tabs.1).cloned()
}

/// A call of the Chrome DevTools Protocol.
pub async fn call(tab: u32, method: &'static str, params: Value) -> Result<Value> {
    asked(|answer| Ask::Call { tab, method, params, answer }, Duration::from_secs(20)).await
}

/// How the page looks now, as a JPEG (base64), at most `most` pixels wide and high.
pub async fn picture(tab: u32, most: f64) -> Result<String> {
    let view = reader::run(tab, "view", json!({})).await?;
    let (w, h) = (view["width"].as_f64().unwrap_or(0.0), view["height"].as_f64().unwrap_or(0.0));
    let ratio = view["ratio"].as_f64().unwrap_or(1.0).max(0.1);
    if w < 1.0 || h < 1.0 {
        bail!("the page has no size yet");
    }
    let scale = (most / (w.max(h) * ratio)).min(1.0);
    let clip = json!({"x": view["left"], "y": view["top"], "width": w, "height": h, "scale": scale});
    let shot = call(tab, "Page.captureScreenshot", json!({"format": "jpeg", "quality": 80, "clip": clip})).await?;
    shot["data"].as_str().map(str::to_string).ok_or_else(|| anyhow!("no picture came back"))
}

/// What the user chose in Settings → Browser.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A name from `address::ENGINES`, or an address with %s where the words go.
    pub engine: String,
    /// May the assistant use the browser?
    pub agent: bool,
    /// Its tabs use the user's sign-ins; otherwise they have cookies of their own.
    pub share: bool,
    /// Block more of what follows people from site to site, even if some pages break.
    pub strict: bool,
    /// Offer to save passwords.
    pub passwords: bool,
    /// Open the tabs of the last time again.
    pub restore: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { engine: "google".into(), agent: true, share: false, strict: false, passwords: false, restore: true }
    }
}

pub fn settings() -> Settings {
    serde_json::from_value(crate::config::read_ui_settings()["browser"].take()).unwrap_or_default()
}

/// Does the assistant get the browser?
pub fn for_agents() -> bool {
    available() && settings().agent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_are_missing_have_their_usual_value() {
        let some: Settings = serde_json::from_value(json!({"engine": "bing", "links": "outside"})).unwrap();
        assert_eq!(some, Settings { engine: "bing".into(), ..Settings::default() });
        assert!(some.agent && some.restore && !some.share);
    }

    #[tokio::test]
    async fn without_a_window_there_is_no_browser() {
        assert!(!available() && !for_agents());
        let e = call(1, "Page.reload", json!({})).await.unwrap_err().to_string();
        assert!(e.contains("only there in the Noesys app"), "{e}");
    }
}
