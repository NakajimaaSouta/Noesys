//! File tools: Read, Write, Edit, Glob, Grep, LS.

use super::{clip, ToolCtx, ToolOutput};
use anyhow::{anyhow, bail, Context, Result};
use globset::{Glob, GlobMatcher};
use regex::RegexBuilder;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_LINE: usize = 2000;
const DEFAULT_LIMIT: usize = 2000;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key].as_str().ok_or_else(|| anyhow!("missing string argument `{key}`"))
}

fn read_text(path: &Path) -> Result<String> {
    let meta = std::fs::metadata(path).with_context(|| format!("{} does not exist", path.display()))?;
    if meta.is_dir() {
        bail!("{} is a directory; use LS", path.display());
    }
    if meta.len() > MAX_FILE_BYTES {
        bail!("{} is {} bytes; too large to read whole - use Grep or offset/limit", path.display(), meta.len());
    }
    let bytes = std::fs::read(path)?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        bail!("{} looks like a binary file", path.display());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn read(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    if is_image(&path) {
        return read_image(&path);
    }
    let text = read_text(&path)?;
    ctx.mark_read(&path);
    numbered(&path, &text, input)
}

/// By its content. An image has zero bytes near its start; a text that happens
/// to begin like one doesn't.
fn is_image(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(8192).read_to_end(&mut head));
    read.is_ok() && head.contains(&0) && crate::images::sniff(&head).is_some()
}

/// It doesn't count as read: Edit and Write would replace the image with text.
fn read_image(path: &Path) -> Result<ToolOutput> {
    let size = std::fs::metadata(path)?.len();
    if size > crate::images::MAX_IMAGE_BYTES as u64 {
        bail!("{}: the image is {:.1} MB; the limit is 5 MB", path.display(), size as f64 / 1_048_576.0);
    }
    let (image, about) = crate::images::for_model(&std::fs::read(path)?).with_context(|| path.display().to_string())?;
    let mut out = ToolOutput::ok(format!("[image {}: {about}]", path.display()));
    out.images.push(image);
    Ok(out)
}

/// The text of a PDF or Word file. It doesn't count as read: Edit and Write
/// would replace the document with plain text.
pub async fn read_document(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    if std::fs::metadata(&path)?.len() > crate::documents::MAX_BYTES as u64 {
        bail!("{}: {}", path.display(), crate::documents::too_large());
    }
    let doc = crate::documents::extract(std::fs::read(&path)?).await.map_err(|e| anyhow!("{}: {e}", path.display()))?;
    // A paragraph is one line here, and long lines would be cut.
    let text: Vec<String> = doc.text.lines().flat_map(wrap).collect();
    let mut out = numbered(&path, &text.join("\n"), input)?;
    out.content.push_str(&format!("(This is the text of the document{}. Edit and Write can't change it.)\n", doc.note.map(|n| format!("; {n}")).unwrap_or_default()));
    Ok(out)
}

/// Split a line into pieces of at most MAX_LINE characters, between words.
fn wrap(line: &str) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut chars = 0;
    for word in line.split_inclusive(' ') {
        // A "word" can be longer than a line.
        for part in word.chars().collect::<Vec<_>>().chunks(MAX_LINE) {
            if chars + part.len() > MAX_LINE {
                pieces.push(String::new());
                chars = 0;
            }
            chars += part.len();
            pieces.last_mut().unwrap().extend(part);
        }
    }
    pieces
}

/// The part of `text` that offset and limit ask for, with line numbers.
fn numbered(path: &Path, text: &str, input: &Value) -> Result<ToolOutput> {
    let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = input["limit"].as_u64().map(|l| l.max(1) as usize).unwrap_or(DEFAULT_LIMIT);
    let total = text.lines().count();
    if total == 0 {
        return Ok(ToolOutput::ok("(file is empty)"));
    }
    if offset > total {
        bail!("offset {offset} is past the end: {} has {total} lines", path.display());
    }
    let mut out = String::new();
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        let line = if line.chars().count() > MAX_LINE {
            format!("{}… [line truncated]", line.chars().take(MAX_LINE).collect::<String>())
        } else {
            line.to_string()
        };
        out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
    }
    let shown_end = (offset - 1).saturating_add(limit).min(total);
    if shown_end < total {
        out.push_str(&format!("… ({} more lines; use offset={} to continue)\n", total - shown_end, shown_end + 1));
    }
    Ok(ToolOutput::ok(out))
}

