//! Is a file still in order after an edit?
//!
//! A missing bracket shows only when something reads the file, often much later, and then
//! small models look for the cause in the wrong place. So a file is checked as soon as it
//! is written: JSON and TOML here, JavaScript and Python by their own programs, if they are
//! installed. Those only read it, nothing in it runs.

use super::fs;
use serde::de::IgnoredAny;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// More than that is data.
const MOST: u64 = 2 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(5);
/// How much of an error the model gets.
const SHOWN: usize = 1_500;

#[derive(Clone, Copy)]
enum Kind {
    Json,
    Toml,
    /// JavaScript: with import and export, without them, or one of the two.
    Module,
    Script,
    Either,
    Python,
}

/// A file that is about to be written, and what it says until then.
pub struct Checked {
    path: PathBuf,
    kind: Kind,
    before: Option<String>,
}

fn text(path: &Path) -> Option<String> {
    let small = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MOST);
    let text = fs::decode(&std::fs::read(path).ok().filter(|_| small)?)?.text;
    Some(text.trim_start_matches('\u{feff}').to_string()).filter(|t| !t.trim().is_empty())
}

impl Checked {
    /// None for a file that nobody here can check.
    pub fn new(path: &Path) -> Option<Checked> {
        let kind = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "json" => Kind::Json,
            "toml" => Kind::Toml,
            "mjs" => Kind::Module,
            "cjs" => Kind::Script,
            "js" => Kind::Either,
            "py" => Kind::Python,
            _ => return None,
        };
        Some(Checked { path: path.to_path_buf(), kind, before: text(path) })
    }

    /// What to tell the model when the file is broken now, and wasn't before.
    pub async fn note(&self) -> Option<String> {
        let error = self.kind.error(&text(&self.path)?).await?;
        match &self.before {
            // It was broken already, or it is written in a way that the check doesn't know.
            Some(before) if self.kind.error(before).await.is_some() => return None,
            // JSX, which many projects have in .js files.
            None if error.contains("Unexpected token '<'") => return None,
            _ => {}
        }
        let since = if self.before.is_some() { " now, which it didn't have before" } else { "" };
        Some(format!("\n\n[This file has a syntax error{since}. If your next edit doesn't complete it, fix it first:]\n{}", super::clip(error.trim_end(), SHOWN)))
    }
}

impl Kind {
    /// What is wrong with `text`. None when nothing is, or when nobody can tell.
    async fn error(self, text: &str) -> Option<String> {
        match self {
            Kind::Json => json(text),
            Kind::Toml => toml::from_str::<toml::Table>(text).err().map(|e| e.to_string()),
            Kind::Module => javascript(text, "module").await,
            Kind::Script => javascript(text, "commonjs").await,
            Kind::Either => {
                let module = text.lines().any(|l| l.starts_with("import ") || l.starts_with("export "));
                let (likely, other) = if module { ("module", "commonjs") } else { ("commonjs", "module") };
                let error = javascript(text, likely).await?;
                javascript(text, other).await?;
                Some(error)
            }
            Kind::Python => python(text).await,
        }
    }
}

fn json(text: &str) -> Option<String> {
    let error = serde_json::from_str::<IgnoredAny>(text).err()?;
    serde_json::from_str::<IgnoredAny>(&relaxed(text)).err()?;
    let line = text.lines().nth(error.line().saturating_sub(1)).unwrap_or("");
    Some(format!("{error}\n{:>6}\t{}", error.line(), fs::short(line)))
}

/// Without comments and the comma after the last item: many programs allow them in their
/// settings.
fn relaxed(text: &str) -> String {
    let (mut out, mut rest, mut quoted) = (String::with_capacity(text.len()), text, false);
    while let Some(c) = rest.chars().next() {
        let skip = match c {
            '/' if !quoted && rest.starts_with("//") => rest.find('\n').unwrap_or(rest.len()),
            '/' if !quoted && rest.starts_with("/*") => rest.find("*/").map_or(rest.len(), |end| end + 2),
            _ => 0,
        };
        if skip > 0 {
            rest = &rest[skip..];
            continue;
        }
        let mut end = c.len_utf8();
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => end += rest[1..].chars().next().map_or(0, char::len_utf8),
            '}' | ']' if !quoted && out.trim_end().ends_with(',') => out.truncate(out.trim_end().len() - 1),
            _ => {}
        }
        out.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    out
}

async fn javascript(text: &str, kind: &str) -> Option<String> {
    let said = refused("node", &[&format!("--input-type={kind}"), "--check", "-"], text).await?;
    // Between warnings and the calls inside Node: the line, and what is wrong with it.
    let error = said.find("SyntaxError: ")?;
    let end = said[error..].find('\n').map_or(said.len(), |n| error + n);
    let start = said[..error].rfind("[stdin]:").unwrap_or(error);
    Some(said[start..end].replacen("[stdin]:", "line ", 1))
}

