//! File tools: Read, Write, Edit, Glob, Grep, LS.

use super::{clip, locate, ToolCtx, ToolOutput};
use crate::journal;
use anyhow::{anyhow, bail, Context, Result};
use globset::{Glob, GlobMatcher};
use regex::RegexBuilder;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const MAX_LINE: usize = 2000;
const DEFAULT_LIMIT: usize = 2000;
/// What Read returns at most at once, about 25k tokens: 2000 long lines would fill the
/// context. A model with a small one gets less (`ToolCtx::at_once`).
const MAX_SHOWN: usize = 100_000;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key].as_str().ok_or_else(|| anyhow!("missing string argument `{key}`"))
}

/// The byte order of a UTF-16 file, by its mark. Windows PowerShell's `>` writes such files.
/// (`FF FE 00 00` is the mark of UTF-32.)
fn utf16_mark(bytes: &[u8]) -> Option<bool> {
    match bytes {
        [0xFF, 0xFE, 0, 0, ..] => None,
        [0xFF, 0xFE, ..] => Some(false),
        [0xFE, 0xFF, ..] => Some(true),
        _ => None,
    }
}

pub(super) struct Decoded {
    pub text: String,
    /// UTF-16, and whether it is big-endian. UTF-8 otherwise.
    big: Option<bool>,
    /// Writing the text back gives the same bytes.
    exact: bool,
}

impl Decoded {
    fn encode(&self, text: &str) -> Vec<u8> {
        let Some(big) = self.big else { return text.as_bytes().to_vec() };
        let unit = |u: u16| if big { u.to_be_bytes() } else { u.to_le_bytes() };
        std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(unit).collect()
    }
}

/// None for a binary file.
pub(super) fn decode(bytes: &[u8]) -> Option<Decoded> {
    if let Some(big) = utf16_mark(bytes) {
        let rest = &bytes[2..];
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        let exact = rest.len() % 2 == 0 && String::from_utf16(&units).is_ok();
        return Some(Decoded { text: String::from_utf16_lossy(&units), big: Some(big), exact });
    }
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let exact = matches!(text, std::borrow::Cow::Borrowed(_));
    Some(Decoded { text: text.into_owned(), big: None, exact })
}

fn read_text(path: &Path) -> Result<Decoded> {
    let meta = std::fs::metadata(path).with_context(|| format!("{} does not exist", path.display()))?;
    if meta.is_dir() {
        bail!("{} is a directory; use LS", path.display());
    }
    if meta.len() > MAX_FILE_BYTES {
        bail!("{} is {} bytes; too large to edit. Read shows parts of it; change it with a command", path.display(), meta.len());
    }
    let bytes = std::fs::read(path)?;
    decode(&bytes).ok_or_else(|| anyhow!("{} looks like a binary file", path.display()))
}

/// The file to read. When there is none, the error names those that may be meant.
fn existing(ctx: &ToolCtx, input: &Value) -> Result<PathBuf> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    if !path.exists() {
        ctx.mark_seen(&path); // the model knows now, also when another chat deleted it
        bail!("{} does not exist.{}", path.display(), instead(ctx, &path));
    }
    Ok(path)
}

pub fn read(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = existing(ctx, input)?;
    if is_image(&path) {
        ctx.mark_seen(&path);
        return read_image(&path);
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > MAX_FILE_BYTES) {
        ctx.mark_seen(&path);
        return read_part(ctx, &path, input);
    }
    let text = {
        let _still = ctx.still(&path); // not when another chat has written only half of it
        ctx.mark_read(&path); // before reading: a change meanwhile must show later
        read_text(&path).inspect_err(|_| ctx.forget_read(&path))?
    };
    numbered(ctx, &path, &text.text, input)
}

/// A text file the way Read shows it, when all of it fits in `room` characters. It counts as
/// read then.
pub fn whole(ctx: &ToolCtx, path: &Path, room: usize) -> Option<String> {
    if std::fs::metadata(path).ok().filter(|m| m.is_file())?.len() as usize > room || crate::documents::is_document(path) || is_image(path) {
        return None;
    }
    let _still = ctx.still(path);
    let then = (journal::tick(), journal::look(path)); // before reading, as in `read`
    let text = read_text(path).ok()?.text;
    if text.is_empty() || text.lines().count() > DEFAULT_LIMIT || text.lines().any(|l| l.len() > MAX_LINE) {
        return None;
    }
    let shown: String = text.lines().enumerate().map(|(i, l)| format!("{:>6}\t{l}\n", i + 1)).collect();
    if shown.len() > room {
        return None;
    }
    ctx.see(path, true, then);
    Some(shown)
}

/// The files in the chat's folder that a path which leads nowhere may mean: those with the
/// same name elsewhere, then those that are called almost the same.
fn instead(ctx: &ToolCtx, path: &Path) -> String {
    let stem = |p: &Path| p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase().replace(['-', '_'], "");
    let (name, almost) = (path.file_name().unwrap_or_default().to_string_lossy().to_lowercase(), stem(path));
    let (mut same, mut near) = (Vec::new(), Vec::new());
    for e in walker(&ctx.cwd, "").0.flatten().take(20_000).filter(|e| e.file_type().is_some_and(|t| t.is_file())) {
        if e.file_name().to_string_lossy().to_lowercase() == name {
            same.push(shown(ctx, e.path()));
        } else if !almost.is_empty() && stem(e.path()) == almost {
            near.push(shown(ctx, e.path()));
        }
    }
    same.extend(near);
    same.truncate(5);
    if same.is_empty() { String::new() } else { format!(" Did you mean {}?", same.join(" or ")) }
}

