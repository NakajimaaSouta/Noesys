//! The text of PDF and Word (.docx) files, for attachments, project knowledge
//! and the Read tool.
//!
//! These files come from anywhere, and a broken or hostile one can make a parser
//! crash, never end or fill the memory. A crash of that kind can't be caught, and
//! a thread can't be stopped, so the work happens in a process of its own:
//! `noesys extract-text` reads the file from stdin and prints a line of JSON.

use xml::{attr, Xml, XmlReader};
use pdf_extract::{Document, Object, PlainTextOutput};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::time::Duration;

mod xml;

pub const MAX_BYTES: usize = 20 * 1024 * 1024;
/// Kept of a document's text, about 125k tokens: more fills most models' context.
const MAX_CHARS: usize = 500_000;
/// Unpacked size of what is read of a .docx; a zip bomb unpacks to far more.
const MAX_UNPACKED: u64 = 60 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(20);
/// What the process may use. PDF streams unpack without a limit of their own.
#[cfg(windows)]
const MAX_MEMORY: usize = 1024 * 1024 * 1024;

const DAMAGED_PDF: &str = "this PDF can't be read, it may be damaged. Try to open it and print it to a new PDF";
const DAMAGED_WORD: &str = "this Word file can't be read, it may be damaged. Try to open it in Word and save it again";
const LOCKED: &str = "this file is protected by a password. Save a copy without one and use that";
const PROTECTED: &str = "this PDF is protected in a way Noesys can't open. Save a copy without protection and use that";
const OLD_WORD: &str = "this is an old Word file (.doc). Open it in Word, save it as .docx and use that";
const NO_PDF_TEXT: &str = "there is no text in this PDF. It is probably a scan: the pages are pictures. Attach them as images, or use a copy with recognised text (OCR)";
const TOO_BIG_INSIDE: &str = "this file is too large once unpacked";

#[derive(Debug, Serialize, Deserialize)]
pub struct Extracted {
    pub text: String,
    /// What the user should know: the text was cut, or pages have none.
    #[serde(default)]
    pub note: Option<String>,
}

enum Kind {
    Pdf,
    /// What .docx is, and many other files are too.
    Zip,
    /// The container of old Office files, and of new ones with a password.
    Ole,
}

/// By content: names and types that come with a file are often wrong.
fn kind(bytes: &[u8]) -> Option<Kind> {
    if bytes.starts_with(b"PK") {
        Some(Kind::Zip)
    } else if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        Some(Kind::Ole)
    } else if bytes[..bytes.len().min(1024)].windows(5).any(|w| w == b"%PDF-") {
        Some(Kind::Pdf) // a few bytes before the header are allowed
    } else {
        None
    }
}

/// Is this a file for `extract`, by its name and its first bytes?
pub fn is_document(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !matches!(ext.as_str(), "pdf" | "docx" | "docm" | "doc") {
        return false;
    }
    let mut start = Vec::new();
    std::fs::File::open(path).is_ok_and(|f| f.take(1024).read_to_end(&mut start).is_ok()) && kind(&start).is_some()
}

// ------------------------------------------------------------- a process apart

/// The document's text, or a message for the user. Safe for any file.
pub async fn extract(bytes: Vec<u8>) -> Result<Extracted, String> {
    /// Each one may use a lot of memory: the others wait their turn.
    static TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    if bytes.len() > MAX_BYTES {
        return Err(too_large());
    }
    let _turn = TURNS.acquire().await.map_err(|e| e.to_string())?;
    match tokio::time::timeout(TIME_LIMIT, extract_apart(bytes)).await {
        Ok(r) => r,
        Err(_) => Err(format!("reading this file took more than {} seconds, so Noesys stopped. Try a part of it", TIME_LIMIT.as_secs())),
    }
}

pub fn too_large() -> String {
    format!("this file is larger than {} MB", MAX_BYTES / 1024 / 1024)
}

/// In unit tests the running program isn't Noesys. The UI tests cover the real one.
#[cfg(test)]
async fn extract_apart(bytes: Vec<u8>) -> Result<Extracted, String> {
    tokio::task::spawn_blocking(move || extract_here(&bytes)).await.map_err(|e| e.to_string())?
}

/// Dropping this, after the time limit or a Stop, ends the process.
#[cfg(not(test))]
async fn extract_apart(bytes: Vec<u8>) -> Result<Extracted, String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let failed = |e: std::io::Error| format!("the file could not be read: {e}");
    // On Linux not by its path, where an update may have put another version meanwhile.
    #[cfg(target_os = "linux")]
    let exe = format!("/proc/{}/exe", std::process::id());
    #[cfg(not(target_os = "linux"))]
    let exe = std::env::current_exe().map_err(failed)?;
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new(exe);
        cmd.arg("extract-text").creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    };
    // The shell sets the memory limit: 2 GB of addresses, which are more than the memory in use.
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "ulimit -v 2097152; exec \"$0\" extract-text"]).arg(exe);
        cmd
    };
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn().map_err(failed)?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&bytes).await; // it fails when the process died, which shows below
    }
    let out = child.wait_with_output().await.map_err(failed)?;
    // The last line: a library could print something before it.
    let line = out.stdout.split(|b| *b == b'\n').rfind(|l| !l.is_empty()).unwrap_or_default();
    serde_json::from_slice::<Result<Extracted, String>>(line)
        .unwrap_or_else(|_| Err("this file can't be read: it is damaged, or needs too much memory".into()))
}