pub fn write(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    let content = str_arg(input, "content")?;
    let existed = path.exists();
    if existed && !ctx.was_read(&path) {
        bail!("{} already exists; Read it before overwriting", path.display());
    }
    ctx.before_change(&path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content)?;
    ctx.mark_read(&path);
    Ok(ToolOutput::ok(format!(
        "{} {} ({} lines)",
        if existed { "Overwrote" } else { "Created" },
        path.display(),
        content.lines().count()
    )))
}

pub fn edit(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    let old = str_arg(input, "old_string")?;
    let new = str_arg(input, "new_string")?;
    let replace_all = input["replace_all"].as_bool().unwrap_or(false);
    if old == new {
        bail!("old_string and new_string are identical");
    }
    if old.is_empty() {
        bail!("old_string is empty; use Write to create a file");
    }
    if !ctx.was_read(&path) {
        bail!("Read {} before editing it", path.display());
    }
    let text = read_text(&path)?;
    if text.contains('\u{FFFD}') && std::str::from_utf8(&std::fs::read(&path)?).is_err() {
        // Writing it back would replace every such character for good.
        bail!("{} is not UTF-8 text, so Edit would damage it; change it with a command that knows its encoding", path.display());
    }
    // Models write "\n"; files on Windows often use "\r\n". The new text gets the
    // file's line ends even when the old text is a single line.
    let crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
    let (old, new) = if text.contains("\r\n") && text.contains(&crlf(old)) {
        (crlf(old), crlf(new))
    } else {
        (old.to_string(), new.to_string())
    };
    if old == new {
        bail!("old_string and new_string only differ in line ends");
    }
    let count = text.matches(&old).count();
    if count == 0 {
        bail!("old_string not found in {}. Re-read the file and match it exactly, including whitespace.", path.display());
    }
    if count > 1 && !replace_all {
        bail!("old_string occurs {count} times in {}; add surrounding context to make it unique or set replace_all", path.display());
    }
    let updated = if replace_all { text.replace(&old, &new) } else { text.replacen(&old, &new, 1) };
    ctx.before_change(&path)?;
    std::fs::write(&path, &updated)?;
    // Show a little context around the first change.
    let at = text.find(&old).unwrap_or(0); // the text before it is unchanged
    let line_no = updated[..at].matches('\n').count() + 1;
    let snippet: Vec<String> = updated
        .lines()
        .enumerate()
        .skip(line_no.saturating_sub(3))
        .take(new.lines().count().max(1) + 5)
        .map(|(i, l)| format!("{:>6}\t{}", i + 1, l))
        .collect();
    Ok(ToolOutput::ok(format!(
        "Edited {} ({} replacement{}). Around line {}:\n{}",
        path.display(),
        if replace_all { count } else { 1 },
        if replace_all && count != 1 { "s" } else { "" },
        line_no,
        snippet.join("\n")
    )))
}

fn walker(root: &Path) -> ignore::Walk {
    // Lumen's own folder holds API keys: skip it when searching a folder above it.
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    let own = crate::config::home_dir();
    let own = canon(&own).filter(|o| !canon(root).is_some_and(|r| r.starts_with(o)));
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(move |e| {
            e.file_name().to_str() != Some(".git")
                && !own.as_ref().is_some_and(|o| o.file_name() == Some(e.file_name()) && canon(e.path()).as_ref() == Some(o))
        })
        .build()
}