/// Some lines of a file that is too large to load. Like a document, it doesn't count as
/// read: after a part of it, Write must not replace all of it.
fn read_part(ctx: &ToolCtx, path: &Path, input: &Value) -> Result<ToolOutput> {
    let mut file = BufReader::new(std::fs::File::open(path)?);
    let head = file.fill_buf()?;
    if utf16_mark(head).is_some() {
        bail!("{} is UTF-16 and over 10 MB; make a UTF-8 copy with a command and read that", path.display());
    }
    if head.contains(&0) {
        bail!("{} looks like a binary file", path.display());
    }
    let (offset, limit) = range(input);
    let (mut out, mut number, mut line) = (String::new(), 0, Vec::new());
    let most = ctx.at_once(MAX_SHOWN);
    while number < offset.saturating_add(limit - 1) && out.len() < most {
        if number + 1 < offset {
            if file.skip_until(b'\n')? == 0 {
                break;
            }
            number += 1;
            continue;
        }
        line.clear();
        // Only as much of a line as can be shown: it may be the whole file.
        if (&mut file).take(MAX_LINE as u64 * 4 + 4).read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            file.skip_until(b'\n')?;
        }
        number += 1;
        let text = String::from_utf8_lossy(&line);
        out.push_str(&format!("{number:>6}\t{}\n", short(text.trim_end_matches(['\r', '\n']))));
    }
    if out.is_empty() {
        bail!("offset {offset} is past the end: {} has {number} lines", path.display());
    }
    if !file.fill_buf()?.is_empty() {
        out.push_str(&format!("… (more lines; use offset={} to continue)\n", number + 1));
    }
    out.push_str("(The file is over 10 MB. Edit and Write can't change it.)\n");
    Ok(ToolOutput::ok(out))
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
    let path = existing(ctx, input)?;
    if std::fs::metadata(&path)?.len() > crate::documents::MAX_BYTES as u64 {
        bail!("{}: {}", path.display(), crate::documents::too_large());
    }
    ctx.mark_seen(&path);
    let doc = crate::documents::extract(std::fs::read(&path)?).await.map_err(|e| anyhow!("{}: {e}", path.display()))?;
    // A paragraph is one line here, and long lines would be cut.
    let text: Vec<String> = doc.text.lines().flat_map(wrap).collect();
    let mut out = numbered(ctx, &path, &text.join("\n"), input)?;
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

/// The start of a very long line.
pub(super) fn short(line: &str) -> String {
    match line.char_indices().nth(MAX_LINE) {
        Some((end, _)) => format!("{}… [line truncated]", &line[..end]),
        None => line.to_string(),
    }
}

/// The first line and the number of lines the model asks for.
fn range(input: &Value) -> (usize, usize) {
    let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = input["limit"].as_u64().map(|l| l.max(1) as usize).unwrap_or(DEFAULT_LIMIT);
    (offset, limit)
}

/// The part of `text` that offset and limit ask for, with line numbers.
fn numbered(ctx: &ToolCtx, path: &Path, text: &str, input: &Value) -> Result<ToolOutput> {
    let (offset, limit) = range(input);
    let most = ctx.at_once(MAX_SHOWN);
    let total = text.lines().count();
    if total == 0 {
        return Ok(ToolOutput::ok("(file is empty)"));
    }
    if offset > total {
        bail!("offset {offset} is past the end: {} has {total} lines", path.display());
    }
    let mut out = String::new();
    let mut shown_end = offset - 1;
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        out.push_str(&format!("{:>6}\t{}\n", i + 1, short(line)));
        shown_end = i + 1;
        if out.len() >= most {
            break;
        }
    }
    if shown_end < total {
        out.push_str(&format!("… ({} more lines; use offset={} to continue)\n", total - shown_end, shown_end + 1));
    }
    Ok(ToolOutput::ok(out))
}

pub fn write(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let path = ctx.resolve(str_arg(input, "file_path")?);
    let content = str_arg(input, "content")?;
    let mut target = ctx.change(&path);
    let existed = path.exists();
    if existed && !ctx.was_read(&path) {
        bail!("{} already exists; Read it before overwriting", path.display());
    }
    if existed && !ctx.is_as_read(&path) {
        bail!("{} has changed since you read it; Read it again before overwriting", path.display());
    }
    // A UTF-16 file stays one.
    let bytes = if existed { read_text(&path)?.encode(content) } else { content.as_bytes().to_vec() };
    target.write(&path, &bytes)?;
    ctx.mark_read(&path);
    target.done();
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
    // Other chats can get to the file while the new text is worked out. When one did, the
    // edit begins again with what is there then.
    for _ in 0..100 {
        let (as_read, file) = {
            let _still = ctx.still(&path);
            // Asked before the file is read: after a change the model hasn't seen, Write must go on refusing.
            (ctx.is_as_read(&path), read_text(&path)?)
        };
        let (updated, out) = edited(&path, &file, old, new, replace_all)?;
        let mut target = ctx.change(&path);
        if !target.holds(&path, &file.encode(&file.text)) {
            continue;
        }
        target.write(&path, &file.encode(&updated))?;
        if as_read {
            ctx.mark_read(&path);
        }
        target.done();
        return Ok(ToolOutput::ok(out));
    }
    bail!("{} was changed again and again meanwhile; try once more", path.display())
}

