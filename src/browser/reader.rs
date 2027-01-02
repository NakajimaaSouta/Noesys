//! Reads a page with `page.js`, which runs in a world of its own inside it.

use super::{call, tab};
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use serde_json::{json, Value};

const SCRIPT: &str = include_str!("page.js");

/// A page as `page.js` sees it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub title: String,
    pub url: String,
    pub lines: Vec<String>,
    /// Everything that can be clicked or filled in: number, kind and name.
    pub controls: Vec<(u32, String, String)>,
    /// The first number that is free.
    pub next: u32,
    /// It was too long to read all of it.
    pub full: bool,
    /// The lines of its main part, and of a dialog that is open.
    pub main: Option<(usize, usize)>,
    pub dialog: Option<(usize, usize)>,
    pub at: Scroll,
}

/// How far the page is scrolled, in its pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Scroll {
    pub top: u32,
    pub view: u32,
    pub height: u32,
}

/// Run a function of `page.js` in the tab.
pub async fn run(tab_id: u32, function: &str, args: Value) -> Result<Value> {
    if tab(tab_id).is_some_and(|t| t.dead) {
        bail!("the page has crashed; load it again");
    }
    let tree = call(tab_id, "Page.getFrameTree", json!({})).await?;
    let frame = &tree["frameTree"]["frame"]["id"];
    let world = call(tab_id, "Page.createIsolatedWorld", json!({"frameId": frame, "worldName": "noesys"})).await?;
    let code = format!("{SCRIPT}\nnoesys.{function}({args})");
    let params = json!({"contextId": world["executionContextId"], "expression": code, "awaitPromise": true, "returnByValue": true});
    let mut done = call(tab_id, "Runtime.evaluate", params).await?;
    if let Some(e) = done.get("exceptionDetails") {
        let said = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("it failed");
        // "Error: there is no element 3" and where in our script that was.
        let first = said.lines().next().unwrap_or(said);
        return Err(anyhow!("{}", first.strip_prefix("Error: ").unwrap_or(first)));
    }
    Ok(done["result"]["value"].take())
}

/// `first`: the first number for what has none yet.
pub async fn read(tab_id: u32, first: u32) -> Result<Reading> {
    let mut page: Reading = serde_json::from_value(run(tab_id, "read", json!({"first": first})).await?)?;
    page.next = page.next.max(first);
    Ok(page)
}

/// The page as a text for the chat, with its address.
pub async fn text(tab_id: u32) -> Result<String> {
    let page: Reading = serde_json::from_value(run(tab_id, "read", json!({"numbered": false})).await?)?;
    let long = |lines: &[String]| lines.iter().map(|l| l.chars().count()).sum::<usize>();
    // Without what is around it, if the main part is most of what there is to read.
    let lines = match page.main {
        Some((a, b)) if long(&page.lines[a..b]) > 400 => &page.lines[a..b],
        _ => &page.lines[..],
    };
    if lines.is_empty() {
        bail!("there is no text on this page");
    }
    let title = if page.title.is_empty() { "Web page" } else { &page.title };
    Ok(format!("# {title}\n{}\n\n{}", page.url, crate::tools::clip(&lines.join("\n"), 200_000)))
}