async fn python(text: &str) -> Option<String> {
    const CHECK: &str = "import sys\n\
        try: compile(sys.stdin.buffer.read(), '', 'exec', 0x400, True)\n\
        except SyntaxError as e: sys.exit(f'line {e.lineno}: {type(e).__name__}: {e.msg}\\n{e.text or str()}')";
    let program = if cfg!(windows) { "python" } else { "python3" };
    // -I: nothing of the project is loaded. On Windows the name can stand for the shop,
    // which says something else.
    refused(program, &["-I", "-S", "-W", "ignore", "-c", CHECK], text).await.filter(|said| said.starts_with("line "))
}

/// What a program says about `text` when it doesn't take it.
async fn refused(program: &str, args: &[&str], text: &str) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
    // Not in the project's folder, which can have settings that run something.
    command.args(args).current_dir(std::env::temp_dir()).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().ok()?;
    let (mut stdin, text) = (child.stdin.take()?, text.to_string());
    tokio::spawn(async move { stdin.write_all(text.as_bytes()).await });
    let out = tokio::time::timeout(PATIENCE, child.wait_with_output()).await.ok()?.ok()?;
    (!out.status.success()).then(|| String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is said when `name` changes from `before` to `after`.
    async fn said(name: &str, before: &str, after: &str) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("noesys-test-syntax-{}-{name}-{}", std::process::id(), before.len() * 1000 + after.len()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        if !before.is_empty() {
            std::fs::write(&path, before).unwrap();
        }
        let checked = Checked::new(&path);
        std::fs::write(&path, after).unwrap();
        let note = match checked {
            Some(c) => c.note().await,
            None => None,
        };
        let _ = std::fs::remove_dir_all(dir);
        note
    }

    #[tokio::test]
    async fn a_file_that_an_edit_breaks_is_noticed() {
        let note = said("a.json", "{\"a\": 1}", "{\n  \"a\": 1\n  \"b\": 2\n}").await.expect("a note");
        assert!(note.contains("which it didn't have before") && note.contains("line 3") && note.ends_with("     3\t  \"b\": 2"), "{note}");
        let note = said("a.toml", "", "a = [1\nb = 2").await.expect("a note");
        assert!(note.contains("has a syntax error. If") && note.contains("line "), "{note}");
        for (name, before, after) in [
            ("a.json", "{\"a\": 1}", "{\"a\": 2}"),
            ("a.toml", "", "a = 1"),
            // Settings with comments
            ("tsconfig.json", "", "{\n  // \"a\"\n  \"b\": \"http://x\", /* c */\n  \"d\": [1, 2,],\n}"),
            // Broken before
            ("a.json", "{{ name }}", "{{ title }}"),
            ("a.txt", "", "{"),
            ("a.json", "", ""),
        ] {
            assert_eq!(said(name, before, after).await, None, "{name}: {after}");
        }
    }

    fn there(program: &str) -> bool {
        std::process::Command::new(program).arg("--version").output().is_ok_and(|o| o.status.success())
    }

    #[tokio::test]
    async fn javascript_is_checked_by_node() {
        if !there("node") {
            return eprintln!("not checked: there is no Node here");
        }
        let (good, bad) = ("import a from 'b';\nexport const x = { a: 1 };\n", "import a from 'b';\nexport const x = { a: 1;\n");
        for name in ["a.mjs", "a.js"] {
            let note = said(name, good, bad).await.unwrap_or_else(|| panic!("{name}"));
            assert!(note.contains("]\nline 2\nexport const x = { a: 1;\n") && note.ends_with("SyntaxError: Unexpected token ';'"), "{note}");
        }
        let note = said("a.cjs", "", "module.exports = (;\n").await.expect("a note");
        assert!(note.contains("SyntaxError"), "{note}");
        for (name, before, after) in [
            ("a.js", "", good),
            // Only allowed outside of a module
            ("a.js", "", "with (Math) { module.exports = floor(010); }\n"),
            ("a.js", "", "const x = await fetch('y');\n"),
            // JSX
            ("a.js", "", "export const A = () => <div>hi</div>;\n"),
            ("a.js", "const a = <p/>;\n", "const a = <p>;\n"),
        ] {
            assert_eq!(said(name, before, after).await, None, "{after}");
        }
    }

    #[tokio::test]
    async fn python_is_checked_by_itself() {
        if !there(if cfg!(windows) { "python" } else { "python3" }) {
            return eprintln!("not checked: there is no Python here");
        }
        let note = said("a.py", "def f():\n    pass\n", "def f(:\n    pass\n").await.expect("a note");
        assert!(note.contains("]\nline 1: SyntaxError: ") && note.contains("def f(:"), "{note}");
        let note = said("a.py", "", "def f():\npass\n").await.expect("a note");
        assert!(note.contains("line 2: IndentationError"), "{note}");
        assert_eq!(said("a.py", "", "import nowhere\nprint(f'{nowhere!r}')\n").await, None);
    }
}
