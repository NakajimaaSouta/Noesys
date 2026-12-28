//! WebAudit tool: a quick, passive-to-light web application audit.
//!
//! Checks security headers, probes for directory listing and common files,
//! tests for basic SQL injection and XSS reflection, and reports findings.
//!
//! This is a *reconnaissance* tool, not a full scanner — it looks for the
//! obvious misconfigurations and simple injection points. For deep testing,
//! use Bash with sqlmap, nikto, or a browser.

use super::net::html_title;
use super::{ToolCtx, ToolOutput, clip};
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

/// Common files and directories worth checking for.
const COMMON_PATHS: [&str; 25] = [
    "/.env", "/.git/config", "/config.php", "/wp-config.php", "/admin/", "/login",
    "/phpinfo.php", "/server-status", "/server-info", "/.htaccess", "/web.config",
    "/backup.zip", "/db.sql", "/dump.sql", "/robots.txt", "/sitemap.xml",
    "/api/", "/swagger/", "/docs/", "/debug/", "/test/", "/.git/", "/.svn/",
    "/composer.json", "/package.json",
];

/// SQL injection probes: simple payloads that often work on unparameterized queries.
const SQLI_PAYLOADS: [&str; 6] = [
    "'", "\"", "' OR '1'='1", "\" OR \"1\"=\"1", "1' OR '1'='1", "admin'--",
];

/// XSS probes: strings that reflect if the app doesn't escape output. Each needs escaping:
/// a page may repeat `javascript:alert(1)` as plain text.
const XSS_PAYLOADS: [&str; 3] = [
    "<script>alert(1)</script>", "\"><script>alert(1)</script>", "<img src=x onerror=alert(1)>",
];

/// Security headers to look for.
const SECURITY_HEADERS: [(&str, &str); 7] = [
    ("content-security-policy", "CSP"),
    ("x-frame-options", "X-Frame-Options"),
    ("x-content-type-options", "X-Content-Type-Options"),
    ("x-xss-protection", "X-XSS-Protection"),
    ("strict-transport-security", "HSTS"),
    ("referrer-policy", "Referrer-Policy"),
    ("permissions-policy", "Permissions-Policy"),
];

/// Error messages and reflected input show near the start of a page.
const MAX_BODY: usize = 1024 * 1024;