/// `noesys extract-text`: the process that `extract` starts.
pub fn run_child() {
    // In case Noesys is gone and nobody ends this process.
    std::thread::spawn(|| {
        std::thread::sleep(TIME_LIMIT + Duration::from_secs(5));
        std::process::exit(1);
    });
    #[cfg(windows)]
    if let Err(e) = limit_memory() {
        eprintln!("no memory limit: {e}");
    }
    let mut bytes = Vec::new();
    let result = match std::io::stdin().take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes) {
        Ok(n) if n > MAX_BYTES => Err(too_large()),
        // PDFs can nest deeper than the usual stack holds.
        Ok(_) => std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || extract_here(&bytes))
            .map_err(|e| e.to_string())
            .and_then(|t| t.join().unwrap_or_else(|_| Err("this file can't be read".into()))),
        Err(e) => Err(e.to_string()),
    };
    println!("{}", serde_json::to_string(&result).unwrap_or_default());
}

/// Past the limit, asking for memory fails, which ends this process. It can't start others either.
#[cfg(windows)]
fn limit_memory() -> windows::core::Result<()> {
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = MAX_MEMORY;
    unsafe {
        // Never closed: the limits last as long as the process.
        let job = CreateJobObjectW(None, None)?;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32)?;
        AssignProcessToJobObject(job, GetCurrentProcess())
    }
}

// ------------------------------------------------------------------ extraction

fn extract_here(bytes: &[u8]) -> Result<Extracted, String> {
    let (text, note) = match kind(bytes) {
        Some(Kind::Pdf) => catch_unwind(|| pdf_text(bytes)).unwrap_or_else(|_| Err(DAMAGED_PDF.into()))?,
        Some(Kind::Zip) => (catch_unwind(|| word_text(bytes)).unwrap_or_else(|_| Err(DAMAGED_WORD.into()))?, None),
        Some(Kind::Ole) => {
            // The names in this container are UTF-16.
            let name: Vec<u8> = "EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes).collect();
            return Err(if bytes.windows(name.len()).any(|w| w == name) { LOCKED } else { OLD_WORD }.into());
        }
        None => return Err("this is not a PDF or Word (.docx) file, or it is damaged".into()),
    };
    Ok(finish(text, note))
}

/// Cut a long text, and say so to the user and to the model.
fn finish(mut text: String, note: Option<String>) -> Extracted {
    let Some((end, _)) = text.char_indices().nth(MAX_CHARS) else { return Extracted { text, note } };
    text.truncate(end);
    text.push_str("\n\n[The document goes on: only its start is included here.]");
    let cut = format!("only the first {}k characters were kept, the document is longer", MAX_CHARS / 1000);
    Extracted { text, note: Some(note.map_or(cut.clone(), |n| format!("{cut}; {n}"))) }
}

/// Without blank line after blank line, trailing spaces and control characters.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let line: String = line.chars().filter(|c| !c.is_control() || *c == '\t').collect();
        let line = line.trim_end();
        if !line.is_empty() || !(out.is_empty() || out.ends_with("\n\n")) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

fn pdf_text(bytes: &[u8]) -> Result<(String, Option<String>), String> {
    use pdf_extract::encryption::DecryptionError::IncorrectPassword;
    use pdf_extract::Error;
    let explain = |e: Error| match e {
        Error::InvalidPassword | Error::Decryption(IncorrectPassword) => LOCKED.to_string(),
        Error::Decryption(_) | Error::UnsupportedSecurityHandler(_) => PROTECTED.to_string(),
        _ => DAMAGED_PDF.to_string(),
    };
    let mut doc = Document::load_mem(bytes).map_err(explain)?;
    // PDFs that only forbid printing are open by now: they need no password.
    if doc.trailer.get(b"Encrypt").is_ok() {
        // The library finds the protection only where most programs write it.
        return Err(if doc.is_encrypted() { doc.decrypt("").map_or_else(explain, |_| PROTECTED.into()) } else { PROTECTED.into() });
    }
    // The library would unpack pictures and look for text in their pixels.
    for object in doc.objects.values_mut() {
        if let Object::Stream(s) = object {
            if s.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Image") {
                s.set_plain_content(Vec::new());
            }
        }
    }
    let pages = doc.get_pages().len();
    if pages == 0 {
        return Err(DAMAGED_PDF.into());
    }
    let (mut text, mut chars, mut unreadable, mut empty) = (String::new(), 0, 0, 0);
    for n in 1..=pages {
        let mut page = String::new();
        // One odd font or picture must not cost the whole document.
        let read = catch_unwind(AssertUnwindSafe(|| pdf_extract::output_doc_page(&doc, &mut PlainTextOutput::new(&mut page), n as u32)));
        let page = tidy(&page);
        if !matches!(read, Ok(Ok(()))) {
            unreadable += 1;
        } else if page.is_empty() {
            empty += 1;
        }
        if !page.is_empty() {
            if pages > 1 {
                text.push_str(&format!("--- Page {n} ---\n"));
            }
            chars += page.chars().count();
            text.push_str(&page);
            text.push_str("\n\n");
        }
        if chars > MAX_CHARS {
            break;
        }
    }
    text.truncate(text.trim_end().len());
    if text.is_empty() {
        return Err(if unreadable == pages { DAMAGED_PDF } else { NO_PDF_TEXT }.into());
    }
    let mut notes = Vec::new();
    if empty > 0 {
        notes.push(format!("{empty} of {pages} pages have no text (empty, or pictures)"));
    }
    if unreadable > 0 {
        notes.push(format!("{unreadable} of {pages} pages could not be read completely"));
    }
    Ok((text, (!notes.is_empty()).then(|| notes.join("; "))))
}