/// The new text of a file, and what the model is told about it.
fn edited(path: &Path, file: &Decoded, old: &str, new: &str, replace_all: bool) -> Result<(String, String)> {
    if !file.exact {
        // Writing it back would replace every character that wasn't understood, for good.
        bail!("{} is not UTF-8 text, so Edit would damage it; change it with a command that knows its encoding", path.display());
    }
    let text = &file.text;
    // Models write "\n"; files on Windows often use "\r\n". The new text gets the
    // file's line ends even when the old text is a single line.
    let crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
    let there = |old: &str| text.contains(old) || text.contains("\r\n") && text.contains(&crlf(old));
    let listed = locate::unnumbered(old, new).filter(|_| !there(old));
    let (old, new) = listed.as_ref().map_or((old, new), |(o, n)| (o, n));
    let (old, mut new) = if text.contains("\r\n") && text.contains(&crlf(old)) {
        (crlf(old), crlf(new))
    } else {
        (old.to_string(), new.to_string())
    };
    if old == new {
        bail!("old_string and new_string only differ in line ends");
    }
    let mut places: Vec<(usize, usize)> = text.match_indices(&old).map(|(i, m)| (i, i + m.len())).collect();
    let mut note = if listed.is_some() { " (without the line numbers in old_string, which are not part of the file)" } else { "" };
    if places.is_empty() {
        let Some(place) = locate::place(text, &old, &new) else {
            bail!("old_string not found in {}. {}", path.display(), locate::hint(text, &old, &new));
        };
        places.push((place.start, place.end));
        new = place.new;
        note = " (old_string has other white space than the file; new_string was fitted to the file's)";
    }
    let count = places.len();
    let line_at = |i: usize| text[..i].matches('\n').count() + 1;
    if count > 1 && !replace_all {
        let at: Vec<String> = places.iter().take(10).map(|(i, _)| line_at(*i).to_string()).collect();
        let more = if count > 10 { ", …" } else { "" };
        bail!("old_string occurs {count} times in {} (lines {}{more}); add surrounding context to make it unique or set replace_all", path.display(), at.join(", "));
    }
    let (mut updated, mut done) = (String::with_capacity(text.len() + new.len()), 0);
    for (start, end) in &places {
        updated.push_str(&text[done..*start]);
        updated.push_str(&new);
        done = *end;
    }
    updated.push_str(&text[done..]);
    if updated == *text {
        bail!("this edit changes nothing in {}", path.display());
    }
    // Show a little context around the first change.
    let line_no = line_at(places[0].0); // the text before it is unchanged
    let snippet: Vec<String> = updated
        .lines()
        .enumerate()
        .skip(line_no.saturating_sub(3))
        .take(new.lines().count().max(1) + 5)
        .map(|(i, l)| format!("{:>6}\t{}", i + 1, short(l)))
        .collect();
    let out = format!(
        "Edited {} ({count} replacement{}){note}. Around line {}:\n{}",
        path.display(),
        if count != 1 { "s" } else { "" },
        line_no,
        snippet.join("\n")
    );
    Ok((updated, out + &longer_names(text, &places)))
}

/// Replacing every `getUser` also changes `getUserName`, which is easily missed.
fn longer_names(text: &str, places: &[(usize, usize)]) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if places.len() < 2 || !places.iter().all(|(start, end)| text[*start..*end].chars().all(word)) {
        return String::new();
    }
    let mut names = BTreeSet::new();
    for &(start, end) in places {
        let from = text[..start].rfind(|c| !word(c)).map_or(0, |i| i + text[i..].chars().next().map_or(1, char::len_utf8));
        let to = text[end..].find(|c| !word(c)).map_or(text.len(), |i| end + i);
        if (from, to) != (start, end) {
            names.insert(&text[from..to]);
        }
    }
    if names.is_empty() {
        return String::new();
    }
    let some: Vec<&str> = names.iter().take(10).copied().collect();
    format!("\n\n[This also changed longer names that contain it: {}{}. If they were to stay, put them back.]", some.join(", "), if names.len() > 10 { ", …" } else { "" })
}

/// The files below `root`, and the names of the folders that were left out: those of
/// installed packages and of build caches, also where no .gitignore lists them. They have
/// thousands of files that nobody means, unless the pattern `named` says so.
fn walker(root: &Path, named: &str) -> (ignore::Walk, Arc<Mutex<BTreeSet<String>>>) {
    let named: Vec<String> = named.split(['/', '\\']).map(String::from).collect();
    let left_out: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let leaves_out = left_out.clone();
    let heavy = move |e: &ignore::DirEntry| {
        let name = e.file_name().to_string_lossy();
        let heavy = e.depth() > 0
            && e.file_type().is_some_and(|t| t.is_dir())
            && !named.iter().any(|n| *n == name)
            && (crate::checkpoint::SKIP.contains(&&*name) || e.path().join("CACHEDIR.TAG").exists());
        if heavy {
            leaves_out.lock().unwrap().insert(name.into_owned());
        }
        heavy
    };
    // Noesys's own folder holds API keys: skip it when searching a folder above it.
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    let own = crate::config::home_dir();
    let own = canon(&own).filter(|o| !canon(root).is_some_and(|r| r.starts_with(o)));
    // In a repository the rules are Git's, which end at its top folder. A downloaded
    // project has its .gitignore, but no .git: there only the files in it count.
    let repo = root.ancestors().any(|d| d.join(".git").exists());
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(repo)
        .parents(repo)
        .git_global(repo)
        .filter_entry(move |e| {
            e.file_name().to_str() != Some(".git")
                && !own.as_ref().is_some_and(|o| o.file_name() == Some(e.file_name()) && canon(e.path()).as_ref() == Some(o))
                && !heavy(e)
        })
        .build();
    (walk, left_out)
}

