//! What the browser remembers: pages that were visited, bookmarks, the icons of sites, and
//! how large each site is shown. Plain files in ~/.noesys/browser, which only this computer
//! has. Cookies, passwords and the cache are WebView2's (see `view`).

use super::{address::site, held};
use crate::config::{home_dir, write_file};
use anyhow::{bail, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Pages that are kept. The ones that were not visited for the longest go first.
const MOST_PAGES: usize = 5000;
/// An address or title that is longer than this is some page's data.
const LONGEST: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visit {
    pub url: String,
    pub title: String,
    /// The last time, in milliseconds.
    pub at: i64,
    pub count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
    pub added: i64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Store {
    dir: PathBuf,
    history: HashMap<String, Visit>,
    bookmarks: Vec<Bookmark>,
    /// In percent, by site.
    zoom: HashMap<String, u32>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// The history has changed and is not in its file yet.
static UNSAVED: AtomicBool = AtomicBool::new(false);

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

impl Store {
    fn load(dir: PathBuf) -> Store {
        let history: Vec<Visit> = read(&dir.join("history.json"));
        Store {
            history: history.into_iter().map(|v| (v.url.clone(), v)).collect(),
            bookmarks: read(&dir.join("bookmarks.json")),
            zoom: read(&dir.join("zoom.json")),
            dir,
        }
    }

    fn save_history(&self) -> Result<()> {
        write_file(&self.dir.join("history.json"), serde_json::to_vec(&self.newest())?)
    }

    fn newest(&self) -> Vec<&Visit> {
        let mut all: Vec<&Visit> = self.history.values().collect();
        all.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.url.cmp(&b.url)));
        all
    }

    fn visit(&mut self, url: &str, title: &str, at: i64) {
        let web = url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://");
        if !web || url.len() > LONGEST {
            return;
        }
        let page = self.history.entry(url.to_string()).or_insert_with(|| Visit { url: url.into(), ..Visit::default() });
        (page.at, page.count) = (at, page.count + 1);
        if !title.is_empty() {
            page.title = title.chars().take(300).collect();
        }
        if self.history.len() > MOST_PAGES + 500 {
            let old: Vec<String> = self.newest()[MOST_PAGES..].iter().map(|v| v.url.clone()).collect();
            old.iter().for_each(|url| drop(self.history.remove(url)));
        }
    }

    /// Pages that fit what was typed, the best first. With nothing typed: where the user goes
    /// most.
    fn find(&self, text: &str, most: usize, now: i64) -> Vec<Visit> {
        let words: Vec<String> = text.to_lowercase().split_whitespace().map(str::to_string).collect();
        let marked = |url: &str| self.bookmarks.iter().any(|b| b.url == url);
        let rank = |url: &str, title: &str, at: i64, count: u32| -> Option<f64> {
            let (short, title) = (plain(url).to_lowercase(), title.to_lowercase());
            if !words.iter().all(|w| short.contains(w.as_str()) || title.contains(w.as_str())) {
                return None;
            }
            let days = ((now - at).max(0) as f64) / 86_400_000.0;
            let mut points = f64::from(count.min(50)) * (1.0 / (1.0 + days / 7.0)).max(0.05);
            if let [word] = words.as_slice() {
                // The start of the address is what people type.
                points += match short.strip_prefix(word.as_str()) {
                    Some(rest) if !rest.trim_end_matches('/').contains('/') => 60.0,
                    Some(_) => 25.0,
                    None => 0.0,
                };
            }
            Some(points + if marked(url) { 20.0 } else { 0.0 })
        };
        let pages = self.history.values().cloned();
        let others = self.bookmarks.iter().filter(|b| !self.history.contains_key(&b.url));
        let others = others.map(|b| Visit { url: b.url.clone(), title: b.title.clone(), at: b.added, count: 0 });
        let mut found: Vec<(f64, Visit)> = pages.chain(others).filter_map(|v| Some((rank(&v.url, &v.title, v.at, v.count)?, v))).collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.url.len().cmp(&b.1.url.len())).then_with(|| a.1.url.cmp(&b.1.url)));
        // http and https, with and without "www." or "/" at the end, are one page to the user.
        let mut seen = std::collections::HashSet::new();
        found.into_iter().map(|(_, v)| v).filter(|v| seen.insert(plain(&v.url).to_string())).take(most).collect()
    }

    fn mark(&mut self, url: &str, title: &str, on: bool, at: i64) {
        let was = self.bookmarks.iter().position(|b| b.url == url);
        match (was, on) {
            (Some(i), true) => self.bookmarks[i].title = title.into(),
            (None, true) => self.bookmarks.push(Bookmark { url: url.into(), title: title.into(), added: at }),
            (Some(i), false) => drop(self.bookmarks.remove(i)),
            (None, false) => {}
        }
    }
}

