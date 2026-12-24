//! PortScan tool: basic network reconnaissance — find open TCP ports on a host.
//!
//! TCP connect scan (no raw sockets, works everywhere), service banners and a
//! quick HTTP check on web ports. Only touches the network the user names, and
//! the permission gate asks before it runs (it is `Class::Exec`).

use super::{ToolCtx, ToolOutput, clip};
use anyhow::{anyhow, bail, Result};
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

/// Ports scanned when the model names none: the well-known ones worth a look.
const DEFAULT_PORTS: [u16; 21] = [21, 22, 23, 25, 53, 80, 110, 135, 139, 143, 443, 445, 993, 995, 1433, 3306, 3389, 5432, 6379, 8080, 8443];

/// Ports a web server may listen on for the HTTP check.
const HTTP_PORTS: [u16; 4] = [80, 443, 8080, 8443];

/// Parse "22,80,443", "8000-8100" or a mix; also "ssh,http,8080".
fn parse_ports(spec: &str) -> Result<Vec<u16>> {
    const NAMES: [(&str, u16); 10] = [
        ("ssh", 22), ("http", 80), ("https", 443), ("dns", 53), ("smtp", 25),
        ("ftp", 21), ("rdp", 3389), ("mysql", 3306), ("postgres", 5432), ("redis", 6379),
    ];
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            let (a, b): (u16, u16) = (a.trim().parse()?, b.trim().parse()?);
            if a > b {
                bail!("range {}-{} is backwards", a, b);
            }
            if b - a > 1024 {
                bail!("range {}-{} is over 1024 ports; narrow it", a, b);
            }
            out.extend(a..=b);
        } else if let Some(p) = NAMES.iter().find(|(n, _)| *n == part.to_ascii_lowercase()).map(|(_, p)| *p) {
            out.push(p);
        } else {
            out.push(part.parse()?);
        }
    }
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        bail!("no ports in `{spec}`");
    }
    if out.len() > 256 {
        bail!("{} ports is too many at once (max 256); split the scan", out.len());
    }
    Ok(out)
}

/// An open port: its banner (whatever the service sends first), and on web
/// ports an HTTP status and page title.
async fn probe(host: &str, port: u16, timeout: Duration) -> Option<Value> {
    // The connect itself decides whether the port is open.
    let stream = match tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host, port))).await {
        Ok(Ok(s)) => s,
        _ => return None,
    };
    let mut out = json!({"port": port, "open": true});
    // Banner: read whatever the service sends first, waiting at most `timeout`.
    let mut stream = stream;
    let mut buf = [0u8; 256];
    if let Ok(Ok(n)) = tokio::time::timeout(timeout, stream.read(&mut buf)).await {
        let text = String::from_utf8_lossy(&buf[..n]);
        let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').take(160).collect();
        if !text.trim().is_empty() {
            out["banner"] = json!(text.trim());
        }
    }
    // HTTP check on web ports: status and title, a quick read of the service.
    if HTTP_PORTS.contains(&port) {
        let scheme = if port == 443 || port == 8443 { "https" } else { "http" };
        let url = format!("{scheme}://{host}:{port}/");
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(concat!("lumen/", env!("CARGO_PKG_VERSION")))
            .danger_accept_invalid_certs(true) // scanning self-signed servers is the point
            .build();
        if let Ok(client) = client {
            if let Ok(resp) = client.get(&url).send().await {
                out["http_status"] = json!(resp.status().as_u16());
                if let Ok(body) = resp.text().await {
                    if let Some(title) = html_title(&body) {
                        out["http_title"] = json!(title);
                    }
                }
            }
        }
    }
    Some(out)
}

fn html_title(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    // Find the tag first, so a "<title" mention inside text is not mistaken for it.
    let start = lower.find("<title")? + "<title".len();
    let after = &body[start..];
    let open = after.find('>')?;
    let rest = &after[open + 1..];
    let end = rest.to_ascii_lowercase().find("</title>")?;
    let title: String = super::web::unescape(&rest[..end]).chars().take(120).collect();
    Some(title.trim().to_string())
}

