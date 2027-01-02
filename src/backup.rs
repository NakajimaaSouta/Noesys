//! Backup and restore of everything that is the user's in ~/.noesys: chats (with
//! their images), generated images, projects, settings and profile, memory, the planner,
//! skills, the browser's bookmarks, MCP servers, connections, terminal sessions and spending, as one .zip file.
//!
//! API keys and tokens are replaced by a placeholder unless the user asks to
//! include them; restoring such a backup keeps the keys this computer already has.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "noesys-backup.json";
/// In backups from when the app was called Lumen.
const OLD_MANIFEST: &str = "lumen-backup.json";
const REDACTED: &str = "__REDACTED__";
/// Refuse backups that would unpack to more than this.
const MAX_UNPACKED: u64 = 8 * 1024 * 1024 * 1024;

/// What a backup holds, relative to ~/.noesys. Files that hold secrets are
/// handled by `redact` / `unredact`.
const FILES: &[&str] = &["config.toml", "webui.toml", "NOESYS.md", "LUMEN.md", "ORION.md", "memory.json", "mcp.json", "skills.json", "browser/bookmarks.json"];
const DIRS: &[&str] = &["webui", "skills", "sessions", "usage", "planner"];

fn home() -> PathBuf {
    crate::config::home_dir()
}

fn allowed(rel: &str) -> bool {
    FILES.contains(&rel) || DIRS.iter().any(|d| rel.starts_with(&format!("{d}/")))
}

fn secret_name(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    // `api_key_env` only names the variable that holds the key.
    !k.ends_with("_env") && ["key", "token", "secret", "password", "auth", "cookie"].iter().any(|w| k.contains(w))
}

/// `--max-tokens 4096` is a number of tokens, not one.
fn is_secret(name: &str, value: &str) -> bool {
    let number = ["max", "tokens", "timeout", "limit"].iter().any(|w| name.to_ascii_lowercase().contains(w)) && value.parse::<f64>().is_ok();
    secret_name(name) && !value.is_empty() && !number
}

/// A string that carries a key inside, with the key replaced: in a URL (password,
/// `?api_key=`), in `--token=x` and, among a program's arguments, `Authorization: x`.
fn hide_inside(s: &str, argument: bool) -> Option<String> {
    let word = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let mut out = s.to_string();
    if let Some((scheme, rest)) = s.split_once("://") {
        let end = rest.find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace()).unwrap_or(rest.len());
        let (host, tail) = rest.split_at(end);
        // A short name alone, as in ssh://git@host, is no secret.
        let host = match host.rsplit_once('@') {
            Some((who, at)) if who.contains(':') || who.len() >= 16 => format!("{REDACTED}@{at}"),
            _ => host.to_string(),
        };
        let mut url = format!("{scheme}://{host}");
        for (i, part) in tail.split_inclusive(['?', '&']).enumerate() {
            let body = part.trim_end_matches(['?', '&']);
            match body.split_once('=') {
                // Only up to the end of the address: in a prompt, the text goes on.
                Some((name, value)) if i > 0 && word(name) && secret_name(name) && !value.is_empty() => {
                    let end = value.find(|c: char| c == '#' || c.is_whitespace()).unwrap_or(value.len());
                    url.push_str(&format!("{name}={REDACTED}{}", &value[end..]));
                }
                _ => url.push_str(body),
            }
            url.push_str(&part[body.len()..]);
        }
        out = url;
    }
    if let Some((name, value)) = s.split_once('=') {
        if word(name) && is_secret(name, value) {
            out = format!("{name}={REDACTED}");
        }
    }
    if let Some((name, value)) = s.split_once(':') {
        if argument && word(name) && secret_name(name) && !value.is_empty() && !value.starts_with("//") {
            out = format!("{name}: {REDACTED}");
        }
    }
    (out != s).then_some(out)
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
                    Value::String(s) => {
                        if let Some(clean) = hide_inside(s, false) {
                            *s = clean;
                        }
                    }
                    _ => redact(x, inner_all),
                }
            }
        }
        Value::Array(a) => {
            // `--api-key`, then the key.
            let mut flag = String::new();
            for x in a.iter_mut() {
                match x {
                    Value::String(s) => {
                        let value_of_flag = !s.starts_with('-') && is_secret(&flag, s);
                        flag = if s.starts_with('-') && !s.contains('=') { s.clone() } else { String::new() };
                        if all || value_of_flag {
                            *s = REDACTED.into();
                        } else if let Some(clean) = hide_inside(s, true) {
                            *s = clean;
                        }
                    }
                    _ => redact(x, all),
                }
            }
        }
        _ => {}
    }
}