/// The files and folders below `root` the way a user names them, folders with a `/` at the
/// end. Where there are very many it isn't all of them: somebody waits for the list.
pub fn listing(root: &Path) -> Vec<String> {
    let begun = Instant::now();
    let there = walker(root, "").0.flatten().filter(|e| e.depth() > 0).take(50_000).take_while(|_| begun.elapsed() < Duration::from_secs(2));
    there
        .filter_map(|e| {
            let path = e.path().strip_prefix(root).ok()?.to_string_lossy();
            let end = if e.file_type().is_some_and(|t| t.is_dir()) { "/" } else { "" };
            Some(if cfg!(windows) { path.replace('\\', "/") } else { path.into_owned() } + end)
        })
        .collect()
}

/// "No files found", and where nobody looked.
fn nothing(what: &str, left_out: &Mutex<BTreeSet<String>>) -> String {
    let mut names: Vec<String> = left_out.lock().unwrap().iter().filter(|n| *n != ".git").cloned().collect();
    names.truncate(8);
    match names.is_empty() {
        true => what.into(),
        false => format!("{what}. Not searched: {} (give such a folder as `path` to search it)", names.join(", ")),
    }
}

/// A path the way the model gets it: short, and right for every other tool.
fn shown(ctx: &ToolCtx, p: &Path) -> String {
    match p.strip_prefix(&ctx.cwd) {
        Ok(inside) if !inside.as_os_str().is_empty() => {
            let inside = inside.to_string_lossy();
            if cfg!(windows) { inside.replace('\\', "/") } else { inside.into_owned() }
        }
        _ => p.display().to_string(),
    }
}

/// A glob is matched against paths within `root`. Makes "./src/*.rs" and a whole path into
/// such a pattern, and says whether it was a whole path. It never leads out of `root`,
/// which is what the permission was given for.
fn within(root: &Path, pattern: &str) -> Result<(String, bool)> {
    let mut p = if cfg!(windows) { pattern.replace('\\', "/") } else { pattern.to_string() };
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    let whole = Path::new(&p).is_absolute();
    if whole {
        let root = root.to_string_lossy().replace('\\', "/");
        let root = root.trim_end_matches('/');
        let same = |a: &str| if cfg!(windows) { a.to_lowercase() == root.to_lowercase() } else { a == root };
        let inside = p.get(..root.len()).is_some_and(same) && p[root.len()..].starts_with('/');
        if inside {
            p = p[root.len() + 1..].to_string();
        }
        if !inside {
            bail!("`{pattern}` points outside {root}; give that folder as `path` and a pattern within it");
        }
    } else if p.starts_with("../") {
        bail!("`{pattern}` points outside the searched folder; give that folder as `path`");
    }
    Ok((p, whole))
}

