//! Backup and restore of everything that is the user's in ~/.lumen: chats (with
//! their images), generated images, projects, settings and profile, memory,
//! skills, MCP servers, connections, terminal sessions and spending, as one .zip file.
//!
//! API keys and tokens are replaced by a placeholder unless the user asks to
//! include them; restoring such a backup keeps the keys this computer already has.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "lumen-backup.json";
const REDACTED: &str = "__REDACTED__";
/// Refuse backups that would unpack to more than this.
const MAX_UNPACKED: u64 = 8 * 1024 * 1024 * 1024;

/// What a backup holds, relative to ~/.lumen. Files that hold secrets are
/// handled by `redact` / `unredact`.
const FILES: &[&str] = &["config.toml", "webui.toml", "LUMEN.md", "ORION.md", "memory.json", "mcp.json", "skills.json"];
const DIRS: &[&str] = &["webui", "skills", "sessions", "usage"];

fn home() -> PathBuf {
    crate::config::home_dir()
}

fn allowed(rel: &str) -> bool {
    FILES.contains(&rel) || DIRS.iter().any(|d| rel.starts_with(&format!("{d}/")))
}

fn secret_name(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    ["key", "token", "secret", "password", "auth", "cookie"].iter().any(|w| k.contains(w))
}

/// Replace secret strings by the placeholder. Under `env` and `headers` (MCP
/// servers) every value counts as secret.
fn redact(v: &mut Value, all: bool) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                let inner_all = all || k == "env" || k == "headers";
                match x {
                    Value::String(s) if (all || secret_name(k)) && !s.is_empty() => *s = REDACTED.into(),
                    _ => redact(x, inner_all),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| redact(x, all)),
        _ => {}
    }
}

/// Put back the values a redacted backup left out, from this computer's file;
/// placeholders with nothing to put back are dropped.
fn unredact(new: &mut Value, current: Option<&Value>) {
    if let Value::Object(m) = new {
        let keys: Vec<String> = m.keys().cloned().collect();
        for k in keys {
            let cur = current.and_then(|c| c.get(&k));
            let x = m.get_mut(&k).unwrap();
            if x.as_str() == Some(REDACTED) {
                match cur.filter(|c| c.is_string()) {
                    Some(c) => *x = c.clone(),
                    None => {
                        m.remove(&k);
                    }
                }
            } else {
                unredact(x, cur);
            }
        }
    } else if let Value::Array(a) = new {
        for (i, x) in a.iter_mut().enumerate() {
            unredact(x, current.and_then(|c| c.get(i)));
        }
    }
}

fn is_toml(rel: &str) -> bool {
    rel.ends_with(".toml")
}

fn parse(rel: &str, bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)?;
    Ok(if is_toml(rel) { serde_json::to_value(text.parse::<toml::Table>()?)? } else { serde_json::from_str(text)? })
}

fn render(rel: &str, v: &Value) -> Result<Vec<u8>> {
    Ok(if is_toml(rel) {
        let t: toml::Table = serde_json::from_value(v.clone())?;
        toml::to_string_pretty(&t)?.into_bytes()
    } else {
        serde_json::to_vec_pretty(v)?
    })
}

/// Files that can hold keys: the connections, MCP servers and the base config.
fn has_secrets(rel: &str) -> bool {
    matches!(rel, "config.toml" | "webui.toml" | "mcp.json")
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk(&p, base, out);
        } else if ft.is_file() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.ends_with(".tmp") {
                continue;
            }
            if let Ok(rel) = p.strip_prefix(base) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                out.push((rel, p));
            }
        }
    }
}

fn collect() -> Vec<(String, PathBuf)> {
    let base = home();
    let mut out = Vec::new();
    for f in FILES {
        let p = base.join(f);
        if p.is_file() {
            out.push((f.to_string(), p));
        }
    }
    for d in DIRS {
        walk(&base.join(d), &base, &mut out);
    }
    out
}

pub struct Summary {
    pub chats: usize,
    pub images: usize,
    pub files: usize,
    pub bytes: u64,
}

fn count(names: &[String]) -> (usize, usize) {
    let chats = names.iter().filter(|n| n.starts_with("webui/chats/") && n.ends_with(".json")).count();
    let images = names.iter().filter(|n| n.starts_with("webui/images/")).count();
    (chats, images)
}