// ------------------------------------------------------------------------ Word

/// The text as Markdown: headings, lists and tables keep their shape.
fn word_text(bytes: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| DAMAGED_WORD)?;
    // Some programs number the main part: document2.xml.
    let main = ["word/document.xml".to_string()]
        .into_iter()
        .chain(zip.file_names().filter(|n| n.starts_with("word/document") && n.ends_with(".xml")).map(String::from))
        .find(|n| zip.index_for_name(n).is_some())
        .ok_or("this is not a Word (.docx) file")?;
    let mut left = MAX_UNPACKED;
    let mut part = |name: &str| -> Result<String, String> {
        if zip.index_for_name(name).is_none() {
            return Ok(String::new());
        }
        let mut data = Vec::new();
        zip.by_name(name).map_err(|_| DAMAGED_WORD)?.take(left + 1).read_to_end(&mut data).map_err(|_| DAMAGED_WORD)?;
        left = left.checked_sub(data.len() as u64).ok_or(TOO_BIG_INSIDE)?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    };
    let document = part(&main)?;
    let (styles, lists) = (Styles::read(&part("word/styles.xml")?), Lists::read(&part("word/numbering.xml")?));
    let mut reader = WordReader { styles, lists, ..Default::default() };
    reader.read(&document);
    for notes in ["word/footnotes.xml", "word/endnotes.xml"] {
        reader.read(&part(notes)?);
    }
    let text = tidy(&reader.out);
    if text.is_empty() {
        return Err(if document.contains("</") { "there is no text in this Word file" } else { DAMAGED_WORD }.into());
    }
    Ok(text)
}

fn number(attrs: &str, name: &str) -> Option<usize> {
    attr(attrs, name)?.parse().ok()
}

#[derive(Default)]
struct Style {
    based_on: String,
    /// 0 for a style that is no heading, whatever it is based on.
    heading: Option<usize>,
    list: Option<String>,
    level: usize,
}

#[derive(Default)]
struct Styles(HashMap<String, Style>);

impl Styles {
    fn read(xml: &str) -> Self {
        let (mut all, mut id, mut style) = (HashMap::new(), String::new(), Style::default());
        for e in XmlReader::new(xml) {
            match e {
                Xml::Open("style", a) => (id, style) = (attr(a, "styleId").unwrap_or_default(), Style::default()),
                // Ids are translated ("berschrift1"), these names are not.
                Xml::Open("name", a) => match attr(a, "val").unwrap_or_default().to_lowercase().as_str() {
                    "title" => style.heading = Some(1),
                    n => style.heading = n.strip_prefix("heading ").and_then(|l| l.parse().ok()).or(style.heading),
                },
                Xml::Open("basedOn", a) => style.based_on = attr(a, "val").unwrap_or_default(),
                Xml::Open("outlineLvl", a) => style.heading = style.heading.or(number(a, "val").map(outline)),
                Xml::Open("numId", a) => style.list = attr(a, "val"),
                Xml::Open("ilvl", a) => style.level = number(a, "val").unwrap_or(0),
                Xml::Close("style") => {
                    all.insert(std::mem::take(&mut id), std::mem::take(&mut style));
                }
                _ => {}
            }
        }
        Styles(all)
    }

    /// The first value that the style, or one it is based on, has.
    fn find<T>(&self, id: &str, get: impl Fn(&Style) -> Option<T>) -> Option<T> {
        let mut style = self.0.get(id)?;
        for _ in 0..10 {
            if let Some(v) = get(style) {
                return Some(v);
            }
            style = self.0.get(&style.based_on)?;
        }
        None
    }
}