/// Put back the values a redacted backup left out, from this computer's file;
/// placeholders with nothing to put back are dropped. In a list, such as a program's
/// arguments, they stay and show where the value belongs.
fn unredact(new: &mut Value, current: Option<&Value>) {
    // This computer's file as a backup would show it, to tell which value is which.
    let shown = current.map(|c| {
        let mut c = c.clone();
        redact(&mut c, false);
        c
    });
    fill(new, current, shown.as_ref());
}

fn fill(new: &mut Value, current: Option<&Value>, shown: Option<&Value>) {
    let put_back = |x: &mut Value, cur: Option<&Value>, shown: Option<&Value>| {
        if x.as_str().is_some_and(|s| !s.contains(REDACTED)) {
            return;
        }
        match cur {
            Some(c) if c.is_string() && shown == Some(x) => *x = c.clone(),
            _ => fill(x, cur, shown),
        }
    };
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
                put_back(x, cur, shown.and_then(|c| c.get(&k)));
            }
        }
    } else if let Value::Array(a) = new {
        for (i, x) in a.iter_mut().enumerate() {
            put_back(x, current.and_then(|c| c.get(i)), shown.and_then(|c| c.get(i)));
        }
    }
}

/// Keys this computer has where the backup, made without keys, has no entry at
/// all: added since, or for a connection it doesn't know.
fn keep_keys(new: &mut Value, current: &Value) {
    let (Value::Object(new), Value::Object(current)) = (new, current) else { return };
    for (k, c) in current {
        match new.get_mut(k) {
            Some(x) => keep_keys(x, c),
            None => {
                let alone = Value::Object([(k.clone(), c.clone())].into_iter().collect());
                let mut hidden = alone.clone();
                redact(&mut hidden, false);
                if hidden != alone {
                    new.insert(k.clone(), c.clone());
                }
            }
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

fn collect(base: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for f in FILES {
        let p = base.join(f);
        if p.is_file() {
            out.push((f.to_string(), p));
        }
    }
    for d in DIRS {
        walk(&base.join(d), base, &mut out);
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
    create_in(&home(), include_secrets)
}

fn create_in(base: &Path, include_secrets: bool) -> Result<(Vec<u8>, Summary)> {
    pack(&collect(base), include_secrets)
}

fn pack(files: &[(String, PathBuf)], include_secrets: bool) -> Result<(Vec<u8>, Summary)> {
    let mut names = Vec::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflate = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    // Images and other compressed formats gain nothing from deflate.
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut bytes = 0u64;
    for (rel, path) in files {
        let mut data = match std::fs::read(path) {
            // Listed a moment ago, and deleted since: a chat, for example.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            read => read.with_context(|| format!("reading {}", path.display()))?,
        };
        names.push(rel.clone());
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
        let mode = std::fs::metadata(path).ok().and_then(|m| crate::checkpoint::mode(&m));
        zip.start_file(rel.as_str(), mode.map_or(opts, |m| opts.unix_permissions(m)))?;
        zip.write_all(&data)?;
    }
    let (chats, images) = count(&names);
    let manifest = json!({
        "app": "noesys",
        "format": 1,
        "version": env!("CARGO_PKG_VERSION"),
        "created": chrono::Utc::now().to_rfc3339(),
        "secrets": include_secrets,
        "chats": chats,
        "images": images,
        "files": names.len(),
    });
    zip.start_file(MANIFEST, deflate)?;
    zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
    let out = zip.finish()?.into_inner();
    Ok((out, Summary { chats, images, files: names.len(), bytes }))
}

/// Let a skill's script be run as a program. Windows goes by its name alone.
fn let_run(file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let _ = file;
    Ok(())
}

/// Unpack a backup into ~/.noesys. Files in the backup replace those with the
/// same name (the months of the spending ledger are merged); everything else stays. The current data is saved first to
/// ~/.noesys/backups/before-restore-<time>.zip.
pub fn restore(data: &[u8]) -> Result<(Summary, PathBuf)> {
    restore_in(&home(), data)
}

fn restore_in(base: &Path, data: &[u8]) -> Result<(Summary, PathBuf)> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).context("this is not a .zip file")?;
    let manifest: Value = {
        let name = if zip.index_for_name(MANIFEST).is_some() { MANIFEST } else { OLD_MANIFEST };
        let mut f = zip.by_name(name).map_err(|_| anyhow::anyhow!("this .zip is not a Noesys backup (no {MANIFEST})"))?;
        let mut s = String::new();
        f.read_to_string(&mut s)?;
        serde_json::from_str(&s)?
    };
    if manifest["app"] != "noesys" && manifest["app"] != "lumen" {
        bail!("this .zip is not a Noesys backup");
    }
    if manifest["format"].as_u64().unwrap_or(0) > 1 {
        bail!("this backup comes from a newer Noesys; update Noesys first");
    }
    // Check every entry before writing anything, its contents too.
    let mut entries = Vec::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        if f.is_dir() || [MANIFEST, OLD_MANIFEST].contains(&f.name()) {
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
        let size = f.size();
        if !std::io::copy(&mut (&mut f).take(size + 1), &mut std::io::sink()).is_ok_and(|n| n == size) {
            bail!("the backup is damaged ({rel}); nothing was changed");
        }
        drop(f);
        entries.push((i, rel));
    }

    std::fs::create_dir_all(base.join("backups"))?;
    let (before, _) = create_in(base, true)?;
    let time = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut safety = base.join("backups").join(format!("before-restore-{time}.zip"));
    // Never over the copy of a restore made in the same second.
    for n in 2.. {
        if !safety.exists() {
            break;
        }
        safety = base.join("backups").join(format!("before-restore-{time}-{n}.zip"));
    }
    std::fs::write(&safety, before)?;

    let keys_left_out = manifest["secrets"] != true;
    let mut bytes = 0u64;
    let names: Vec<String> = entries.iter().map(|(_, r)| r.clone()).collect();
    for (done, (i, rel)) in entries.iter().enumerate() {
        let mut one = || -> Result<u64> {
            let (mut buf, mut packed) = (Vec::new(), zip.by_index(*i)?);
            packed.read_to_end(&mut buf)?;
            let runs = rel.starts_with("skills/") && packed.unix_mode().is_some_and(|m| m & 0o100 != 0);
            drop(packed);
            let dest = base.join(rel);
            if rel.starts_with("usage/") && rel.ends_with(".jsonl") {
                crate::spending::restore(&dest, &buf)?;
                return Ok(buf.len() as u64);
            }
            if has_secrets(rel) && keys_left_out {
                if let Ok(mut v) = parse(rel, &buf) {
                    let packed = v.clone();
                    let current = std::fs::read(&dest).ok().and_then(|c| parse(rel, &c).ok());
                    unredact(&mut v, current.as_ref());
                    if let Some(c) = &current {
                        keep_keys(&mut v, c);
                    }
                    if v != packed {
                        buf = render(rel, &v)?;
                    }
                }
            }
            let size = buf.len() as u64;
            // A file that is there already is left alone: Windows refuses to
            // replace a read-only one, such as those in a skill's .git.
            if std::fs::read(&dest).is_ok_and(|old| old == buf) {
                return Ok(size);
            }
            if let Some(d) = dest.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = dest.with_extension("restore.tmp");
            std::fs::write(&tmp, &buf)?;
            if runs {
                let_run(&tmp)?;
            }
            std::fs::rename(&tmp, &dest).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })?;
            Ok(size)
        };
        bytes += one().with_context(|| {
            format!(
                "the restore stopped at {rel}, with {done} of {} files restored. The data from before is in {}: restore that file to undo",
                entries.len(),
                safety.display()
            )
        })?;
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
        assert!(allowed("webui/chats/a.json") && allowed("memory.json") && allowed("planner/planner.json") && allowed("usage/2026-12.jsonl"));
        assert!(!allowed("target/x") && !allowed("desktop/webview/x"));
    }

    #[test]
    fn a_number_of_tokens_is_no_secret() {
        let mut v = json!(["--max-tokens", "4096", "--max-tokens=4096", "--auth-timeout", "60", "--token", "4096", "--api-tokens", "a,b"]);
        redact(&mut v, false);
        assert_eq!(v, json!(["--max-tokens", "4096", "--max-tokens=4096", "--auth-timeout", "60", "--token", REDACTED, "--api-tokens", REDACTED]));
    }

    #[test]
    fn keys_inside_urls_and_arguments_are_left_out() {
        let here = json!({"mcpServers": {
            "web": {"url": "https://mcp.example.com/mcp/?tavilyApiKey=tvly-1&x=2"},
            "db": {"command": "npx", "args": ["-y", "server-postgres", "postgresql://me:pw-2@localhost/db", "--api-key", "k-3", "--token=t-4", "--header", "Authorization: Bearer b-5"]}},
            "providers": {"mine": {"base_url": "https://x/v1", "api_key_env": "MINE_API_KEY"}}});
        let mut v = here.clone();
        redact(&mut v, false);
        let text = v.to_string();
        for secret in ["tvly-1", "pw-2", "k-3", "t-4", "b-5"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert_eq!(v["mcpServers"]["web"]["url"], "https://mcp.example.com/mcp/?tavilyApiKey=__REDACTED__&x=2");
        assert_eq!(v["providers"]["mine"]["api_key_env"], "MINE_API_KEY");
        let prompt = "Ask https://x.example/?token=t-1 first. Is my key idea a=b?";
        assert_eq!(hide_inside(prompt, false).unwrap(), "Ask https://x.example/?token=__REDACTED__ first. Is my key idea a=b?");
        let elsewhere = v.clone();
        unredact(&mut v, Some(&here));
        assert_eq!(v, here, "the computer that has the keys keeps them");
        let mut v = elsewhere.clone();
        unredact(&mut v, None);
        assert_eq!(v["mcpServers"], elsewhere["mcpServers"], "the addresses survive on a new computer");
    }

    fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("noesys-test-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, text) in files {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), text).unwrap();
        }
        dir
    }

    fn text(dir: &Path, f: &str) -> String {
        std::fs::read_to_string(dir.join(f)).unwrap()
    }

    #[test]
    fn a_chat_that_is_deleted_meanwhile_does_not_stop_the_backup() {
        let here = folder("gone", &[("NOESYS.md", "notes"), ("webui/chats/a.json", "{}"), ("webui/chats/b.json", "{}")]);
        let files = collect(&here);
        std::fs::remove_file(here.join("webui/chats/a.json")).unwrap();
        let (zip, sum) = pack(&files, false).unwrap();
        assert_eq!((sum.chats, sum.files), (1, 2));
        assert_eq!(restore_in(&here, &zip).unwrap().0.files, 2);
        let _ = std::fs::remove_dir_all(here);
    }

    #[test]
    fn a_damaged_backup_changes_nothing() {
        let old = folder("damaged-from", &[("NOESYS.md", "old notes"), ("webui/images/img_1.png", "pixels-pixels")]);
        let mut zip = create_in(&old, false).unwrap().0;
        let at = zip.windows(13).position(|w| w == b"pixels-pixels").unwrap();
        zip[at] = b'X';
        let here = folder("damaged-to", &[("NOESYS.md", "new notes")]);
        let why = restore_in(&here, &zip).err().unwrap().to_string();
        assert!(why.contains("nothing was changed"), "{why}");
        assert_eq!(text(&here, "NOESYS.md"), "new notes");
        let _ = (std::fs::remove_dir_all(old), std::fs::remove_dir_all(here));
    }

    #[test]
    fn a_backup_from_when_the_app_was_called_lumen_can_be_restored() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (f, text) in [("LUMEN.md", "my notes"), ("webui/chats/a.json", "{}"), ("lumen-backup.json", r#"{"app":"lumen","format":1}"#)] {
            zip.start_file(f, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        let zip = zip.finish().unwrap().into_inner();
        let here = folder("lumen", &[("LUMEN.md", "newer notes")]);
        let (sum, _) = restore_in(&here, &zip).unwrap();
        assert_eq!((sum.files, text(&here, "LUMEN.md"), text(&here, "webui/chats/a.json")), (2, "my notes".into(), "{}".into()));
        assert!(!here.join("lumen-backup.json").exists());
        let _ = std::fs::remove_dir_all(here);
    }

    #[cfg(unix)]
    #[test]
    fn the_scripts_of_a_skill_can_be_run_after_a_restore() {
        use std::os::unix::fs::PermissionsExt;
        let (from, to) = (folder("runs", &[("skills/s/run.sh", "x"), ("skills/s/SKILL.md", "y")]), folder("runs-there", &[]));
        std::fs::set_permissions(from.join("skills/s/run.sh"), PermissionsExt::from_mode(0o755)).unwrap();
        restore_in(&to, &create_in(&from, true).unwrap().0).unwrap();
        let runs = |f: &str| std::fs::metadata(to.join(f)).unwrap().permissions().mode() & 0o100 != 0;
        assert!(runs("skills/s/run.sh") && !runs("skills/s/SKILL.md"));
        for dir in [from, to] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_restore_keeps_keys_added_since_and_read_only_files() {
        let here = folder("keys", &[("webui.toml", "[providers.a]\nbase_url = \"https://a\"\n"), ("skills/s/.git/obj", "same")]);
        let zip = create_in(&here, false).unwrap().0;
        std::fs::write(here.join("webui.toml"), "[providers.a]\nbase_url = \"https://a\"\napi_key = \"sk-a\"\n[providers.b]\napi_key = \"sk-b\"\n").unwrap();
        let object = here.join("skills/s/.git/obj");
        let mut p = std::fs::metadata(&object).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&object, p.clone()).unwrap();
        let (_, first) = restore_in(&here, &zip).unwrap();
        let toml = text(&here, "webui.toml");
        assert!(toml.contains("sk-a") && toml.contains("sk-b"), "{toml}");
        // With keys in it, a backup comes back as it was, comments and all.
        std::fs::write(here.join("config.toml"), "# my note\nmodel = \"x\"\n").unwrap();
        let full = create_in(&here, true).unwrap().0;
        std::fs::write(here.join("config.toml"), "model = \"y\"\n").unwrap();
        let (_, second) = restore_in(&here, &full).unwrap();
        assert!(text(&here, "config.toml").starts_with("# my note"));
        assert!(first != second && first.exists());
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&object, p).unwrap();
        let _ = std::fs::remove_dir_all(here);
    }
}
