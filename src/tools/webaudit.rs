//! WebAudit tool: a quick, passive-to-light web application audit.
//!
//! Checks security headers, probes for directory listing and common files,
//! tests for basic SQL injection and XSS reflection, and reports findings.
//!
//! This is a *reconnaissance* tool, not a full scanner — it looks for the
//! obvious misconfigurations and simple injection points. For deep testing,
//! use Bash with sqlmap, nikto, or a browser.

use super::{ToolCtx, ToolOutput, clip};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::{json, Value};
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

/// XSS probes: strings that reflect if the app doesn't escape output.
const XSS_PAYLOADS: [&str; 4] = [
    "<script>alert(1)</script>", "\"><script>alert(1)</script>", "<img src=x onerror=alert(1)>", "javascript:alert(1)",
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
    let end = rest.find('/').unwrap_or(rest.len());
    Ok(format!("{scheme}://{}", &rest[..end]))
}

/// Check security headers on the main page.
async fn check_headers(client: &reqwest::Client, url: &str) -> Vec<(String, String)> {
    let mut missing = Vec::new();
    if let Ok(resp) = client.get(url).send().await {
        for (header, name) in SECURITY_HEADERS {
            if resp.headers().get(header).is_none() {
                missing.push((header.to_string(), name.to_string()));
            }
        }
    }
    missing
}

/// Probe for directory listing or common files. Returns paths that returned 200.
async fn probe_paths(client: &reqwest::Client, base: &str) -> Vec<(String, u16)> {
    let mut found = Vec::new();
    for path in COMMON_PATHS {
        let url = format!("{base}{path}");
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                found.push((path.to_string(), resp.status().as_u16()));
            }
        }
    }
    found
}

/// Test for SQL injection by looking for error messages in the response.
async fn test_sqli(client: &reqwest::Client, url: &str) -> Vec<String> {
    static ERR_RE: OnceLock<Regex> = OnceLock::new();
    let err_re = ERR_RE.get_or_init(|| Regex::new(r"(?i)(sql syntax|mysql|postgres|ora \d|sqlite|pdo|unclosed quotation|quote not balanced|syntax error|valid.*expected)").unwrap());
    let mut found = Vec::new();
    // Try a simple parameter injection on the query string.
    for payload in SQLI_PAYLOADS {
        let test_url = format!("{url}?id={}", urlencode(payload));
        if let Ok(resp) = client.get(&test_url).send().await {
            if let Ok(body) = resp.text().await {
                if err_re.is_match(&body) {
                    found.push(format!("SQL error with payload: {payload}"));
                    break; // one is enough
                }
            }
        }
    }
    found
}

/// Test for reflected XSS by checking if the payload appears unescaped.
async fn test_xss(client: &reqwest::Client, url: &str) -> Vec<String> {
    let mut found = Vec::new();
    for payload in XSS_PAYLOADS {
        let encoded = urlencode(payload);
        let test_url = format!("{url}?q={encoded}");
        if let Ok(resp) = client.get(&test_url).send().await {
            if let Ok(body) = resp.text().await {
                // Look for the payload appearing literally (not escaped).
                if body.contains(payload) {
                    found.push(format!("XSS reflected: {payload}"));
                    break;
                }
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
        .user_agent(concat!("lumen/", env!("CARGO_PKG_VERSION")))
        .danger_accept_invalid_certs(true) // auditing self-signed servers is common
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?;

    let mut findings = Vec::new();
    let mut out = format!("Auditing {url}\n\n");

    // 1. Security headers.
    let missing = check_headers(&client, url).await;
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