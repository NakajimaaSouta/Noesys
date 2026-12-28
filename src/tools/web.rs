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
    static RES: OnceLock<[Regex; 7]> = OnceLock::new();
    let [drop, br, tag, blank, spaces, cell, pre] = RES.get_or_init(|| {
        [
            // Each element up to its own end tag; `<header>` is not `<head>`.
            Regex::new(&["script", "style", "noscript", "svg", "head"].map(|t| format!(r"<{t}(?:\s[^>]*)?>.*?</{t}\s*>")).join("|").replacen('<', "(?is)<!--.*?-->|<", 1)).unwrap(),
            Regex::new(r"(?i)<(br|/p|/div|/h[1-6]|/li|/tr|/pre|/section|/article)[^>]*>").unwrap(),
            Regex::new(r"(?s)<[^>]+>").unwrap(),
            Regex::new(r"\n\s*\n\s*\n+").unwrap(),
            Regex::new(r"[ \t]{2,}").unwrap(),
            Regex::new(r"(?i)</t[dh]\s*>").unwrap(),
            Regex::new(r"(?is)<pre(?:\s[^>]*)?>(.*?)</pre\s*>").unwrap(),
        ]
    });
    let s = drop.replace_all(html, "");
    let plain = |s: &str| {
        let s = cell.replace_all(s, "\t");
        let s = br.replace_all(&s, "\n");
        unescape(&tag.replace_all(&s, ""))
    };
    let prose = |s: &str| {
        let s = plain(s);
        blank.replace_all(&spaces.replace_all(&s, " "), "\n\n").into_owned()
    };
    // Code keeps its indentation.
    let (mut out, mut done) = (String::new(), 0);
    for code in pre.captures_iter(&s) {
        let all = code.get(0).map_or(0..0, |m| m.range());
        out.push_str(&prose(&s[done..all.start]));
        out.push('\n');
        out.push_str(&plain(&code[1]));
        out.push('\n');
        done = all.end;
    }
    out.push_str(&prose(&s[done..]));
    out.trim().to_string()
}

#[cfg(test)]
#[test]
fn html_keeps_the_page_and_drops_scripts() {
    let html = "<html><head><title>T</title><style>p{}</style></head><body><header>Top</header><p>One</p>\
                <SCRIPT type=x>if (a < b) '</style>'</SCRIPT ><!-- <p>no</p> --><p>Two &amp; three</p></body></html>";
    assert_eq!(html_to_text(html), "TopOne\nTwo & three");
}

/// More is no text for a model, and an endless download would fill the memory.
const MAX_BODY: usize = 5 * 1024 * 1024;

/// Follow redirects within a site only. The user allowed this address; the next one could
/// be a service on this computer, such as Noesys's own API with every chat.
pub fn same_site() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|a| {
        let site = |u: &reqwest::Url| (u.host_str().map(|h| h.trim_start_matches("www.").to_string()), u.port_or_known_default());
        let Some(from) = a.previous().last().map(site) else { return a.stop() };
        let to = site(a.url());
        if a.previous().len() > 10 {
            a.error("too many redirects")
        } else if from.0 == to.0 && (from.1 == to.1 || (from.1, to.1) == (Some(80), Some(443))) {
            a.follow()
        } else {
            a.stop()
        }
    })
}

/// What a reply says, as text.
async fn readable(body: Vec<u8>, ctype: &str) -> String {
    let size = body.len();
    if body.starts_with(b"%PDF-") {
        return match crate::documents::extract(body).await {
            Ok(doc) => format!("[the text of a PDF{}]\n{}", doc.note.map(|n| format!("; {n}")).unwrap_or_default(), doc.text),
            Err(e) => format!("[a PDF of {size} bytes, not shown: {e}]"),
        };
    }
    match super::fs::decode(&body).filter(|_| !body.starts_with(b"PK\x03\x04")) {
        Some(d) if ctype.contains("html") || d.text.trim_start().starts_with('<') => html_to_text(&d.text),
        Some(d) => d.text,
        None => format!("[not text: a binary file of {size} bytes, not shown. Download it with a command if you need it]"),
    }
}