/// A character of a symbol font, as Word keeps it: F0FC in Wingdings is a tick.
fn symbol(font: &str, code: &str) -> Option<char> {
    let code = u32::from_str_radix(code, 16).ok()?;
    let own = |from: &str, to: &str| {
        let at = if (0xF000..=0xF0FF).contains(&code) { code - 0xF000 } else { code };
        from.chars().zip(to.chars()).find(|(f, _)| *f as u32 == at).map(|(_, t)| t)
    };
    match font {
        "Wingdings" => own("JLlnoq§¨Øßàáâèðûüýþ", "☺☹●■□❑▪□➢←→↑↓➔⇨✗✓☒☑"),
        "Wingdings 2" => own("OPRT£", "✗✓☑☒□"),
        "Symbol" => own(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ£¥¬®°±³´·¸¹»ÖÞ",
            "αβχδεφγηιϕκλμνοπθρστυϖωξψζΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ≤∞←→°±≥×•÷≠≈√⇒",
        ),
        _ => char::from_u32(code).filter(|c| !('\u{E000}'..='\u{F8FF}').contains(c)),
    }
}

/// Word counts outline levels from 0; 9 is normal text.
fn outline(level: usize) -> usize {
    if level < 9 { level + 1 } else { 0 }
}

/// How a level of a list is written, such as "%1.%2" with numbers from 1.
#[derive(Default)]
struct Level {
    format: String,
    text: String,
    start: usize,
}

const LEVELS: usize = 9;

#[derive(Default)]
struct Lists {
    kinds: HashMap<String, Vec<Level>>,
    /// The kind of each list, and how far it has counted.
    lists: HashMap<String, (String, [usize; LEVELS])>,
}

impl Lists {
    fn read(xml: &str) -> Self {
        let (mut all, mut kind, mut list) = (Lists::default(), None, None);
        for e in XmlReader::new(xml) {
            match e {
                Xml::Open("abstractNum", a) => kind = attr(a, "abstractNumId"),
                Xml::Close("abstractNum") => kind = None,
                Xml::Open("num", a) => list = attr(a, "numId"),
                Xml::Open("abstractNumId", a) => {
                    if let (Some(l), Some(k)) = (list.take(), attr(a, "val")) {
                        all.lists.insert(l, (k, [0; LEVELS]));
                    }
                }
                Xml::Open(name @ ("lvl" | "numFmt" | "lvlText" | "start"), a) => {
                    let Some(k) = &kind else { continue }; // a change for one list only
                    let levels = all.kinds.entry(k.clone()).or_default();
                    if name == "lvl" {
                        if levels.len() < LEVELS {
                            levels.push(Level { start: 1, ..Default::default() });
                        }
                    } else if let Some(l) = levels.last_mut() {
                        match name {
                            "numFmt" => l.format = attr(a, "val").unwrap_or_default(),
                            "lvlText" => l.text = attr(a, "val").unwrap_or_default(),
                            _ => l.start = number(a, "val").unwrap_or(1),
                        }
                    }
                }
                _ => {}
            }
        }
        all
    }

    /// Count one item further and return its mark: "-", "2." or "1.4".
    fn next(&mut self, list: &str, level: usize) -> Option<String> {
        if list == "0" {
            return None; // how Word takes a paragraph out of a list
        }
        let level = level.min(LEVELS - 1);
        let bullet = Some("-".to_string());
        let Some((kind, counts)) = self.lists.get_mut(list) else { return bullet };
        let Some(levels) = self.kinds.get(kind) else { return bullet };
        let Some(own) = levels.get(level) else { return bullet };
        if own.format == "none" {
            return None;
        }
        if own.format == "bullet" || own.format.is_empty() {
            return bullet;
        }
        counts[level] = if counts[level] == 0 { own.start } else { counts[level].saturating_add(1) };
        counts[level + 1..].fill(0);
        let mut mark = own.text.clone();
        for (i, l) in levels.iter().enumerate().take(level + 1) {
            let n = if counts[i] == 0 { l.start } else { counts[i] };
            mark = mark.replace(&format!("%{}", i + 1), &count(n, &l.format));
        }
        (!mark.is_empty()).then_some(mark)
    }
}

/// A number the way a list writes it.
fn count(n: usize, format: &str) -> String {
    let text = match format {
        // z is followed by aa, bb, …
        "lowerLetter" | "upperLetter" if (1..=26 * 20).contains(&n) => char::from(b'a' + ((n - 1) % 26) as u8).to_string().repeat((n - 1) / 26 + 1),
        "lowerRoman" | "upperRoman" if (1..4000).contains(&n) => {
            let (mut n, mut s) = (n, String::new());
            for (value, sign) in [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
                s.push_str(&sign.repeat(n / value));
                n %= value;
            }
            s
        }
        _ => n.to_string(),
    };
    if format.starts_with("upper") { text.to_uppercase() } else { text }
}

#[derive(Default)]
struct Paragraph {
    text: String,
    style: String,
    heading: Option<usize>,
    list: Option<String>,
    level: Option<usize>,
}

/// Rows of cells.
type Table = Vec<Vec<String>>;