/// The backup as .zip bytes.
pub fn create(include_secrets: bool) -> Result<(Vec<u8>, Summary)> {
    let files = collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.clone()).collect();
    let (chats, images) = count(&names);
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflate = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    // Images and other compressed formats gain nothing from deflate.
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut bytes = 0u64;
    for (rel, path) in &files {
        let mut data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        if has_secrets(rel) && !include_secrets {
            // Never fall back to the raw file: it would carry the keys along.
            let mut v = parse(rel, &data)
                .map_err(|_| anyhow::anyhow!("{} can't be read, so its keys can't be left out; fix that file first", path.display()))?;
            redact(&mut v, false);
            data = render(rel, &v)?;
        }
        bytes += data.len() as u64;
        let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let opts = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "zip") { stored } else { deflate };
        zip.start_file(rel.as_str(), opts)?;
        zip.write_all(&data)?;
    }
    let manifest = json!({
        "app": "lumen",
        "format": 1,
        "version": env!("CARGO_PKG_VERSION"),
        "created": chrono::Utc::now().to_rfc3339(),
        "secrets": include_secrets,
        "chats": chats,
        "images": images,
        "files": files.len(),
    });
    zip.start_file(MANIFEST, deflate)?;
    zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
    let out = zip.finish()?.into_inner();
    Ok((out, Summary { chats, images, files: files.len(), bytes }))
}

/// Unpack a backup into ~/.lumen. Files in the backup replace those with the
/// same name (the months of the spending ledger are merged); everything else stays. The current data is saved first to
/// ~/.lumen/backups/before-restore-<time>.zip.
pub fn restore(data: &[u8]) -> Result<(Summary, PathBuf)> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).context("this is not a .zip file")?;
    let manifest: Value = {
        let mut f = zip.by_name(MANIFEST).map_err(|_| anyhow::anyhow!("this .zip is not an Lumen backup (no {MANIFEST})"))?;
        let mut s = String::new();
        f.read_to_string(&mut s)?;
        serde_json::from_str(&s)?
    };
    if manifest["app"] != "lumen" {
        bail!("this .zip is not an Lumen backup");
    }
    if manifest["format"].as_u64().unwrap_or(0) > 1 {
        bail!("this backup comes from a newer Lumen; update Lumen first");
    }
    // Check every entry before writing anything.
    let mut entries = Vec::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        if f.is_dir() || f.name() == MANIFEST {
            continue;
        }
        let Some(path) = f.enclosed_name() else { bail!("unsafe path in backup: {}", f.name()) };
        let rel = path.to_string_lossy().replace('\\', "/");
        if !allowed(&rel) || rel.split('/').any(|c| c == ".." || c.is_empty()) {
            bail!("unexpected file in backup: {rel}");
        }
        total += f.size();
        if total > MAX_UNPACKED {
            bail!("the backup is too large to unpack");
        }
        entries.push((i, rel));
    }

    let base = home();
    std::fs::create_dir_all(base.join("backups"))?;
    let safety = base.join("backups").join(format!("before-restore-{}.zip", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let (before, _) = create(true)?;
    std::fs::write(&safety, before)?;

    let mut bytes = 0u64;
    let names: Vec<String> = entries.iter().map(|(_, r)| r.clone()).collect();
    for (i, rel) in &entries {
        let mut f = zip.by_index(*i)?;
        let mut buf = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut buf)?;
        let dest = base.join(rel);
        if rel.starts_with("usage/") && rel.ends_with(".jsonl") {
            crate::spending::restore(&dest, &buf)?;
            bytes += buf.len() as u64;
            continue;
        }
        if has_secrets(rel) {
            if let Ok(mut v) = parse(rel, &buf) {
                let current = std::fs::read(&dest).ok().and_then(|c| parse(rel, &c).ok());
                unredact(&mut v, current.as_ref());
                buf = render(rel, &v)?;
            }
        }
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = dest.with_extension("restore.tmp");
        std::fs::write(&tmp, &buf)?;
        std::fs::rename(&tmp, &dest)?;
        bytes += buf.len() as u64;
    }
    let (chats, images) = count(&names);
    Ok((Summary { chats, images, files: entries.len(), bytes }, safety))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_and_restore_keys() {
        let mut v = json!({"providers": {"openai": {"base_url": "https://x", "api_key": "sk-1", "max_tokens": 5}},
                           "mcpServers": {"gh": {"command": "npx", "env": {"GITHUB_TOKEN": "t", "DEBUG": "1"}}}});
        v["search"] = json!({"provider": "brave", "brave": {"api_key": "BSA-1"}});
        redact(&mut v, false);
        assert_eq!(v["search"], json!({"provider": "brave", "brave": {"api_key": REDACTED}}));
        assert_eq!(v["providers"]["openai"]["api_key"], REDACTED);
        assert_eq!(v["providers"]["openai"]["base_url"], "https://x");
        assert_eq!(v["providers"]["openai"]["max_tokens"], 5);
        assert_eq!(v["mcpServers"]["gh"]["env"]["DEBUG"], REDACTED);
        let current = json!({"providers": {"openai": {"api_key": "sk-here"}}});
        unredact(&mut v, Some(&current));
        assert_eq!(v["providers"]["openai"]["api_key"], "sk-here");
        assert!(v["mcpServers"]["gh"]["env"].get("GITHUB_TOKEN").is_none());
        assert!(allowed("webui/chats/a.json") && allowed("memory.json") && allowed("usage/2026-12.jsonl"));
        assert!(!allowed("target/x") && !allowed("desktop/webview/x"));
    }
}
