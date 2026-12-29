//! Commands written for bash, in Windows PowerShell 5.1.
//!
//! It is the one shell that every Windows has, and models know it badly: `npm ci && npm
//! test` is a syntax error there, `2>/dev/null` a file that can't be opened, and
//! `CI=1 npm test` a program called "CI=1". Each has only one possible meaning, so it is
//! put into words that this shell knows. Only what could never work is touched; whatever is
//! hard to read stays as it is, and PowerShell says what is wrong with it.

use regex::Regex;
use std::borrow::Cow;
use std::sync::LazyLock;

/// Windows PowerShell calls a program that wrote to stderr a failure once that output is
/// redirected, whatever its exit code (see `real_result`).
const WENT: &str = "function Test-NoesysOk($ok) { $ok -or (($Error | Select-Object -First 1 -ExpandProperty FullyQualifiedErrorId) -like 'NativeCommandError*' -and $LASTEXITCODE -eq 0) }\n";

/// `command` as Windows PowerShell can run it.
pub fn translate(command: &str) -> Cow<'_, str> {
    let mut t = Translator { chars: command.chars().collect(), at: 0, changed: false, chained: false };
    match t.statements(None) {
        Some(out) if t.changed => Cow::Owned(if t.chained { format!("{WENT}{out}") } else { out }),
        _ => Cow::Borrowed(command),
    }
}

struct Translator {
    chars: Vec<char>,
    at: usize,
    changed: bool,
    chained: bool,
}