/// An address as people say it: without "https://www." and the "/" at the end.
pub fn plain(url: &str) -> &str {
    let url = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    url.strip_prefix("www.").unwrap_or(url).trim_end_matches('/')
}

fn with<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    f(held(&STORE).get_or_insert_with(|| Store::load(home_dir().join("browser"))))
}

/// Pages come quickly one after the other: the file is written once they have settled.
fn save_soon() {
    if !UNSAVED.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(2));
            save_now();
        });
    }
}

/// Before the app ends.
pub fn save_now() {
    if UNSAVED.swap(false, Ordering::SeqCst) {
        if let Err(e) = with(|s| s.save_history()) {
            eprintln!("the browser's history could not be saved: {e:#}");
        }
    }
}

/// A backup was restored: what is known here comes from the files again.
pub fn read_again() {
    save_now();
    *held(&STORE) = None;
}

pub fn visit(url: &str, title: &str) {
    with(|s| s.visit(url, title, now()));
    save_soon();
}

/// The title often comes after the page.
pub fn name(url: &str, title: &str) {
    let changed = with(|s| s.history.get_mut(url).filter(|v| v.title != title && !title.is_empty()).map(|v| v.title = title.chars().take(300).collect()));
    if changed.is_some() {
        save_soon();
    }
}

pub fn find(text: &str, most: usize) -> Vec<Visit> {
    with(|s| s.find(text, most, now()))
}

/// The history, the last visit first; only what contains `text`.
pub fn history(text: &str, most: usize) -> Vec<Visit> {
    let text = text.to_lowercase();
    with(|s| s.newest().into_iter().filter(|v| v.url.to_lowercase().contains(&text) || v.title.to_lowercase().contains(&text)).take(most).cloned().collect())
}

/// Forget one page (`url`), or all since a time.
pub fn forget(url: Option<&str>, since: i64) -> Result<()> {
    with(|s| {
        match url {
            Some(url) => drop(s.history.remove(url)),
            None => s.history.retain(|_, v| v.at < since),
        }
        UNSAVED.store(false, Ordering::SeqCst);
        s.save_history()
    })
}

pub fn bookmarks() -> Vec<Bookmark> {
    with(|s| s.bookmarks.clone())
}

pub fn mark(url: &str, title: &str, on: bool) -> Result<Vec<Bookmark>> {
    let title = Some(title.trim()).filter(|t| !t.is_empty()).unwrap_or_else(|| plain(url));
    if on && (url.len() > LONGEST || reqwest::Url::parse(url).is_err()) {
        bail!("this page can't be a bookmark");
    }
    with(|s| {
        s.mark(url, &title.chars().take(300).collect::<String>(), on, now());
        write_file(&s.dir.join("bookmarks.json"), serde_json::to_vec_pretty(&s.bookmarks)?)?;
        Ok(s.bookmarks.clone())
    })
}

/// How large the site is shown, in percent.
pub fn zoom(url: &str) -> u32 {
    let Some(site) = site(url) else { return 100 };
    with(|s| s.zoom.get(&site).copied().unwrap_or(100))
}

pub fn set_zoom(url: &str, percent: u32) {
    let Some(site) = site(url) else { return };
    with(|s| {
        let was = if percent == 100 { s.zoom.remove(&site) } else { s.zoom.insert(site, percent) };
        if was.unwrap_or(100) != percent {
            let _ = write_file(&s.dir.join("zoom.json"), serde_json::to_vec(&s.zoom).unwrap_or_default());
        }
    });
}

/// The file with the icon of a site. The name of one has no characters that a file name can't
/// have, apart from ":".
fn icon_file(url: &str) -> Option<PathBuf> {
    let name = site(url)?.replace(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '_'), "_");
    (name.len() < 200).then(|| home_dir().join("browser").join("icons").join(name + ".png"))
}

pub fn keep_icon(url: &str, png: &[u8]) {
    if let Some(file) = icon_file(url).filter(|f| png.len() < 64 * 1024 && std::fs::read(f).ok().as_deref() != Some(png)) {
        let _ = write_file(&file, png);
    }
}