/// The start of a reply's body: a download may have no end.
async fn body(mut resp: reqwest::Response) -> String {
    let mut bytes = Vec::new();
    while bytes.len() < MAX_BODY {
        let Ok(Some(chunk)) = resp.chunk().await else { break };
        bytes.extend_from_slice(&chunk);
    }
    bytes.truncate(MAX_BODY);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `url` with `name=value` in its query. What follows `#` is not sent to a server.
fn with_param(url: &str, name: &str, value: &str) -> String {
    let url = url.split('#').next().unwrap_or(url);
    let (page, query) = url.split_once('?').unwrap_or((url, ""));
    let mut pairs: Vec<&str> = query.split('&').filter(|p| !p.is_empty() && p.split('=').next() != Some(name)).collect();
    let added = format!("{name}={}", urlencode(value));
    pairs.push(&added);
    format!("{page}?{}", pairs.join("&"))
}

/// What a path answers: None unless it succeeds there, rather than after a redirect to
/// another page such as a login. The path itself is taken out of the page.
async fn page_at(client: &reqwest::Client, base: &str, path: &str) -> Option<(u16, String)> {
    let resp = client.get(format!("{base}{path}")).send().await.ok()?;
    let name = path.trim_matches('/');
    if !resp.status().is_success() || resp.url().path().trim_matches('/') != name {
        return None;
    }
    let status = resp.status().as_u16();
    Some((status, body(resp).await.replace(name, "")))
}

/// Some servers, such as those of single-page apps, answer every address with one page.
/// Small differences in it, such as a token, don't make it another page.
fn same_page(a: &str, b: &str) -> bool {
    a == b || (a.trim_start().starts_with('<') && html_title(a) == html_title(b) && a.len().abs_diff(b.len()) <= 64)
}

/// Parse a URL and extract the base (scheme + host + port).
fn base_url(url: &str) -> Result<String> {
    let url = url.trim();
    let (scheme, rest) = if let Some(r) = url.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = url.strip_prefix("http://") {
        ("http", r)
    } else {
        bail!("only http(s) URLs are supported");
    };
    // Find the end of the authority (host:port).
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Ok(format!("{scheme}://{}", &rest[..end]))
}

/// Check security headers on the main page.
/// An error when there is no answer: the other checks would find nothing wrong then.
async fn check_headers(client: &reqwest::Client, url: &str) -> Result<Vec<(String, String)>> {
    let mut missing = Vec::new();
    let resp = client.get(url).send().await.with_context(|| format!("{url} can't be reached, so nothing was checked"))?;
    for (header, name) in SECURITY_HEADERS {
        if resp.headers().get(header).is_none() {
            missing.push((header.to_string(), name.to_string()));
        }
    }
    Ok(missing)
}

/// Probe for directory listing or common files. Returns paths that returned 200.
async fn probe_paths(client: &reqwest::Client, base: &str) -> Vec<(String, u16)> {
    // What this server says to an address that can't exist.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let nothing = page_at(client, base, &format!("/no-such-page-{nanos:x}")).await;
    let mut found = Vec::new();
    for path in COMMON_PATHS {
        let Some((status, page)) = page_at(client, base, path).await else { continue };
        // Its name is out of `page`, so it has to go from the other one as well.
        if !nothing.as_ref().is_some_and(|(_, n)| same_page(&n.replace(path.trim_matches('/'), ""), &page)) {
            found.push((path.to_string(), status));
        }
    }
    found
}

/// Test for SQL injection by looking for error messages in the response.
async fn test_sqli(client: &reqwest::Client, url: &str) -> Vec<String> {
    static ERR_RE: OnceLock<Regex> = OnceLock::new();
    // Messages of databases, not their names: "dropdown" has "pdo" in it.
    let err_re = ERR_RE.get_or_init(|| Regex::new(r"(?i)(error in your sql syntax|sqlstate\[|\bora-\d{5}|unclosed quotation mark|quoted string not properly terminated|unterminated quoted string|syntax error at or near|sqlite3?\.OperationalError|sqlite_error|unrecognized token:|mysqli?_\w+\(\):? (?:expects|supplied|argument))").unwrap());
    let mut found = Vec::new();
    // Try a simple parameter injection on the query string.
    for payload in SQLI_PAYLOADS {
        if let Ok(resp) = client.get(with_param(url, "id", payload)).send().await {
            if err_re.is_match(&body(resp).await) {
                found.push(format!("SQL error with payload: {payload}"));
                break; // one is enough
            }
        }
    }
    found
}

/// Test for reflected XSS by checking if the payload appears unescaped.
async fn test_xss(client: &reqwest::Client, url: &str) -> Vec<String> {
    let mut found = Vec::new();
    for payload in XSS_PAYLOADS {
        if let Ok(resp) = client.get(with_param(url, "q", payload)).send().await {
            // A browser runs no script out of JSON or plain text.
            let kind = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
            let page = kind.is_none_or(|k| k.contains("html") || k.contains("xml"));
            // Look for the payload appearing literally (not escaped).
            if page && body(resp).await.contains(payload) {
                found.push(format!("XSS reflected: {payload}"));
                break;
            }
        }
    }
    found
}

/// URL-encode a string for query parameters.
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[test]
fn parses_base_url() {
    assert_eq!(base_url("http://example.com/path").unwrap(), "http://example.com");
    assert_eq!(base_url("https://example.com:8080/x").unwrap(), "https://example.com:8080");
    assert!(base_url("ftp://example.com").is_err());
    assert!(base_url("example.com").is_err());
}

#[cfg(test)]
#[test]
fn urlencodes() {
    assert_eq!(urlencode("hello world"), "hello%20world");
    assert_eq!(urlencode("<script>"), "%3Cscript%3E");
    assert_eq!(urlencode("a=b&c"), "a%3Db%26c");
}

pub async fn audit(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let url = input["url"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("missing `url`"))?;
    let base = base_url(url)?;
    let timeout = Duration::from_millis(input["timeout_ms"].as_u64().unwrap_or(5000).clamp(1000, 30_000));
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(concat!("noesys/", env!("CARGO_PKG_VERSION")))
        .danger_accept_invalid_certs(true) // auditing self-signed servers is common
        .redirect(super::web::same_site()) // the user named one site
        .build()?;

    let mut findings = Vec::new();
    let mut out = format!("Auditing {url}\n\n");

    // 1. Security headers.
    let missing = check_headers(&client, url).await?;
    if !missing.is_empty() {
        out.push_str("Missing security headers:\n");
        for (h, name) in &missing {
            out.push_str(&format!("  - {name} ({h})\n"));
        }
        out.push('\n');
        findings.push(format!("{} missing security headers", missing.len()));
    }

    // 2. Common paths and files.
    let paths = probe_paths(&client, &base).await;
    if !paths.is_empty() {
        out.push_str("Found accessible paths:\n");
        for (path, status) in &paths {
            out.push_str(&format!("  {path}  →  {status}\n"));
        }
        out.push('\n');
        findings.push(format!("{} accessible paths", paths.len()));
    }

    // 3. SQL injection (only on the base URL's query string).
    let sqli = test_sqli(&client, url).await;
    if !sqli.is_empty() {
        out.push_str("SQL injection indicators:\n");
        for msg in sqli {
            out.push_str(&format!("  - {msg}\n"));
        }
        out.push('\n');
        findings.push("SQL injection indicators".into());
    }

    // 4. Reflected XSS.
    let xss = test_xss(&client, url).await;
    if !xss.is_empty() {
        out.push_str("Reflected XSS indicators:\n");
        for msg in xss {
            out.push_str(&format!("  - {msg}\n"));
        }
        out.push('\n');
        findings.push("Reflected XSS".into());
    }

    if findings.is_empty() {
        out.push_str("No obvious issues found in this quick audit.\n");
        out.push_str("Use Bash with tools like sqlmap, nikto, or a browser for deeper testing.\n");
    } else {
        out.push_str(&format!("Findings: {}\n", findings.join(", ")));
        out.push_str("\nThis is a quick audit; use dedicated tools (sqlmap, nikto, Burp) for thorough testing.\n");
    }

    let _ = ctx;
    Ok(ToolOutput::ok(clip(&out, 20_000)))
}

#[cfg(test)]
#[tokio::test]
async fn a_server_that_answers_everything_has_no_files() {
    use super::web::tests::{reply, serve};
    use serde_json::json;
    let (ctx, dir) = super::test_ctx("audit-spa");
    let (port, asked) = serve(|path| match path {
        "/.env" => reply("200 OK", "content-type: text/plain\r\n", "SECRET=1"),
        "/admin/" => reply("302 Found", "location: /signin\r\n", ""),
        // An API that repeats what it was asked.
        p if p.contains("q=%3C") => reply("200 OK", "content-type: application/json\r\n", "{\"q\":\"<script>alert(1)</script>\"}"),
        p => reply("200 OK", "content-type: text/html\r\n", &format!("<title>App with docs</title><p>You asked for {}</p>", p.split('?').next().unwrap_or(""))),
    })
    .await;
    let out = audit(&ctx, &json!({"url": format!("http://127.0.0.1:{port}/s?a=1&q=old#top")})).await.unwrap().content;
    assert!(out.contains("/.env") && out.contains("1 accessible paths") && !out.contains("XSS reflected"), "{out}");
    let asked = asked.lock().unwrap();
    assert!(asked.iter().any(|p| p == "/s?a=1&q=old&id=%27") && asked.iter().any(|p| p.starts_with("/s?a=1&q=%3C")), "{asked:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
#[tokio::test]
async fn draws_no_wrong_conclusions() {
    use super::web::tests::{reply, serve};
    use serde_json::json;
    let (ctx, dir) = super::test_ctx("audit");
    let run = |url: String| {
        let (ctx, input) = (&ctx, json!({"url": url, "timeout_ms": 5000}));
        async move { audit(ctx, &input).await.map(|o| o.content) }
    };
    // A site that is down is not a clean one.
    assert!(run("http://127.0.0.1:1/".into()).await.is_err());

    let (other, elsewhere) = serve(|_| reply("200 OK", "", "login")).await;
    let (port, asked) = serve(move |path| match path.split_once('?') {
        // An ordinary page, which repeats the query as text.
        Some(("/", q)) => reply("200 OK", "", &format!("<div class=dropdown>We use MySQL. Fedora 40. {}</div>", q.replace("%3A", ":").replace("%28", "(").replace("%29", ")"))),
        _ if path == "/admin/" => reply("302 Found", &format!("location: http://127.0.0.1:{other}/\r\n"), ""),
        _ => reply("404 Not Found", "", ""),
    })
    .await;
    let out = run(format!("http://127.0.0.1:{port}?lang=en")).await.unwrap();
    assert!(!out.contains("SQL injection indicators") && !out.contains("XSS reflected") && !out.contains("accessible"), "{out}");
    assert!(asked.lock().unwrap().iter().any(|p| p == "/.env"), "{asked:?}");
    assert!(elsewhere.lock().unwrap().is_empty());

    for error in ["You have an error in your SQL syntax near '", "Warning: mysql_fetch_array() expects parameter 1 to be resource, boolean given"] {
        let (port, _) = serve(move |path| match path {
            "/.env" => reply("200 OK", "", "SECRET=1"),
            p if p.contains("id=%27") => reply("500 Oops", "", error),
            p if p.contains("q=%3Cscript%3E") => reply("200 OK", "", "No results for <script>alert(1)</script>"),
            "/" => reply("200 OK", "", "home"),
            _ => reply("404 Not Found", "", ""),
        })
        .await;
        let out = run(format!("http://127.0.0.1:{port}/")).await.unwrap();
        assert!(["/.env", "SQL error with payload: '", "XSS reflected: <script>"].iter().all(|p| out.contains(p)), "{out}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