/// The commands of a chain, each with the operator in front of it.
type Chain = Vec<(&'static str, String)>;

impl Translator {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn starts(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(i, c)| self.peek(i) == Some(c))
    }

    fn take(&mut self, n: usize, out: &mut String) {
        let end = (self.at + n).min(self.chars.len());
        out.extend(&self.chars[self.at..end]);
        self.at = end;
    }

    /// Statements up to `close`, which is not taken. None: hard to read, leave it alone.
    fn statements(&mut self, close: Option<char>) -> Option<String> {
        let mut out = String::new();
        let mut chain: Chain = Vec::new();
        let (mut op, mut cur) = ("", String::new());
        loop {
            let c = self.peek(0);
            if c.is_none() || c == close || matches!(c, Some(';' | '\n')) {
                // "a &&" goes on in the next line.
                if c == Some('\n') && !op.is_empty() && cur.trim().is_empty() {
                    self.at += 1;
                    continue;
                }
                let last = self.environment(&std::mem::take(&mut cur));
                self.finish(&mut out, std::mem::take(&mut chain), std::mem::take(&mut op), last)?;
                match c {
                    Some(';' | '\n') if c != close => self.take(1, &mut out),
                    _ => return (c == close).then_some(out),
                }
                continue;
            }
            if self.starts("&&") || self.starts("||") {
                if cur.trim().is_empty() {
                    return None;
                }
                let command = self.environment(&std::mem::take(&mut cur));
                chain.push((op, command));
                op = if self.starts("&&") { "&&" } else { "||" };
                self.at += 2;
                continue;
            }
            self.next(&mut cur, true)?;
        }
    }

    /// Take what comes next: a character, or a whole text, comment or bracket.
    /// `list`: statements can stand here, not only one.
    fn next(&mut self, out: &mut String, list: bool) -> Option<()> {
        let word_starts = out.chars().last().is_none_or(|c| c.is_whitespace() || "{}();|".contains(c));
        match self.peek(0)? {
            // What follows means something else then.
            '-' if self.starts("--%") && word_starts => return None,
            '`' => self.take(2, out),
            '@' if matches!((self.peek(1), self.peek(2)), (Some('"' | '\''), Some('\r' | '\n'))) => self.here_string(out)?,
            q @ ('"' | '\'') => self.string(q, out)?,
            '#' if word_starts => {
                while self.peek(0).is_some_and(|c| c != '\n') {
                    self.take(1, out);
                }
            }
            '<' if self.peek(1) == Some('#') => {
                while !self.starts("#>") {
                    self.peek(0)?;
                    self.take(1, out);
                }
                self.take(2, out);
            }
            // ${name} and @{key = value} hold no commands.
            '{' if out.ends_with(['$', '@']) => self.bracket('}', out)?,
            '{' => {
                self.take(1, out);
                let inner = self.statements(Some('}'))?;
                out.push_str(&inner);
                self.take(1, out);
            }
            '(' if out.ends_with(['$', '@']) => {
                self.take(1, out);
                let inner = self.statements(Some(')'))?;
                out.push_str(&inner);
                self.take(1, out);
            }
            '(' => self.bracket(')', out)?,
            ')' | '}' if list => return None,
            '&' if self.starts("&>") => {
                self.at += 1;
                out.push('*');
                self.changed = true;
            }
            c @ ('>' | '<') => {
                let from = self.at;
                self.at += if self.starts(">>") { 2 } else { 1 };
                while self.peek(0) == Some(' ') {
                    self.at += 1;
                }
                let nowhere = self.starts("/dev/null") && self.peek(9).is_none_or(|c| c.is_whitespace() || ";|&)}".contains(c));
                if nowhere {
                    self.at += 9;
                    self.changed = true;
                    if c == '>' {
                        out.push_str(">$null");
                    }
                } else {
                    // As it is, up to where the file's name starts.
                    out.extend(&self.chars[from..self.at]);
                }
            }
            _ => self.take(1, out),
        }
        Some(())
    }

    /// A bracket with one expression in it, up to where `close` closes it.
    fn bracket(&mut self, close: char, out: &mut String) -> Option<()> {
        self.take(1, out);
        while self.peek(0)? != close {
            if self.starts("&&") || self.starts("||") || matches!(self.peek(0), Some(')' | '}')) {
                return None;
            }
            self.next(out, false)?;
        }
        self.take(1, out);
        Some(())
    }

    fn string(&mut self, quote: char, out: &mut String) -> Option<()> {
        self.take(1, out);
        loop {
            match self.peek(0)? {
                '`' if quote == '"' => self.take(2, out),
                '$' if quote == '"' && self.peek(1) == Some('(') => {
                    self.take(1, out);
                    self.bracket(')', out)?;
                }
                c if c == quote && self.peek(1) == Some(quote) => self.take(2, out),
                c => {
                    self.take(1, out);
                    if c == quote {
                        return Some(());
                    }
                }
            }
        }
    }

    /// @" … "@, which ends at the start of a line.
    fn here_string(&mut self, out: &mut String) -> Option<()> {
        let end = format!("\n{}@", self.peek(1)?);
        self.take(2, out);
        while !self.starts(&end) {
            self.peek(0)?;
            self.take(1, out);
        }
        self.take(3, out);
        Some(())
    }

    /// `NAME=value command` and `export NAME=value`. Only values without anything that
    /// bash would work out.
    fn environment(&mut self, command: &str) -> String {
        static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"^\s*(export\s+)?([A-Za-z_]\w*)=("[^"$`]*"|'[^']*'|[^\s"'$`;|&(){}<>,]*)(?:\s+|$)"#).expect("valid pattern")
        });
        let (mut rest, mut set, mut export) = (command, String::new(), false);
        while let Some(m) = ASSIGN.captures(rest) {
            let value = &m[3];
            let value = if value.starts_with(['"', '\'']) { &value[1..value.len() - 1] } else { value }.replace('\'', "''");
            set.push_str(&format!("$env:{}='{value}'; ", &m[2]));
            export |= m.get(1).is_some();
            rest = &rest[m[0].len()..];
        }
        if set.is_empty() || rest.is_empty() && !export {
            return command.into();
        }
        self.changed = true;
        set + rest
    }

    /// Write out a chain whose last command is `last`; without any other it is just that.
    fn finish(&mut self, out: &mut String, mut chain: Chain, op: &'static str, last: String) -> Option<()> {
        if chain.is_empty() {
            out.push_str(&last);
            return Some(());
        }
        if last.trim().is_empty() {
            return None;
        }
        chain.push((op, last));
        (self.changed, self.chained) = (true, true);
        for (op, command) in chain {
            // On a line of its own: the command can end with a comment.
            let run = format!("{}\n$noesysOk = Test-NoesysOk $?", command.trim());
            match op {
                "&&" => out.push_str(&format!("if ($noesysOk) {{ {run} }}\n")),
                "||" => out.push_str(&format!("if (-not $noesysOk) {{ {run} }}\n")),
                _ => out.push_str(&format!("{run}\n")),
            }
        }
        out.push_str("if (-not $noesysOk) { Write-Error . -ErrorAction SilentlyContinue }");
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without what every chain has.
    fn short(command: &str) -> String {
        translate(command)
            .replace(WENT, "")
            .replace("\n$noesysOk = Test-NoesysOk $?", "")
            .replace("\nif (-not $noesysOk) { Write-Error . -ErrorAction SilentlyContinue }", "")
            .replace("$noesysOk", "ok")
    }

    #[test]
    fn chains_become_conditions() {
        for (bash, powershell) in [
            ("a && b", "a\nif (ok) { b }"),
            ("a || b", "a\nif (-not ok) { b }"),
            ("a && b || c -x | d", "a\nif (ok) { b }\nif (-not ok) { c -x | d }"),
            ("cd x &&\n  a; b && c", "cd x\nif (ok) { a };b\nif (ok) { c }"),
            ("a 2>&1 && b", "a 2>&1\nif (ok) { b }"),
            ("if ($x) { a && b } else { c }", "if ($x) {a\nif (ok) { b }} else { c }"),
            ("$x = $(a && b)", "$x = $(a\nif (ok) { b })"),
            ("a && b # c && d", "a\nif (ok) { b # c && d }"),
        ] {
            assert_eq!(short(bash), powershell, "{bash}");
        }
    }

    #[test]
    fn places_to_nowhere_and_variables_in_front() {
        for (bash, powershell) in [
            ("a 2>/dev/null", "a 2>$null"),
            ("a > /dev/null 2>&1; b", "a >$null 2>&1; b"),
            ("a &>/dev/null", "a *>$null"),
            ("a < /dev/null", "a "),
            ("CI=1 npm test", "$env:CI='1'; npm test"),
            ("A=1 B=\"x y\" c && D= e", "$env:A='1'; $env:B='x y'; c\nif (ok) { $env:D=''; e }"),
            ("export A=1", "$env:A='1'; "),
            ("A=\"it's 'b'\" c", "$env:A='it''s ''b'''; c"),
        ] {
            assert_eq!(short(bash), powershell, "{bash}");
        }
    }

    #[test]
    fn what_works_or_is_not_clear_stays() {
        for command in [
            "npm test",
            "git commit -m 'a && b' -m \"c || d `\" && e\" # f && g",
            "echo \"$(git log --format=\"%h && %s\")\"",
            "Get-Item a | Where-Object { $_.Name -eq 'x' } > out.txt",
            "a 2>$null; b > /dev/nullable",
            "@'\na && b\n'@ | Set-Content x",
            "@\"\n'a && \"b\n\"@ | node -",
            "$h = @{ A=1; B='&&' }; ${a&&b} = 1",
            "<# a && b #> c",
            "& \"C:\\a b\\c.exe\" --x",
            "A=1",
            "A=$B c",
            "cmd --% a && b",
            // Broken, so PowerShell shall say so.
            "&& a",
            "a &&",
            "(a && b)",
            "a && 'b",
            "a && b }",
            "if (a) { b && c",
            "",
        ] {
            assert_eq!(translate(command), command);
        }
    }
}