pub async fn fetch(_ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let url = input["url"].as_str().ok_or_else(|| anyhow!("missing `url`"))?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("only http(s) URLs are supported");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(same_site())
        .user_agent(concat!("noesys/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut resp = client.get(url).send().await?;
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let location = resp.headers().get(reqwest::header::LOCATION).filter(|_| status.is_redirection());
    if let Some(to) = location.and_then(|v| resp.url().join(v.to_str().ok()?).ok()) {
        return Ok(ToolOutput::err(format!("URL: {url}\nStatus: {status}\n\nThis address leads to another site, which was not opened: {to}\nFetch that address if you need it.")));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY {
            break;
        }
    }
    let note = if body.len() > MAX_BODY { "\n[only the first 5 MB were read]" } else { "" };
    let text = readable(body, &ctype).await;
    let out = format!("URL: {url}\nStatus: {status}\nContent-Type: {ctype}\n\n{}{note}", clip(&text, 50_000));
    Ok(if status.is_success() { ToolOutput::ok(out) } else { ToolOutput::err(out) })
}

#[cfg(test)]
pub mod tests {
    use super::super::test_ctx;
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A pretend web server: `answer` gets the path of a request and gives the whole reply.
    /// Returns its port and the paths it was asked for.
    pub async fn serve(answer: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = server.accept().await {
                let (mut got, mut buf) = (Vec::new(), [0; 2048]);
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(n @ 1..) => got.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_string();
                let reply = answer(&path);
                log.lock().unwrap().push(path);
                let _ = s.write_all(&reply).await;
                let _ = s.shutdown().await;
            }
        });
        (port, asked)
    }

    pub fn reply(status: &str, headers: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).into_bytes()
    }

    #[tokio::test]
    async fn files_tables_and_code_stay_readable() {
        let html = b"<table><tr><th>a</th><th>b</th></tr><tr><td>12</td><td>34</td></tr></table><pre>def f():\n    return 1</pre><p>end</p>";
        let out = readable(html.to_vec(), "text/html").await;
        assert!(out.contains("12\t34") && out.contains("def f():\n    return 1"), "{out}");
        let out = readable(crate::documents::tests::pdf_pages(&["BT /F1 12 Tf 10 700 Td (Hello paper) Tj ET"], ""), "application/pdf").await;
        assert!(out.contains("Hello paper"), "{out}");
        for binary in [&b"PK\x03\x04rest"[..], &b"\x7fELF\0\0"[..]] {
            assert!(readable(binary.to_vec(), "application/zip").await.contains("not text"));
        }
    }

    #[tokio::test]
    async fn stays_on_the_site_and_within_a_size() {
        let (ctx, dir) = test_ctx("fetch");
        // On this computer, like Noesys's own API.
        let (other, asked) = serve(|_| reply("200 OK", "", "private chats")).await;
        let (port, _) = serve(move |path| match path {
            "/old" => reply("301 Moved", "location: /new\r\n", ""),
            "/new" => reply("200 OK", "", "the new page"),
            "/big" => reply("200 OK", "content-type: text/plain\r\n", &"words and words\n".repeat(1_000_000)),
            _ => reply("302 Found", &format!("location: http://127.0.0.1:{other}/api/chats\r\n"), ""),
        })
        .await;
        let get = |path: &str| {
            let (ctx, input) = (&ctx, json!({"url": format!("http://127.0.0.1:{port}{path}")}));
            async move { fetch(ctx, &input).await.unwrap().content }
        };
        assert!(get("/old").await.contains("the new page"));
        let out = get("/away").await;
        assert!(out.contains(&format!("http://127.0.0.1:{other}/api/chats")) && !out.contains("private"), "{out}");
        assert!(asked.lock().unwrap().is_empty());
        assert!(get("/big").await.contains("only the first 5 MB"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