fn matcher(pattern: &str) -> Result<GlobMatcher> {
    Ok(Glob::new(pattern).with_context(|| format!("bad glob `{pattern}`"))?.compile_matcher())
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// Glob and Grep never wait, so Stop can only end them from inside.
fn stopped(ctx: &ToolCtx) -> Result<()> {
    if ctx.cancel.load(Ordering::Relaxed) {
        bail!("interrupted");
    }
    Ok(())
}

/// A folder that isn't there must not look like one without matches.
fn exists(root: &Path) -> Result<()> {
    std::fs::metadata(root).with_context(|| format!("cannot search {}", root.display()))?;
    Ok(())
}

pub fn glob(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let pattern = str_arg(input, "pattern")?;
    let root = input["path"].as_str().map(|p| ctx.resolve(p)).unwrap_or_else(|| ctx.cwd.clone());
    exists(&root)?;
    let (pattern, whole) = within(&root, pattern)?;
    let m = matcher(&pattern)?;
    // A bare "*.rs" should match at any depth, like most users expect.
    let m_any = if !whole && !pattern.contains('/') { Some(matcher(&format!("**/{pattern}"))?) } else { None };
    let mut hits: Vec<(SystemTime, PathBuf)> = Vec::new();
    let (walk, left_out) = walker(&root, &pattern);
    for entry in walk.flatten() {
        stopped(ctx)?;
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
        return Ok(ToolOutput::ok(nothing("No files found", &left_out)));
    }
    let total = hits.len();
    let mut out: Vec<String> = hits.into_iter().take(200).map(|(_, p)| shown(ctx, &p)).collect();
    if total > 200 {
        out.push(format!("… {} more (narrow the pattern)", total - 200));
    }
    Ok(ToolOutput::ok(out.join("\n")))
}

pub fn grep(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let pattern = str_arg(input, "pattern")?;
    // ^ and $ mean lines, also where the whole file is searched at once.
    let re = RegexBuilder::new(pattern)
        .multi_line(true)
        .crlf(true)
        .case_insensitive(input["case_insensitive"].as_bool().unwrap_or(false))
        .build()
        .with_context(|| format!("bad regex `{pattern}`"))?;
    let root = input["path"].as_str().map(|p| ctx.resolve(p)).unwrap_or_else(|| ctx.cwd.clone());
    exists(&root)?;
    let file_glob = match input["glob"].as_str() {
        Some(g) => {
            let (g, whole) = within(&root, g)?;
            Some(matcher(&if whole || g.contains('/') { g } else { format!("**/{g}") })?)
        }
        None => None,
    };
    let mode = input["output_mode"].as_str().unwrap_or("files_with_matches");
    let ctx_lines = input["context"].as_u64().unwrap_or(0) as usize;
    let head_limit = input["head_limit"].as_u64().unwrap_or(250).max(1) as usize;

    let mut left_out = Default::default();
    let files: Vec<PathBuf> = if root.is_file() {
        vec![root.clone()]
    } else {
        let walk;
        (walk, left_out) = walker(&root, input["glob"].as_str().unwrap_or(""));
        walk.flatten()
            .take_while(|_| stopped(ctx).is_ok())
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| file_glob.as_ref().map(|g| g.is_match(rel(&root, e.path()))).unwrap_or(true))
            .map(|e| e.into_path())
            .collect()
    };

    stopped(ctx)?;
    let mut out: Vec<String> = Vec::new();
    let mut truncated = false;
    let mut too_large: Vec<String> = Vec::new();
    'files: for path in files {
        stopped(ctx)?;
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() > MAX_FILE_BYTES {
            too_large.push(shown(ctx, &path));
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Some(decoded) = decode(&bytes) else { continue };
        let text = decoded.text.strip_prefix('\u{FEFF}').unwrap_or(&decoded.text); // it would hide a match of ^
        let display = shown(ctx, &path);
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
                        let sep = if re.is_match(text) { ':' } else { '-' };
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
                if re.is_match(text) {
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
        out.push(nothing("No matches found", &left_out));
    } else if truncated {
        out.push(format!("… (stopped at head_limit={head_limit})"));
    }
    let mut out = clip(&out.join("\n"), 40_000);
    if !too_large.is_empty() {
        let more = if too_large.len() > 10 { format!(" and {} more", too_large.len() - 10) } else { String::new() };
        too_large.truncate(10);
        out.push_str(&format!("\n(Not searched, over 10 MB: {}{more})", too_large.join(", ")));
    }
    Ok(ToolOutput::ok(out))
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
    use super::super::{test_chats, test_ctx, test_end};
    use super::*;
    use crate::journal::Kind;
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
    fn an_edit_finds_its_place_or_says_what_is_there() {
        let (ctx, dir) = test_ctx("place");
        let f = dir.join("a.js");
        let start = "function load() {\r\n  if (a) {\r\n    one();\r\n  }\r\n}\r\n";
        std::fs::write(&f, start).unwrap();
        ctx.mark_read(&f);
        let run = |old: &str, new: &str| edit(&ctx, &json!({"file_path": "a.js", "old_string": old, "new_string": new}));
        let now = || std::fs::read_to_string(&f).unwrap();
        // The line numbers of Read, then no indentation at all.
        let out = run("     2\t  if (a) {\n     3\t    one();", "     2\t  if (a) {\n     3\t    two();").unwrap().content;
        assert!(out.contains("without the line numbers") && out.contains("Around line 2:"), "{out}");
        assert_eq!(now(), start.replace("one", "two"));
        let out = run("if (a) {\n  two();\n}", "if (a) {\n  three();\n  four();\n}").unwrap().content;
        assert!(out.contains("other white space"), "{out}");
        assert_eq!(now(), start.replace("one();", "three();\r\n    four();"));
        // What isn't there stays an error, which shows what is.
        let before = now();
        let e = run("if (b) {\n    three();\n  }", "x").err().expect("an error").to_string();
        assert!(e.contains("     3\t    three();"), "{e}");
        let e = run("  }", "x").err();
        assert!(e.is_none(), "one place with these characters");
        std::fs::write(&f, "a = 1\nb\na = 1\n").unwrap();
        let e = run("a = 1", "a = 2").err().expect("an error").to_string();
        assert!(e.contains("occurs 2 times") && e.contains("(lines 1, 3)"), "{e}");
        edit(&ctx, &json!({"file_path": "a.js", "old_string": "a = 1", "new_string": "a = 11", "replace_all": true})).unwrap();
        assert_eq!(now(), "a = 11\nb\na = 11\n");
        assert_ne!(before, now());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replacing_a_name_tells_about_longer_ones() {
        let (ctx, dir) = test_ctx("longer");
        let f = dir.join("a.js");
        let run = |text: &str, old: &str| {
            std::fs::write(&f, text).unwrap();
            ctx.mark_read(&f);
            edit(&ctx, &json!({"file_path": "a.js", "old_string": old, "new_string": "load", "replace_all": true})).unwrap().content
        };
        let out = run("get(1);\nconst getName = 1, «forget» = get;\n", "get");
        assert!(out.contains("contain it: forget, getName."), "{out}");
        assert!(!run("get(1); a.get();\n", "get").contains("longer names"));
        assert!(!run("get (1); getName ();\n", "get (").contains("longer names"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_path_that_leads_nowhere_names_the_file_that_is_meant() {
        let (ctx, dir) = test_ctx("instead");
        for d in ["src/lib", "node_modules/x"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["src/lib/my_file.rs", "node_modules/x/my_file.rs", "src/other.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let e = |p: &str| read(&ctx, &json!({"file_path": p})).err().expect("an error").to_string();
        for p in ["src/my_file.rs", "My-File.ts"] {
            assert!(e(p).ends_with("Did you mean src/lib/my_file.rs?"), "{}", e(p));
        }
        assert!(e("nope.rs").ends_with("nope.rs does not exist."), "{}", e("nope.rs"));
        assert!(e("src").contains("use LS"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_give_short_paths_and_leave_packages_out() {
        let (ctx, dir) = test_ctx("packages");
        for d in ["src", "node_modules/x", "target/debug"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            std::fs::write(dir.join(d).join("a.js"), "word").unwrap();
        }
        std::fs::write(dir.join("target/CACHEDIR.TAG"), "").unwrap();
        let found = |path: &str, pattern: &str| glob(&ctx, &json!({"path": path, "pattern": pattern})).unwrap().content;
        let word = |input: Value| grep(&ctx, &input).unwrap().content;
        assert_eq!((found(".", "*.js"), word(json!({"pattern": "word"}))), ("src/a.js".into(), "src/a.js".into()));
        assert_eq!(word(json!({"pattern": "word", "output_mode": "content", "path": "src"})), "src/a.js:1:word");
        // They are searched when they are asked for.
        assert_eq!((found("node_modules", "*.js"), found("target", "**/*.js")), ("node_modules/x/a.js".into(), "target/debug/a.js".into()));
        assert_eq!(word(json!({"pattern": "word", "glob": "node_modules/**/*.js"})), "node_modules/x/a.js");
        let none = found(".", "*.css");
        assert!(none.starts_with("No files found. Not searched: node_modules, target"), "{none}");
        // Outside the folder of the chat only the whole path is right.
        let other = std::env::temp_dir().join(format!("noesys-test-packages-other-{}", std::process::id()));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("b.js"), "word").unwrap();
        assert_eq!(found(&other.display().to_string(), "*.js"), other.join("b.js").display().to_string());
        let _ = std::fs::remove_dir_all(other);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_small_model_gets_less_at_once() {
        let (ctx, dir) = test_ctx("room");
        std::fs::write(dir.join("a.txt"), "0123456789\n".repeat(1000)).unwrap();
        let shown = |room: usize| {
            ctx.room.store(room, Ordering::Relaxed);
            read(&ctx, &json!({"file_path": "a.txt"})).unwrap().content
        };
        assert!(!shown(0).contains("more lines"));
        let part = shown(1800);
        assert!(part.len() < 2000 && part.ends_with("(900 more lines; use offset=101 to continue)\n"), "{part}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_changed_since_it_was_read_is_not_overwritten() {
        let (ctx, dir) = test_ctx("changed");
        let f = dir.join("a.txt");
        let put = |text: &str| std::fs::write(&f, text).unwrap();
        let over = || write(&ctx, &json!({"file_path": "a.txt", "content": "agent\n"}));
        put("one\n");
        read(&ctx, &json!({"file_path": "a.txt"})).unwrap();
        put("the user's own\n");
        let e = over().err().expect("an error").to_string();
        assert!(e.contains("Read it again"), "{e}");
        // Edit keeps the change, but the model still hasn't seen all of it.
        edit(&ctx, &json!({"file_path": "a.txt", "old_string": "own", "new_string": "OWN"})).unwrap();
        assert!(over().is_err());
        read(&ctx, &json!({"file_path": "a.txt"})).unwrap();
        over().unwrap();
        // What the agent wrote or edited itself needs no new Read.
        edit(&ctx, &json!({"file_path": "a.txt", "old_string": "agent", "new_string": "agent 2"})).unwrap();
        over().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn two_chats_that_change_one_file_at_the_same_moment_lose_nothing() {
        let ([a, b], ws, dir) = test_chats("moment");
        let lines: String = (0..30).flat_map(|i| ["a", "b"].map(|c| format!("{c}{i};\n"))).collect();
        std::fs::write(ws.join("both.txt"), &lines).unwrap();
        let made = std::sync::atomic::AtomicUsize::new(0);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            for (ctx, c) in [(&a, "a"), (&b, "b")] {
                let (made, start) = (&made, &start);
                s.spawn(move || {
                    read(ctx, &json!({"file_path": "both.txt"})).unwrap();
                    start.wait();
                    for i in 0..30 {
                        let edited = edit(ctx, &json!({"file_path": "both.txt", "old_string": format!("{c}{i};"), "new_string": format!("{c}{i} done;")}));
                        // Neither goes on before both have changed it. Or one could be done before
                        // the other begins, and then nothing is shared.
                        if i == 0 {
                            start.wait();
                        }
                        edited.unwrap();
                        // Only one of them creates a file. The other one has to read it first.
                        match write(ctx, &json!({"file_path": format!("new/{i}.txt"), "content": c})) {
                            Ok(_) => { made.fetch_add(1, Ordering::Relaxed); }
                            Err(e) => assert!(e.to_string().contains("already exists; Read it"), "{e}"),
                        }
                    }
                });
            }
        });
        assert_eq!(std::fs::read_to_string(ws.join("both.txt")).unwrap(), lines.replace(';', " done;"));
        assert_eq!(made.into_inner(), 30);
        let (of_a, of_b) = (test_end(&a, &dir), test_end(&b, &dir));
        assert_eq!(of_a.len() + of_b.len(), 32, "each new file belongs to one of them: {of_a:?} {of_b:?}");
        assert!(of_a.iter().chain(&of_b).any(|f| f == "edited both.txt*"), "{of_a:?} {of_b:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_another_chat_did_is_news_until_the_file_is_read() {
        let ([a, b], ws, dir) = test_chats("news");
        let f = ws.join("f.txt");
        let input = json!({"file_path": "f.txt"});
        let others = |ctx: &ToolCtx, name: &str| -> Vec<(String, Kind, bool)> {
            journal::by_others(ctx, &ws.join(name)).into_iter().map(|t| (t.chat.replace("news-", ""), t.kind, t.unseen)).collect()
        };
        let of_b = |kind, unseen| vec![("b".to_string(), kind, unseen)];
        write(&b, &json!({"file_path": "f.txt", "content": "one\ntwo\n"})).unwrap();
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Created, true));
        assert!(others(&b, "f.txt").is_empty() && others(&a, "other.txt").is_empty());
        read(&a, &input).unwrap();
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Created, false));
        edit(&b, &json!({"file_path": "f.txt", "old_string": "one", "new_string": "1"})).unwrap();
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Edited, true));
        let e = write(&a, &json!({"file_path": "f.txt", "content": "all of it"})).err().expect("an error").to_string();
        assert!(e.contains("changed since you read it"), "{e}");
        // An edit fits in, but the model still hasn't seen what b did.
        edit(&a, &json!({"file_path": "f.txt", "old_string": "two", "new_string": "2"})).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\n2\n");
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Edited, true));
        read(&a, &input).unwrap();
        std::fs::write(&f, "the user\n").unwrap();
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Edited, false), "that was not b");

        // What can't be read as text, or is no longer there, has been seen too.
        b.change(&ws.join("i.dat")).write(&ws.join("i.dat"), &crate::images::tests::png(2, 2)).unwrap();
        assert_eq!(others(&a, "i.dat"), of_b(Kind::Created, true));
        read(&a, &json!({"file_path": "i.dat"})).unwrap();
        assert_eq!(others(&a, "i.dat"), of_b(Kind::Created, false));
        assert!(!a.was_read(&ws.join("i.dat")));
        std::fs::remove_file(&f).unwrap();
        journal::wrote(&b.chat, &journal::hold(&f), Some(1), None);
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Deleted, true));
        assert!(read(&a, &input).is_err());
        assert_eq!(others(&a, "f.txt"), of_b(Kind::Deleted, false));
        assert!(!journal::by_others_at(&a, &crate::permissions::real_path(&f))[0].unseen, "whatever the path looks like");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_terminal_is_no_chat() {
        let ([a, _], ws, dir) = test_chats("terminal");
        let (mut ctx, own) = test_ctx("terminal-itself");
        ctx.cwd = ws.clone();
        ctx.chat.clear();
        write(&a, &json!({"file_path": "f.txt", "content": "a"})).unwrap();
        // It neither waits for others nor asks who they were, and nobody hears of it.
        let held = journal::hold(&ws.join("f.txt"));
        read(&ctx, &json!({"file_path": "f.txt"})).unwrap();
        edit(&ctx, &json!({"file_path": "f.txt", "old_string": "a", "new_string": "b"})).unwrap();
        write(&ctx, &json!({"file_path": "f.txt", "content": "c"})).unwrap();
        drop(held);
        assert!(journal::by_others(&ctx, &ws.join("f.txt")).is_empty() && journal::by_others(&a, &ws.join("f.txt")).is_empty());
        let _ = std::fs::remove_dir_all(own);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn utf16_files_are_read_searched_and_edited() {
        let (ctx, dir) = test_ctx("utf16");
        let f = dir.join("a.txt");
        for big in [false, true] {
            let bytes = |s: &str| {
                let units = std::iter::once(0xFEFF).chain(s.encode_utf16());
                units.flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect::<Vec<u8>>()
            };
            std::fs::write(&f, bytes("caf\u{e9} one\r\ntwo\r\n")).unwrap();
            assert!(read(&ctx, &json!({"file_path": "a.txt"})).unwrap().content.contains("caf\u{e9} one"));
            let out = grep(&ctx, &json!({"pattern": "^two$", "output_mode": "content"})).unwrap().content;
            assert!(out.contains("a.txt:2:two"), "{out}");
            edit(&ctx, &json!({"file_path": "a.txt", "old_string": "two", "new_string": "2\n3"})).unwrap();
            assert_eq!(std::fs::read(&f).unwrap(), bytes("caf\u{e9} one\r\n2\r\n3\r\n"));
            write(&ctx, &json!({"file_path": "a.txt", "content": "all new"})).unwrap();
            assert_eq!(std::fs::read(&f).unwrap(), bytes("all new"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rules_above_a_repository_do_not_count_in_it() {
        let (ctx, dir) = test_ctx("nested");
        // A home folder kept in Git often ignores everything.
        std::fs::write(dir.join(".gitignore"), "*\n").unwrap();
        for d in ["repo/.git", "repo/lib", "repo/out"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("repo/.gitignore"), "out/\n").unwrap();
        for f in ["repo/lib/a.rs", "repo/out/b.rs"] {
            std::fs::write(dir.join(f), "word").unwrap();
        }
        for path in ["repo", "repo/lib"] {
            let out = grep(&ctx, &json!({"pattern": "word", "path": path})).unwrap().content;
            assert!(out.contains("a.rs") && !out.contains("b.rs"), "{path}: {out}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn large_files_are_read_in_parts_and_named_by_grep() {
        let (ctx, dir) = test_ctx("large");
        let text: String = (1..=200_000).map(|i| format!("line {i} {}\r\n", "x".repeat(50))).collect();
        std::fs::write(dir.join("big.log"), &text).unwrap();
        let out = read(&ctx, &json!({"file_path": "big.log", "offset": 150_000, "limit": 2})).unwrap().content;
        assert!(out.contains("150000\tline 150000 x") && out.contains("use offset=150002") && !out.contains("150002\t"), "{out}");
        assert!(read(&ctx, &json!({"file_path": "big.log", "offset": 300_000})).is_err());
        assert!(write(&ctx, &json!({"file_path": "big.log", "content": "x"})).is_err());
        std::fs::write(dir.join("one.log"), "y".repeat(11 * 1024 * 1024)).unwrap();
        let out = read(&ctx, &json!({"file_path": "one.log"})).unwrap().content;
        assert!(out.len() < 5000 && out.contains("truncated") && !out.contains("more lines"), "{}", out.len());
        let out = grep(&ctx, &json!({"pattern": "line 7 "})).unwrap().content;
        assert!(out.starts_with("No matches found") && out.contains("Not searched") && out.contains("big.log"), "{out}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn globs_may_be_whole_paths_or_start_with_a_dot() {
        let (ctx, dir) = test_ctx("wholeglob");
        std::fs::create_dir(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "word").unwrap();
        let whole = format!("{}/src/*.rs", dir.display());
        for p in ["./src/*.rs", &whole] {
            assert!(glob(&ctx, &json!({"pattern": p})).unwrap().content.contains("a.rs"), "{p}");
            assert!(grep(&ctx, &json!({"pattern": "word", "glob": p})).unwrap().content.contains("a.rs"), "{p}");
        }
        // Not a way around the permission for the searched folder.
        let outside = format!("{}/*", dir.parent().unwrap().display());
        for p in ["../*", &outside] {
            assert!(glob(&ctx, &json!({"pattern": p})).is_err(), "{p}");
        }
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

    #[test]
    fn grep_finds_line_starts_and_ends_in_every_mode() {
        let (ctx, dir) = test_ctx("anchors");
        std::fs::write(dir.join("a.txt"), "one\r\nfn two\r\nthree\r\n").unwrap();
        std::fs::write(dir.join("b.txt"), "\u{FEFF}fn two\nthree\n").unwrap();
        for (mode, a, b) in [("files_with_matches", "a.txt", "b.txt"), ("count", "a.txt:1", "b.txt:1"), ("content", "a.txt:2:fn two", "b.txt:1:fn two")] {
            let out = grep(&ctx, &json!({"pattern": "^fn two$", "output_mode": mode})).unwrap().content;
            assert!(out.contains(a) && out.contains(b), "{mode}: {out}");
        }
        std::fs::write(dir.join("c.txt"), "x1\nx2\ny\n").unwrap();
        let out = grep(&ctx, &json!({"pattern": "x", "path": "c.txt", "output_mode": "content", "context": 1})).unwrap().content;
        assert!(out.contains("c.txt:1:x1") && out.contains("c.txt:2:x2") && out.contains("c.txt-3-y"), "{out}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_respect_ignore_files_missing_folders_and_stop() {
        let (ctx, dir) = test_ctx("searches");
        std::fs::create_dir(dir.join("out")).unwrap();
        std::fs::write(dir.join(".gitignore"), "out/\n").unwrap();
        std::fs::write(dir.join("out/made.txt"), "word").unwrap();
        std::fs::write(dir.join("own.txt"), "word").unwrap();
        for out in [glob(&ctx, &json!({"pattern": "*.txt"})), grep(&ctx, &json!({"pattern": "word"}))] {
            let out = out.unwrap().content;
            assert!(out.contains("own.txt") && !out.contains("made.txt"), "{out}");
        }
        assert!(grep(&ctx, &json!({"pattern": "word", "path": "nope"})).is_err());
        assert!(glob(&ctx, &json!({"pattern": "*.txt", "path": "nope"})).is_err());
        ctx.cancel.store(true, Ordering::Relaxed);
        assert!(grep(&ctx, &json!({"pattern": "word"})).is_err());
        assert!(glob(&ctx, &json!({"pattern": "*.txt"})).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn long_lines_do_not_fill_the_context() {
        let (ctx, dir) = test_ctx("long");
        let text: String = (1..=1500).map(|i| format!("{i} {}\n", "x".repeat(1000))).collect();
        std::fs::write(dir.join("a.txt"), text).unwrap();
        let mut next = 1;
        while next <= 1500 {
            let out = read(&ctx, &json!({"file_path": "a.txt", "offset": next})).unwrap().content;
            assert!(out.len() < 150_000 && out.contains(&format!("\t{next} x")), "{}", out.len());
            next += out.lines().filter(|l| l.contains("xxx")).count();
            assert_eq!(out.contains(&format!("use offset={next} to continue")), next <= 1500);
        }
        assert_eq!(next, 1501);
        std::fs::write(dir.join("b.html"), format!("<title>a</title>\n<img src=\"data:{}\">\n", "A".repeat(500_000))).unwrap();
        read(&ctx, &json!({"file_path": "b.html"})).unwrap();
        let out = edit(&ctx, &json!({"file_path": "b.html", "old_string": "<title>a", "new_string": "<title>b"})).unwrap().content;
        assert!(out.contains("<title>b") && out.len() < 10_000, "{}", out.len());
        let _ = std::fs::remove_dir_all(dir);
    }
}