pub fn as_image(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// The icon of the page's site, as the address of an image.
pub fn icon(url: &str) -> Option<String> {
    icon_file(url).and_then(|f| std::fs::read(f).ok()).map(|png| as_image(&png))
}

/// Forget which sites had an icon; bookmarks keep theirs.
pub fn forget_icons() {
    let keep: Vec<PathBuf> = bookmarks().iter().filter_map(|b| icon_file(&b.url)).collect();
    let icons = std::fs::read_dir(home_dir().join("browser").join("icons"));
    for file in icons.into_iter().flatten().flatten().map(|f| f.path()).filter(|f| !keep.contains(f)) {
        let _ = std::fs::remove_file(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;

    fn store(pages: &[(&str, &str, u32, i64)]) -> Store {
        let mut s = Store::default();
        for (url, title, count, at) in pages {
            s.history.insert(url.to_string(), Visit { url: url.to_string(), title: title.to_string(), at: *at, count: *count });
        }
        s
    }

    fn urls(found: &[Visit]) -> Vec<&str> {
        found.iter().map(|v| v.url.as_str()).collect()
    }

    #[test]
    fn the_start_of_an_address_counts_most() {
        let s = store(&[
            ("https://github.com/", "GitHub", 3, 0),
            ("https://github.com/rust-lang/rust", "rust-lang/rust", 5, 0),
            ("https://news.example/git", "All about git", 40, 0),
            ("https://docs.rs/git2", "git2 - Rust", 1, 0),
        ]);
        assert_eq!(urls(&s.find("git", 9, 0))[0], "https://github.com/");
        assert_eq!(urls(&s.find("github.com/rust", 9, 0)), ["https://github.com/rust-lang/rust"]);
        assert_eq!(s.find("RUST lang", 9, 0).len(), 1, "every word, in the title or the address");
        assert!(s.find("nothing like it", 9, 0).is_empty());
        assert_eq!(s.find("", 2, 0).len(), 2);
    }

    #[test]
    fn what_was_visited_lately_comes_before_what_was_visited_often() {
        let s = store(&[("https://old.example/", "", 20, 0), ("https://new.example/", "", 6, 200 * DAY)]);
        assert_eq!(urls(&s.find("", 9, 200 * DAY)), ["https://new.example/", "https://old.example/"]);
    }

    #[test]
    fn one_page_comes_once() {
        let s = store(&[("http://www.example.com", "", 1, 0), ("https://example.com/", "", 9, 0), ("https://example.com/a", "", 1, 0)]);
        assert_eq!(urls(&s.find("example", 9, 0)), ["https://example.com/", "https://example.com/a"]);
    }

    #[test]
    fn bookmarks_are_found_without_a_visit() {
        let mut s = store(&[("https://example.com/b", "B", 1, 0)]);
        s.mark("https://example.com/a", "My page", true, 0);
        s.mark("https://example.com/a", "My page!", true, 5);
        assert_eq!(s.bookmarks, [Bookmark { url: "https://example.com/a".into(), title: "My page!".into(), added: 0 }]);
        assert_eq!(urls(&s.find("example", 9, 0))[0], "https://example.com/a");
        s.mark("https://example.com/a", "", false, 0);
        assert_eq!(urls(&s.find("example", 9, 0)), ["https://example.com/b"]);
    }

    #[test]
    fn a_visit_is_counted_and_old_ones_go() {
        let mut s = Store::default();
        s.visit("https://example.com/", "", 1);
        s.visit("https://example.com/", "Example", 2);
        s.visit("https://example.com/", "", 3);
        assert_eq!(s.newest(), [&Visit { url: "https://example.com/".into(), title: "Example".into(), at: 3, count: 3 }]);
        for no in ["about:blank", "data:text/html,x", "edge://settings", &format!("https://example.com/{}", "x".repeat(LONGEST))] {
            s.visit(no, "x", 4);
        }
        assert_eq!(s.history.len(), 1);
        for i in 0..MOST_PAGES as i64 + 600 {
            s.visit(&format!("https://example.com/{i}"), "", 10 + i);
        }
        assert!(s.history.len() <= MOST_PAGES + 500 && !s.history.contains_key("https://example.com/"));
    }

    #[test]
    fn it_is_the_same_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("noesys-browser-store-{}", std::process::id()));
        let mut s = Store::load(dir.clone());
        s.visit("https://example.com/", "Example", 1);
        s.save_history().unwrap();
        assert_eq!(Store::load(dir.clone()), s);
        std::fs::write(dir.join("history.json"), "{broken").unwrap();
        assert!(Store::load(dir.clone()).history.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