#[derive(Default)]
struct WordReader {
    styles: Styles,
    lists: Lists,
    out: String,
    after_list_item: bool,
    /// The mark of the footnote whose text comes next.
    footnote: String,
    /// Text boxes put paragraphs into paragraphs, and cells hold tables.
    paragraphs: Vec<Paragraph>,
    tables: Vec<Table>,
    /// How many columns each open cell spans.
    spans: Vec<usize>,
}

impl WordReader {
    fn read(&mut self, xml: &str) {
        let (mut in_text, mut in_settings) = (false, false);
        let mut skipping: Option<(&str, usize)> = None;
        for e in XmlReader::new(xml) {
            if let Some((name, depth)) = &mut skipping {
                match e {
                    Xml::Open(n, _) if n == *name => *depth += 1,
                    Xml::Close(n) if n == *name => *depth -= 1,
                    _ => {}
                }
                if *depth == 0 {
                    skipping = None;
                }
                continue;
            }
            match e {
                // Text that was deleted or moved away, old settings, and a second copy for old programs.
                Xml::Open(name @ ("del" | "moveFrom" | "pPrChange" | "Fallback"), _) => skipping = Some((name, 1)),
                Xml::Open("p", _) => self.paragraphs.push(Paragraph::default()),
                Xml::Close("p") => {
                    if let Some(p) = self.paragraphs.pop() {
                        self.end_paragraph(p);
                    }
                }
                Xml::Open("tbl", _) => self.tables.push(Vec::new()),
                Xml::Open("tr", _) => self.tables.last_mut().into_iter().for_each(|t| t.push(Vec::new())),
                Xml::Open("tc", _) => {
                    self.spans.push(1);
                    self.tables.last_mut().and_then(|t| t.last_mut()).into_iter().for_each(|r| r.push(String::new()));
                }
                // A cell over several columns: the ones after it stay under their headings. Word has at most 63.
                Xml::Open("gridSpan", a) => self.spans.last_mut().into_iter().for_each(|s| *s = number(a, "val").unwrap_or(1).clamp(1, 63)),
                Xml::Close("tc") => {
                    let span = self.spans.pop().unwrap_or(1);
                    if let Some(row) = self.tables.last_mut().and_then(|t| t.last_mut()) {
                        row.resize(row.len() + span - 1, String::new());
                    }
                }
                // An emoji, which newer Word writes this way, with a copy for old programs that is skipped.
                Xml::Open("symEx", a) => {
                    let c = attr(a, "char").and_then(|c| u32::from_str_radix(&c, 16).ok()).and_then(char::from_u32);
                    self.paragraphs.last_mut().into_iter().zip(c).for_each(|(p, c)| p.text.push(c));
                }
                Xml::Close("tbl") => {
                    if let Some(t) = self.tables.pop() {
                        self.end_table(t);
                    }
                }
                Xml::Open("footnote", a) => self.footnote = format!("[^{}]: ", attr(a, "id").unwrap_or_default()),
                Xml::Open("endnote", a) => self.footnote = format!("[^e{}]: ", attr(a, "id").unwrap_or_default()),
                Xml::Open("pPr", _) => in_settings = true,
                Xml::Close("pPr") => in_settings = false,
                Xml::Open("t", _) => in_text = true,
                Xml::Close("t") => in_text = false,
                e => {
                    let Some(p) = self.paragraphs.last_mut() else { continue };
                    match e {
                        Xml::Text(t) if in_text => p.text.push_str(&t),
                        Xml::Open("pStyle", a) => p.style = attr(a, "val").unwrap_or_default(),
                        Xml::Open("outlineLvl", a) => p.heading = number(a, "val").map(outline),
                        Xml::Open("numId", a) => p.list = attr(a, "val"),
                        Xml::Open("ilvl", a) => p.level = number(a, "val"),
                        Xml::Open("tab", _) if !in_settings => p.text.push('\t'), // else a tab stop
                        Xml::Open("br" | "cr", _) => p.text.push('\n'),
                        Xml::Open("noBreakHyphen", _) => p.text.push('-'),
                        Xml::Open("sym", a) => p.text.extend(symbol(&attr(a, "font").unwrap_or_default(), &attr(a, "char").unwrap_or_default())),
                        Xml::Open("footnoteReference", a) => p.text.push_str(&format!("[^{}]", attr(a, "id").unwrap_or_default())),
                        Xml::Open("endnoteReference", a) => p.text.push_str(&format!("[^e{}]", attr(a, "id").unwrap_or_default())),
                        _ => {}
                    }
                }
            }
            if self.out.len() > MAX_CHARS * 4 {
                break; // more than what is kept
            }
        }
        // A damaged file can end anywhere: keep what is there.
        while let Some(p) = self.paragraphs.pop() {
            self.end_paragraph(p);
        }
        while let Some(t) = self.tables.pop() {
            self.end_table(t);
        }
    }

