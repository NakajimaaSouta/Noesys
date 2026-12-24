//! WebFetch tool: GET a URL and return readable text.

use super::{clip, ToolCtx, ToolOutput};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

/// The characters behind HTML's most common codes.
pub fn unescape(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

fn html_to_text(html: &str) -> String {
    static RES: OnceLock<[Regex; 5]> = OnceLock::new();
    let [drop, br, tag, blank, spaces] = RES.get_or_init(|| {
        [
            // Each element up to its own end tag; `<header>` is not `<head>`.
            Regex::new(&["script", "style", "noscript", "svg", "head"].map(|t| format!(r"<{t}(?:\s[^>]*)?>.*?</{t}\s*>")).join("|").replacen('<', "(?is)<!--.*?-->|<", 1)).unwrap(),
            Regex::new(r"(?i)<(br|/p|/div|/h[1-6]|/li|/tr|/pre|/section|/article)[^>]*>").unwrap(),
            Regex::new(r"(?s)<[^>]+>").unwrap(),
            Regex::new(r"\n\s*\n\s*\n+").unwrap(),
            Regex::new(r"[ \t]{2,}").unwrap(),
        ]
    });
    let s = drop.replace_all(html, "");
    let s = br.replace_all(&s, "\n");
    let s = tag.replace_all(&s, "");
    let s = unescape(&s);
    let s = spaces.replace_all(&s, " ");
    blank.replace_all(&s, "\n\n").trim().to_string()
}

#[cfg(test)]
#[test]
fn html_keeps_the_page_and_drops_scripts() {
    let html = "<html><head><title>T</title><style>p{}</style></head><body><header>Top</header><p>One</p>\
                <SCRIPT type=x>if (a < b) '</style>'</SCRIPT ><!-- <p>no</p> --><p>Two &amp; three</p></body></html>";
    assert_eq!(html_to_text(html), "TopOne\nTwo & three");
}

pub async fn fetch(_ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let url = input["url"].as_str().ok_or_else(|| anyhow!("missing `url`"))?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("only http(s) URLs are supported");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("lumen/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let resp = client.get(url).send().await?;
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = resp.text().await?;
    let text = if ctype.contains("html") || body.trim_start().starts_with('<') { html_to_text(&body) } else { body };
    let out = format!("URL: {url}\nStatus: {status}\nContent-Type: {ctype}\n\n{}", clip(&text, 50_000));
    Ok(if status.is_success() { ToolOutput::ok(out) } else { ToolOutput::err(out) })
}