fn matcher(pattern: &str) -> Result<GlobMatcher> {
    Ok(Glob::new(pattern).with_context(|| format!("bad glob `{pattern}`"))?.compile_matcher())
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

pub fn glob(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let pattern = str_arg(input, "pattern")?;
    let root = input["path"].as_str().map(|p| ctx.resolve(p)).unwrap_or_else(|| ctx.cwd.clone());
    let m = matcher(pattern)?;
    // A bare "*.rs" should match at any depth, like most users expect.
    let m_any = if !pattern.contains('/') { Some(matcher(&format!("**/{pattern}"))?) } else { None };
    let mut hits: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in walker(&root).flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let r = rel(&root, entry.path());
        if m.is_match(&r) || m_any.as_ref().map(|m| m.is_match(&r)).unwrap_or(false) {
            let mtime = entry.metadata().ok().and_then(|md| md.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
            hits.push((mtime, entry.path().to_path_buf()));
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    if hits.is_empty() {
        return Ok(ToolOutput::ok("No files found"));
    }
    let total = hits.len();
    let mut out: Vec<String> = hits.into_iter().take(200).map(|(_, p)| p.display().to_string()).collect();
    if total > 200 {
        out.push(format!("… {} more (narrow the pattern)", total - 200));
    }
    Ok(ToolOutput::ok(out.join("\n")))
}

pub fn grep(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let pattern = str_arg(input, "pattern")?;
    let re = RegexBuilder::new(pattern)
        .case_insensitive(input["case_insensitive"].as_bool().unwrap_or(false))
        .build()
        .with_context(|| format!("bad regex `{pattern}`"))?;
    let root = input["path"].as_str().map(|p| ctx.resolve(p)).unwrap_or_else(|| ctx.cwd.clone());
    let file_glob = match input["glob"].as_str() {
        Some(g) => Some(matcher(&if g.contains('/') { g.to_string() } else { format!("**/{g}") })?),
        None => None,
    };
    let mode = input["output_mode"].as_str().unwrap_or("files_with_matches");
    let ctx_lines = input["context"].as_u64().unwrap_or(0) as usize;
    let head_limit = input["head_limit"].as_u64().unwrap_or(250).max(1) as usize;

    let files: Vec<PathBuf> = if root.is_file() {
        vec![root.clone()]
    } else {
        walker(&root)
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| file_glob.as_ref().map(|g| g.is_match(rel(&root, e.path()))).unwrap_or(true))
            .map(|e| e.into_path())
            .collect()
    };

    let mut out: Vec<String> = Vec::new();
    let mut truncated = false;
    'files: for path in files {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if bytes.iter().take(8192).any(|&b| b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let display = path.display().to_string();
        match mode {
            "count" => {
                let n = text.lines().filter(|l| re.is_match(l)).count();
                if n > 0 {
                    out.push(format!("{display}:{n}"));
                }
            }
            "content" => {
                let lines: Vec<&str> = text.lines().collect();
                let mut last_printed: Option<usize> = None;
                for (i, l) in lines.iter().enumerate() {
                    if !re.is_match(l) {
                        continue;
                    }
                    let start = i.saturating_sub(ctx_lines);
                    let end = i.saturating_add(ctx_lines).min(lines.len().saturating_sub(1));
                    for (j, text) in lines.iter().enumerate().take(end + 1).skip(start) {
                        if last_printed.map(|p| j <= p).unwrap_or(false) {
                            continue;
                        }
                        let sep = if j == i { ':' } else { '-' };
                        let line: String = text.chars().take(500).collect();
                        out.push(format!("{display}{sep}{}{sep}{line}", j + 1));
                        last_printed = Some(j);
                        if out.len() >= head_limit {
                            truncated = true;
                            break 'files;
                        }
                    }
                }
            }
            _ => {
                if re.is_match(&text) {
                    out.push(display);
                }
            }
        }
        if out.len() >= head_limit {
            truncated = true;
            break;
        }
    }
    if out.is_empty() {
        return Ok(ToolOutput::ok("No matches found"));
    }
    if truncated {
        out.push(format!("… (stopped at head_limit={head_limit})"));
    }
    Ok(ToolOutput::ok(clip(&out.join("\n"), 40_000)))
}

pub fn ls(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let dir = input["path"].as_str().map(|p| ctx.resolve(p)).unwrap_or_else(|| ctx.cwd.clone());
    let mut entries: Vec<String> = std::fs::read_dir(&dir)
        .with_context(|| format!("cannot list {}", dir.display()))?
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    entries.sort();
    if entries.is_empty() {
        return Ok(ToolOutput::ok(format!("{} is empty", dir.display())));
    }
    let total = entries.len();
    entries.truncate(500);
    let mut s = format!("{}:\n{}", dir.display(), entries.join("\n"));
    if total > 500 {
        s.push_str(&format!("\n… {} more", total - 500));
    }
    Ok(ToolOutput::ok(s))
}

#[cfg(test)]
mod tests {
    use super::super::test_ctx;
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_keeps_line_ends_and_encoding() {
        let (ctx, dir) = test_ctx("edit");
        let f = dir.join("a.txt");
        std::fs::write(&f, "one\r\ntwo\r\nthree\r\n").unwrap();
        ctx.mark_read(&f);
        edit(&ctx, &json!({"file_path": "a.txt", "old_string": "two", "new_string": "2a\n2b"})).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\r\n2a\r\n2b\r\nthree\r\n");
        edit(&ctx, &json!({"file_path": "a.txt", "old_string": "2a\n2b", "new_string": "two"})).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\r\ntwo\r\nthree\r\n");

        let latin = b"caf\xe9 one\n";
        std::fs::write(&f, latin).unwrap();
        assert!(edit(&ctx, &json!({"file_path": "a.txt", "old_string": "one", "new_string": "1"})).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), latin);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn images_are_shown_but_not_overwritten() {
        let (ctx, dir) = test_ctx("images");
        let png = crate::images::tests::png(20, 10);
        std::fs::write(dir.join("a.dat"), &png).unwrap();
        let out = read(&ctx, &json!({"file_path": "a.dat"})).unwrap();
        assert!(out.content.ends_with("a.dat: image/png, 20x10, 1 KB]"), "{}", out.content);
        assert_eq!(out.images, [crate::images::for_model(&png).unwrap().0]);
        assert!(write(&ctx, &json!({"file_path": "a.dat", "content": "x"})).is_err());

        std::fs::write(dir.join("a.txt"), "GIF89a is a format").unwrap();
        let text = read(&ctx, &json!({"file_path": "a.txt"})).unwrap();
        assert!(text.content.contains("is a format") && text.images.is_empty());
        std::fs::write(dir.join("a.bin"), b"\0\x01").unwrap();
        assert!(read(&ctx, &json!({"file_path": "a.bin"})).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn documents_are_read_but_not_edited() {
        let (ctx, dir) = test_ctx("documents");
        let long = "word ".repeat(1000);
        std::fs::write(dir.join("a.docx"), crate::documents::tests::docx(&format!("<w:p><w:r><w:t>First</w:t></w:r></w:p><w:p><w:r><w:t>{long}</w:t></w:r></w:p>"), &[])).unwrap();
        std::fs::write(dir.join("notes.doc"), "plain text").unwrap();
        let ctx = std::sync::Arc::new(ctx);
        let sink: crate::agent::Sink = std::sync::Arc::new(|_| {});
        let run = |name: &'static str, input: Value| {
            let (ctx, sink) = (ctx.clone(), sink.clone());
            async move { crate::tools::execute(&ctx, name, &input, &sink).await }
        };
        let all = run("Read", json!({"file_path": "a.docx"})).await;
        assert!(all.content.starts_with("     1\tFirst\n") && all.content.contains("can't change it"), "{}", all.content);
        assert_eq!((all.content.matches("word").count(), all.content.contains("truncated")), (1000, false));
        let part = run("Read", json!({"file_path": "a.docx", "offset": 3, "limit": 1})).await;
        assert!(!part.content.contains("First") && part.content.contains("use offset=4"), "{}", part.content);
        assert!(run("Write", json!({"file_path": "a.docx", "content": "x"})).await.is_error);
        assert!(run("Read", json!({"file_path": "notes.doc"})).await.content.contains("plain text"));
        std::fs::write(dir.join("bad.pdf"), "%PDF-1.4 nothing").unwrap();
        let bad = run("Read", json!({"file_path": "bad.pdf"})).await;
        assert!(bad.is_error && bad.content.contains("damaged"), "{}", bad.content);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn odd_numbers_from_the_model_are_harmless() {
        let (ctx, dir) = test_ctx("numbers");
        std::fs::write(dir.join("a.txt"), "x\ny\n").unwrap();
        let huge = u64::MAX;
        assert!(read(&ctx, &json!({"file_path": "a.txt", "offset": 2, "limit": huge})).unwrap().content.contains("y"));
        assert!(read(&ctx, &json!({"file_path": "a.txt", "limit": 0})).unwrap().content.contains("x"));
        assert!(read(&ctx, &json!({"file_path": "a.txt", "offset": huge})).is_err());
        let g = grep(&ctx, &json!({"pattern": "y", "output_mode": "content", "context": huge, "head_limit": 0})).unwrap();
        assert!(g.content.contains("a.txt"), "{}", g.content);
        let _ = std::fs::remove_dir_all(dir);
    }
}