    fn end_paragraph(&mut self, p: Paragraph) {
        let text = p.text.trim();
        if text.is_empty() {
            return;
        }
        let heading = p.heading.or_else(|| self.styles.find(&p.style, |s| s.heading)).unwrap_or(0);
        let list = p.list.or_else(|| self.styles.find(&p.style, |s| s.list.clone()));
        let level = p.level.or_else(|| self.styles.find(&p.style, |s| s.list.as_ref().map(|_| s.level))).unwrap_or(0);
        let mark = list.and_then(|l| self.lists.next(&l, level)).map(|m| m + " ").unwrap_or_default();
        let is_item = heading == 0 && !mark.is_empty();
        let mut line = std::mem::take(&mut self.footnote);
        if heading > 0 {
            line.push_str(&"#".repeat(heading.min(6)));
            line.push(' ');
        } else if is_item {
            line.push_str(&"  ".repeat(level.min(LEVELS)));
        }
        line.push_str(&mark);
        line.push_str(text);
        self.add(&line, is_item);
    }

    /// Add a paragraph or a table to the table cell it is in, or else to the text.
    fn add(&mut self, block: &str, is_item: bool) {
        if let Some(cell) = self.tables.last_mut().and_then(|t| t.last_mut()).and_then(|r| r.last_mut()) {
            if !cell.is_empty() {
                cell.push(' ');
            }
            cell.push_str(&block.split_whitespace().collect::<Vec<_>>().join(" "));
            return;
        }
        if !self.out.is_empty() {
            self.out.push_str(if is_item && self.after_list_item { "\n" } else { "\n\n" });
        }
        self.out.push_str(block);
        self.after_list_item = is_item;
    }