#[cfg(test)]
#[test]
fn parses_port_lists() {
    assert_eq!(parse_ports("22, 80,80").unwrap(), vec![22, 80]);
    assert_eq!(parse_ports("80-82").unwrap(), vec![80, 81, 82]);
    assert_eq!(parse_ports("ssh,https").unwrap(), vec![22, 443]);
    assert!(parse_ports("70000").is_err());
    assert!(parse_ports("82-80").is_err());
    assert!(parse_ports("1-2000").is_err());
    assert!(parse_ports(",").is_err());
    // 256 is the cap: 1-256 fits, 1-257 does not.
    assert!(parse_ports("1-256").is_ok());
    assert!(parse_ports("1-257").is_err());
}

#[cfg(test)]
#[test]
fn finds_a_title() {
    assert_eq!(html_title("<html><head><title>Hi &amp; there</title></head>"), Some("Hi & there".into()));
    assert_eq!(html_title("<p>no title</p>"), None);
    assert_eq!(html_title("<TITLE>Caps</TITLE>"), Some("Caps".into()));
}

pub async fn scan(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let target = input["host"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("missing `host`"))?;
    // Refuse anything that looks like a scheme or a bare path, not a host.
    if target.contains("://") || target.contains('/') {
        bail!("`host` is a hostname or IP, not a URL — give just the host");
    }
    let ports: Vec<u16> = match input["ports"].as_str() {
        Some(spec) if !spec.trim().is_empty() => parse_ports(spec)?,
        _ => DEFAULT_PORTS.to_vec(),
    };
    // Resolve first so a bad name fails fast with a clear message. A literal IP
    // needs no lookup; a name gets at most 8 addresses.
    let addrs: Vec<SocketAddr> = match target.parse::<std::net::IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, 0)],
        Err(_) => tokio::task::spawn_blocking({
            let target = target.to_string();
            move || target.to_socket_addrs().map(|a| a.take(8).collect::<Vec<_>>())
        })
        .await
        .map_err(|e| anyhow!(e))?
        .map_err(|e| anyhow!("could not resolve `{target}`: {e}"))?,
    };
    let Some(first) = addrs.first() else {
        bail!("`{target}` has no addresses");
    };
    let timeout = Duration::from_millis(input["timeout_ms"].as_u64().unwrap_or(1500).clamp(200, 10_000));
    let started = Instant::now();
    let mut open = Vec::new();
    // Scan at most 64 ports at a time so a big range does not exhaust file handles.
    for chunk in ports.chunks(64) {
        let futures = chunk.iter().map(|&port| probe(target, port, timeout));
        open.extend(join_all(futures).await.into_iter().flatten());
    }
    let secs = started.elapsed().as_secs_f32();
    let mut out = format!("Host: {target} ({})\nScanned {} port{} in {:.1}s\n", first.ip(), ports.len(), if ports.len() == 1 { "" } else { "s" }, secs);
    if open.is_empty() {
        out.push_str("No open TCP ports found among those.\n");
    } else {
        out.push_str(&format!("Open ports ({}):\n", open.len()));
        for p in &open {
            let port = p["port"].as_u64().unwrap_or(0);
            out.push_str(&format!("  {port}/tcp  open"));
            if let Some(b) = p["banner"].as_str() {
                out.push_str(&format!("  banner: {b}"));
            }
            if let Some(s) = p["http_status"].as_u64() {
                out.push_str(&format!("  HTTP {s}"));
            }
            if let Some(t) = p["http_title"].as_str() {
                out.push_str(&format!("  title: {t}"));
            }
            out.push('\n');
        }
        out.push_str("\nUse Bash (e.g. curl -v, nmap if installed) for deeper probing.\n");
    }
    let _ = ctx; // the tool only reads the network; no workspace state needed
    Ok(ToolOutput::ok(clip(&out, 20_000)))
}