    fn end_table(&mut self, table: Table) {
        let columns = table.iter().map(Vec::len).max().unwrap_or(0);
        if table.iter().flatten().all(String::is_empty) {
            return;
        }
        // Inside a cell there is only one line.
        if !self.tables.is_empty() {
            let rows: Vec<String> = table.iter().map(|r| r.join(", ")).collect();
            return self.add(&rows.join("; "), false);
        }
        let mut lines = Vec::new();
        for (i, row) in table.iter().enumerate() {
            let mut line = String::from("|");
            for cell in row {
                line.push_str(&format!(" {} |", cell.replace('|', "\\|")));
            }
            // Merged cells leave rows shorter. No padding for a row that claims thousands of columns.
            line.push_str(&"  |".repeat((columns - row.len()).min(100)));
            lines.push(line);
            if i == 0 {
                lines.push(format!("|{}", "---|".repeat(columns.min(row.len() + 100))));
            }
        }
        self.add(&lines.join("\n"), false);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A .docx with this body and other parts, by name.
    pub fn docx(body: &str, parts: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let document = format!("<?xml version=\"1.0\"?><w:document xmlns:w=\"x\"><w:body>{body}</w:body></w:document>");
        for (name, text) in [("word/document.xml", document.as_str())].iter().chain(parts) {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn p(style: &str, text: &str) -> String {
        format!("<w:p><w:pPr><w:pStyle w:val=\"{style}\"/><w:tabs><w:tab w:val=\"left\"/></w:tabs></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>")
    }

    fn item(list: u32, level: u32, text: &str) -> String {
        format!("<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{level}\"/><w:numId w:val=\"{list}\"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>")
    }

    /// A PDF whose objects 1 and 2 are the catalog and the page tree.
    fn pdf_of(objects: &[Vec<u8>], trailer: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (i, o) in objects.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", out.len()));
            out.extend(format!("{} 0 obj\n", i + 1).bytes());
            out.extend(o);
            out.extend(b"\nendobj\n");
        }
        let end = format!("{xref}trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{}\n%%EOF\n", objects.len() + 1, out.len());
        out.extend(end.bytes());
        out
    }

    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        [format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(), data, b"\nendstream"].concat()
    }

    /// Pages with these content streams, a font F1 and a picture Im1 that is not a picture.
    pub fn pdf_pages(pages: &[&str], trailer: &str) -> Vec<u8> {
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 5 + i * 2)).collect();
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Count {} /Kids [{}] /MediaBox [0 0 600 800] /Resources << /Font << /F1 3 0 R >> /XObject << /Im1 4 0 R >> >> >>", pages.len(), kids.join(" ")).into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
            stream("/Type /XObject /Subtype /Image /Width 9 /Height 9 /BitsPerComponent 8 /ColorSpace /DeviceGray", b"BT ) ET (((( pixels"),
        ];
        for (i, content) in pages.iter().enumerate() {
            objects.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>", 6 + i * 2).into_bytes());
            objects.push(stream("", content.as_bytes()));
        }
        pdf_of(&objects, trailer)
    }

    fn words(lines: &[&str]) -> String {
        let shown: String = lines.iter().map(|l| format!("({l}) Tj 0 -14 Td ")).collect();
        format!("/Im1 Do BT /F1 12 Tf 50 700 Td {shown}ET")
    }

    fn error(bytes: &[u8]) -> String {
        extract_here(bytes).unwrap_err()
    }

    #[test]
    fn word_merged_cells_keep_their_columns_and_emoji_stay() {
        let cell = |span: &str, text: &str| format!("<w:tc><w:tcPr>{span}</w:tcPr><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>");
        let row = |cells: &[String]| format!("<w:tr>{}</w:tr>", cells.concat());
        let table = format!(
            "<w:tbl>{}{}</w:tbl>",
            row(&[cell("", "Name"), cell("<w:gridSpan w:val=\"2\"/>", "Sales"), cell("", "Total")]),
            row(&[cell("", "Ann"), cell("", "1"), cell("", "2"), cell("", "3")])
        );
        let smile = "<w:p><w:r><w:t>Hi </w:t><mc:AlternateContent><mc:Choice Requires=\"w16se\"><w16se:symEx w16se:font=\"Segoe UI Emoji\" w16se:char=\"1F60A\"/></mc:Choice><mc:Fallback><w:t>\u{1F60A}</w:t></mc:Fallback></mc:AlternateContent></w:r></w:p>";
        let text = extract_here(&docx(&format!("{table}{smile}"), &[])).unwrap().text;
        assert_eq!(text, "| Name | Sales |  | Total |\n|---|---|---|---|\n| Ann | 1 | 2 | 3 |\n\nHi \u{1F60A}");
    }

    #[test]
    fn word_headings_lists_and_tables_stay_readable() {
        let styles = r#"<w:styles><w:style w:styleId="berschrift1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
            <w:style w:styleId="Mine"><w:name w:val="Mine"/><w:basedOn w:val="berschrift1"/></w:style>
            <w:style w:styleId="TOC"><w:name w:val="TOC Heading"/><w:basedOn w:val="berschrift1"/><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:style>
            <w:style w:styleId="Loop"><w:name w:val="Loop"/><w:basedOn w:val="Loop"/></w:style>
            <w:style w:styleId="Dots"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr></w:style></w:styles>"#;
        let numbering = r#"<w:numbering><w:abstractNum w:abstractNumId="7"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="o"/></w:lvl></w:abstractNum>
            <w:abstractNum w:abstractNumId="8"><w:lvl w:ilvl="0"><w:start w:val="3"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>
            <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl></w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="7"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="8"/></w:num></w:numbering>"#;
        let notes = r#"<w:footnotes><w:footnote w:type="separator" w:id="0"><w:p/></w:footnote><w:footnote w:id="2"><w:p><w:r><w:t>By hand.</w:t></w:r></w:p></w:footnote></w:footnotes>"#;
        let cell = |t: &str| format!("<w:tc><w:p><w:r><w:t>{t}</w:t></w:r></w:p></w:tc>");
        let inner = format!("<w:tbl><w:tr>{}{}</w:tr></w:tbl>", cell("in"), cell("ner"));
        let body = [
            p("berschrift1", "Plan"), p("Mine", "Aims &amp; costs"), p("TOC", "Contents"), p("Loop", "Plain"),
            p("Dots", "one"), p("Dots", "two"),
            item(2, 0, "x"), item(2, 1, "y"), item(2, 1, "z"), item(2, 0, "w"), item(2, 1, "v"), item(0, 0, "no item"),
            format!("<w:tbl><w:tr>{}{}</w:tr><w:tr><w:tc><w:p><w:r><w:t>a|b</w:t></w:r></w:p>{inner}</w:tc></w:tr></w:tbl>", cell("Name"), cell("Sum")),
            r#"<w:p><w:r><w:t xml:space="preserve">Left </w:t></w:r><w:del><w:r><w:t>gone</w:t></w:r></w:del><w:r><w:t>right</w:t><w:tab/><w:t>tab</w:t><w:br/><w:t>line</w:t><w:footnoteReference w:id="2"/></w:r></w:p>"#.into(),
            r#"<w:p><w:r><mc:AlternateContent><mc:Choice><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></mc:Choice><mc:Fallback><w:p><w:r><w:t>Box</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent><w:t>around</w:t></w:r></w:p>"#.into(),
        ].concat();
        let doc = extract_here(&docx(&body, &[("word/styles.xml", styles), ("word/numbering.xml", numbering), ("word/footnotes.xml", notes)])).unwrap();
        assert_eq!(doc.note, None);
        assert_eq!(doc.text, "# Plan\n\n# Aims & costs\n\nContents\n\nPlain\n\n- one\n- two\n3. x\n  3.a) y\n  3.b) z\n4. w\n  4.a) v\n\nno item\n\n\
            | Name | Sum |\n|---|---|\n| a\\|b in, ner |  |\n\nLeft right\ttab\nline[^2]\n\nBox\n\naround\n\n[^2]: By hand.");
    }

    #[test]
    fn symbols_become_characters() {
        let body = r#"<w:p><w:r><w:sym w:font="Wingdings" w:char="F0FC"/><w:t xml:space="preserve"> paid, </w:t><w:sym w:font="Symbol" w:char="F0B3"/><w:t>5</w:t><w:sym w:font="Arial" w:char="2192"/><w:sym w:font="Webdings" w:char="F041"/></w:r></w:p>"#;
        assert_eq!(extract_here(&docx(body, &[])).unwrap().text, "✓ paid, ≥5→");
        assert_eq!((symbol("Wingdings", "F0FE"), symbol("Symbol", "F05A"), symbol("Symbol", "F0DE")), (Some('☑'), Some('Ζ'), Some('⇒')));
    }

    #[test]
    fn list_numbers() {
        let all: Vec<String> = [(1, "lowerLetter"), (28, "upperLetter"), (1994, "upperRoman"), (4, "lowerRoman"), (0, "lowerRoman"), (7, "decimal")].iter().map(|(n, f)| count(*n, f)).collect();
        assert_eq!(all, ["a", "BB", "MCMXCIV", "iv", "0", "7"]);
    }

    #[test]
    fn pdf_pages_with_text_pictures_and_errors() {
        let one = extract_here(&pdf_pages(&[&words(&["Hello there", "second line"])], "")).unwrap();
        assert_eq!((one.text.as_str(), one.note), ("Hello there\nsecond line", None));
        let mixed = extract_here(&pdf_pages(&[&words(&["First"]), "/Im1 Do", "BT /Missing 12 Tf (x) Tj ET", &words(&["Last"])], "")).unwrap();
        assert_eq!(mixed.text, "--- Page 1 ---\nFirst\n\n--- Page 4 ---\nLast");
        assert_eq!(mixed.note.unwrap(), "1 of 4 pages have no text (empty, or pictures); 1 of 4 pages could not be read completely");
        assert_eq!(error(&pdf_pages(&["/Im1 Do", ""], "")), NO_PDF_TEXT);
    }

    #[test]
    fn pdfs_with_a_password() {
        use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};
        let lock = |user: &str| {
            let mut doc = Document::load_mem(&pdf_pages(&[&words(&["Secret"])], "/ID [<0102030405060708> <0102030405060708>]")).unwrap();
            let state = EncryptionState::try_from(EncryptionVersion::V2 { document: &doc, owner_password: "owner", user_password: user, key_length: 128, permissions: Permissions::empty() }).unwrap();
            doc.encrypt(&state).unwrap();
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };
        assert_eq!(extract_here(&lock("")).unwrap().text, "Secret", "only printing is forbidden");
        assert_eq!(error(&lock("user")), LOCKED);
        assert_eq!(error(&pdf_pages(&[&words(&["Secret"])], "/Encrypt << /Filter /Standard /V 1 /R 2 >>")), PROTECTED);
        assert_eq!(error(&pdf_pages(&[&words(&["Secret"])], "/Encrypt 3 0 R")), PROTECTED);
    }

    #[test]
    fn other_and_damaged_files_get_a_clear_message() {
        let ole = |name: &str| [&[0xD0, 0xCF, 0x11, 0xE0][..], &[0; 600], &name.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()].concat();
        assert_eq!(error(&ole("WordDocument")), OLD_WORD);
        assert_eq!(error(&ole("EncryptedPackage")), LOCKED);
        assert!(error(b"hello").contains("not a PDF or Word"));
        let word = docx(&p("", "Hi"), &[]);
        assert_eq!(error(&word[..word.len() / 2]), DAMAGED_WORD);
        assert_eq!(error(&docx("<w:p/>", &[])), "there is no text in this Word file");
        let mut other = zip::ZipWriter::new(Cursor::new(Vec::new()));
        other.start_file("xl/workbook.xml", zip::write::SimpleFileOptions::default()).unwrap();
        assert!(error(&other.finish().unwrap().into_inner()).contains("not a Word"));
        assert_eq!(error(b"%PDF-1.4\nnothing more"), DAMAGED_PDF);
    }

    #[test]
    fn files_cut_or_changed_anywhere_never_crash() {
        for file in [pdf_pages(&[&words(&["Hello there"])], ""), docx(&(p("a", "Hi") + &item(1, 0, "x")), &[("word/styles.xml", "<w:style w:styleId='a'/>")])] {
            for at in (0..file.len()).step_by(7) {
                let _ = extract_here(&file[..at]);
                let mut changed = file.clone();
                changed[at] ^= 0x15;
                let _ = extract_here(&changed);
            }
        }
    }

    #[tokio::test]
    async fn sizes_are_limited() {
        assert!(extract(vec![0; MAX_BYTES + 1]).await.unwrap_err().contains("larger than 20 MB"));
        let bomb = docx(&" ".repeat(MAX_UNPACKED as usize), &[]);
        assert!(bomb.len() < MAX_BYTES);
        assert_eq!(extract(bomb).await.unwrap_err(), TOO_BIG_INSIDE);
        let long = extract(docx(&p("", &"é ".repeat(MAX_CHARS)), &[])).await.unwrap();
        assert!(long.note.unwrap().contains("first 500k characters"));
        assert!(long.text.chars().count() < MAX_CHARS + 100 && long.text.ends_with("only its start is included here.]"));
    }
}
