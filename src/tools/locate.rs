//! Where an edit belongs when its old text isn't in the file to the letter.
//!
//! Models copy the line numbers of Read along with the lines, or get the white space
//! wrong. When exactly one place in the file has the same lines, that is the one, and the
//! new text gets the indentation of the file. Otherwise the error shows the part of the
//! file that comes closest, so that the next try can be right.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

/// The part of a file that is replaced, in bytes, and by what.
#[derive(Debug, PartialEq)]
pub struct Place {
    pub start: usize,
    pub end: usize,
    pub new: String,
}

/// `old` and `new` without the line numbers of Read. None when `old` has none: a number
/// and a tab before every line, each one more than the last.
pub fn unnumbered(old: &str, new: &str) -> Option<(String, String)> {
    fn split(line: &str) -> Option<(usize, &str)> {
        let line = line.trim_start_matches(' ');
        let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let rest = &line[digits..];
        let rest = rest.strip_prefix(['\t', '→']).or(rest.trim().is_empty().then_some(""))?;
        Some((line[..digits].parse().ok()?, rest))
    }
    let mut last = None;
    for line in old.lines() {
        let (number, _) = split(line)?;
        if last.replace(number).is_some_and(|l| l + 1 != number) {
            return None;
        }
    }
    last?;
    let strip = |s: &str| s.split('\n').map(|l| split(l).map_or(l, |(_, rest)| rest)).collect::<Vec<_>>().join("\n");
    Some((strip(old), strip(new)))
}

struct Line<'a> {
    start: usize,
    /// Without the line end.
    text: &'a str,
}

fn lines(text: &str) -> Vec<Line<'_>> {
    let mut start = 0;
    let line = |l: &str| {
        start += l.len();
        start - l.len()
    };
    let starts: Vec<usize> = text.split_inclusive('\n').map(line).collect();
    text.lines().zip(starts).map(|(text, start)| Line { start, text }).collect()
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The only place in `text` that has the lines of `old`, whatever white space is around
/// them. None when there is no such place, or more than one, or when the lines are
/// indented in a way that doesn't tell how the new ones should be.
pub fn place(text: &str, old: &str, new: &str) -> Option<Place> {
    let wanted: Vec<&str> = old.lines().collect();
    if wanted.iter().all(|l| l.trim().is_empty()) {
        return None;
    }
    let file = lines(text);
    let same = |i: &usize| wanted.iter().zip(&file[*i..]).all(|(w, l)| w.trim() == l.text.trim());
    let mut found = (0..=file.len().checked_sub(wanted.len())?).filter(same);
    let first = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let here = &file[first..first + wanted.len()];
    let pairs: Vec<(&str, &str)> =
        wanted.iter().zip(here).filter(|(w, _)| !w.trim().is_empty()).map(|(w, l)| (indent(w), indent(l.text))).collect();
    // Models like to start a copy at the first letter: that line says nothing then.
    let bare = wanted[0].starts_with(|c: char| !c.is_whitespace()) && !pairs[0].1.is_empty();
    let (shift, own) = match Shift::of(&pairs) {
        Some(shift) => (shift, None),
        None if bare && pairs.len() > 1 => (Shift::of(&pairs[1..])?, Some(pairs[0].1)),
        None => return None,
    };
    let fitted: Vec<String> = new
        .lines()
        .enumerate()
        .map(|(i, l)| match own.filter(|_| i == 0 && indent(l).is_empty()) {
            Some(own) => Some(format!("{own}{l}")),
            None => shift.apply(l),
        })
        .collect::<Option<_>>()?;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut new_text = fitted.join(eol);
    let last = here.last()?;
    let mut end = last.start + last.text.len();
    if old.ends_with('\n') {
        // The line end belongs to the old text, if the file has one there.
        let after = file.get(first + wanted.len()).map_or(text.len(), |l| l.start);
        if after > end && new.ends_with('\n') {
            new_text.push_str(eol);
        }
        end = after;
    }
    Some(Place { start: here[0].start, end, new: new_text })
}

/// What to do to the indentation of the model to get that of the file.
#[derive(Debug, PartialEq)]
enum Shift<'a> {
    More(&'a str),
    Less(&'a str),
    /// The file has a tab for so many spaces, and so many tabs more.
    Tabs(usize, usize),
    /// The file has so many spaces for a tab, and so many spaces more.
    Spaces(usize, usize),
}

impl<'a> Shift<'a> {
    /// `pairs`: how the model indented a line, and how the file does. None when no one
    /// rule explains them all.
    fn of(pairs: &[(&'a str, &'a str)]) -> Option<Shift<'a>> {
        let &(old, file) = pairs.first()?;
        if let Some(more) = file.strip_suffix(old).filter(|m| pairs.iter().all(|(o, f)| f.strip_suffix(o) == Some(m))) {
            return Some(Shift::More(more));
        }
        if let Some(less) = old.strip_suffix(file).filter(|l| pairs.iter().all(|(o, f)| o.strip_suffix(f) == Some(l))) {
            return Some(Shift::Less(less));
        }
        let only = |c: char, old: bool| pairs.iter().all(|(o, f)| (if old { o } else { f }).chars().all(|x| x == c));
        // How many spaces a tab stands for: the width that leaves nothing over, if there is one.
        let width = |rest: &dyn Fn(usize, &(&str, &str)) -> Option<usize>| {
            let fits = |w: usize| {
                let base = rest(w, pairs.first()?)?;
                pairs.iter().all(|p| rest(w, p) == Some(base)).then_some((w, base))
            };
            let found: Vec<(usize, usize)> = [4, 2, 8, 3].into_iter().filter_map(fits).collect();
            found.iter().find(|(_, base)| *base == 0).or(found.first()).copied()
        };
        if only(' ', true) && only('\t', false) {
            let (w, base) = width(&|w, (o, f)| (o.len() % w == 0).then(|| f.len().checked_sub(o.len() / w)).flatten())?;
            return Some(Shift::Tabs(w, base));
        }
        if only('\t', true) && only(' ', false) {
            let (w, base) = width(&|w, (o, f)| f.len().checked_sub(o.len() * w))?;
            return Some(Shift::Spaces(w, base));
        }
        None
    }

    /// None when the line is indented in a way the rule says nothing about.
    fn apply(&self, line: &str) -> Option<String> {
        if line.trim().is_empty() {
            return Some(String::new());
        }
        let (own, rest) = line.split_at(indent(line).len());
        match *self {
            Shift::More(more) => Some(format!("{more}{line}")),
            Shift::Less(less) => line.strip_prefix(less).map(String::from),
            Shift::Tabs(w, base) => (own.chars().all(|c| c == ' ') && own.len() % w == 0).then(|| "\t".repeat(base + own.len() / w) + rest),
            Shift::Spaces(w, base) => own.chars().all(|c| c == '\t').then(|| " ".repeat(base + own.len() * w) + rest),
        }
    }
}

/// Lines shown with an error.
const SHOWN: usize = 40;

/// What helps when the old text is nowhere: that the change was made already, or the part
/// of the file that comes closest.
pub fn hint(text: &str, old: &str, new: &str) -> String {
    let unix = |s: &str| s.replace("\r\n", "\n");
    let (text, new) = (&unix(text), &unix(new));
    if new.trim().chars().count() >= 12 {
        if let Some(at) = text.find(new.trim()) {
            return format!("But new_string is there already, at line {}: this change seems to be made.", text[..at].matches('\n').count() + 1);
        }
    }
    let Some((from, to)) = closest(text, old) else {
        return "Nothing in the file is like it. Read the file again and copy the text exactly, including white space.".into();
    };
    let shown: Vec<String> =
        text.lines().enumerate().take(to).skip(from).take(SHOWN).map(|(i, l)| format!("{:>6}\t{}", i + 1, super::fs::short(l))).collect();
    format!("The closest part of the file is:\n{}\nCopy old_string from there exactly, without the line numbers.", shown.join("\n"))
}

/// The lines (from, up to) that are most like those of `old`.
fn closest(text: &str, old: &str) -> Option<(usize, usize)> {
    let file: Vec<&str> = text.lines().map(str::trim).collect();
    let wanted: Vec<&str> = old.lines().map(str::trim).collect();
    let around = |from: isize| {
        let end = from + wanted.len() as isize;
        ((from - 1).max(0) as usize, ((end + 1).max(1) as usize).min(file.len()))
    };
    // Lines that are the same vote for where the text starts. A lone bracket says nothing.
    let telling = |l: &str| l.chars().filter(|c| c.is_alphanumeric()).count() >= 5;
    let mut at: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, l) in file.iter().enumerate().filter(|(_, l)| telling(l)) {
        at.entry(l).or_default().push(i);
    }
    let mut votes: HashMap<isize, usize> = HashMap::new();
    for (j, l) in wanted.iter().enumerate().take(200) {
        for i in at.get(l).into_iter().flatten().take(50) {
            *votes.entry(*i as isize - j as isize).or_default() += 1;
        }
    }
    if let Some((from, _)) = votes.into_iter().max_by_key(|(from, n)| (*n, Reverse(*from))) {
        return Some(around(from));
    }
    // No line is the same: look for the one that shares most words with the longest.
    fn words(l: &str) -> HashSet<&str> {
        l.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| w.len() > 1).collect()
    }
    let (j, longest) = wanted.iter().enumerate().max_by_key(|(_, l)| l.len())?;
    let want = words(longest);
    let alike = |l: &str| {
        let have = words(l);
        200 * want.intersection(&have).count() / (want.len() + have.len()).max(1)
    };
    let (alike, i) = file.iter().take(50_000).enumerate().map(|(i, l)| (alike(l), i)).max_by_key(|(n, i)| (*n, Reverse(*i)))?;
    (want.len() > 1 && alike >= 50).then(|| around(i as isize - j as isize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edited(text: &str, old: &str, new: &str) -> Option<String> {
        place(text, old, new).map(|p| format!("{}{}{}", &text[..p.start], p.new, &text[p.end..]))
    }

    #[test]
    fn line_numbers_are_taken_off() {
        let numbered = "    41\tfn a() {\n    42\t    b();\n    43\t\n    44\t}";
        assert_eq!(unnumbered(numbered, "    41\tfn a() {\n    c();\n    44\t}").unwrap(), ("fn a() {\n    b();\n\n}".into(), "fn a() {\n    c();\n}".into()));
        assert_eq!(unnumbered("7→x", "y").unwrap(), ("x".into(), "y".into()));
        // A table of numbers is not a listing.
        for old in ["12\tfoo\n30\tbar", "fn a() {\n    42\tb", "1. one\n2. two", "12", ""] {
            assert_eq!(unnumbered(old, "x").map(|(o, _)| o), if old == "12" { Some(String::new()) } else { None }, "{old}");
        }
    }

    #[test]
    fn the_new_text_gets_the_indentation_of_the_file() {
        let py = "class A:\n    def f(self):\n        if x:\n            return 1\n        return 2\n";
        // Too little, too much, and a line deeper than any of the old ones.
        assert_eq!(edited(py, "if x:\n    return 1", "if x:\n    if y:\n        return 3\n    return 1").unwrap(),
            "class A:\n    def f(self):\n        if x:\n            if y:\n                return 3\n            return 1\n        return 2\n");
        assert_eq!(edited(py, "                if x:\n                    return 1\n", "                if z:\n                    return 1\n").unwrap(), py.replace("x:", "z:"));
        // The first line without its indentation, the others with theirs but for a space at the end.
        assert_eq!(edited("  a {\n    b; \n  }\n", "a {\n    b;\n  }", "a {\n    c;\n  }").unwrap(), "  a {\n    c;\n  }\n");
        // Spaces for tabs, and tabs for spaces.
        assert_eq!(edited("\tif (a) {\n\t\tb();\n\t}\n", "    if (a) {\n        b();\n    }", "    if (a) {\n        if (c) {\n            b();\n        }\n    }").unwrap(),
            "\tif (a) {\n\t\tif (c) {\n\t\t\tb();\n\t\t}\n\t}\n");
        assert_eq!(edited("  if (a) {\n    b();\n  }\n", "\tif (a) {\n\t\tb();\n\t}", "\tif (a) {\n\t\tc();\n\t}").unwrap(), "  if (a) {\n    c();\n  }\n");
    }

    #[test]
    fn line_ends_stay_as_they_are() {
        assert_eq!(edited("a \r\n  b\r\nc\r\n", "a\nb\n", "x\ny\n"), None, "a and b are indented by different rules");
        assert_eq!(edited("  a \r\n  b\r\nc\r\n", "a\nb\n", "x\ny\n").unwrap(), "  x\r\n  y\r\nc\r\n");
        assert_eq!(edited("  a \r\n  b\r\nc\r\n", "a\nb", "x\n\ny").unwrap(), "  x\r\n\r\n  y\r\nc\r\n");
        assert_eq!(edited("  a \n  b", "a\nb\n", "x\n").unwrap(), "  x");
        assert_eq!(edited("  a \n  b\nc", "a\nb\n", "").unwrap(), "c");
    }

    #[test]
    fn only_one_place_that_is_certain_counts() {
        assert_eq!(edited("  a;\n  b;\nx\n    a;\n    b;\n", "a;\nb;", "c;"), None, "twice");
        assert_eq!(edited("  a;\n  b;\n", "a;\nc;", "d;"), None, "other words");
        assert_eq!(edited("  a;\n", "a;\nb;\nc;", "d;"), None, "longer than the file");
        assert_eq!(edited("  a;\n\n", "\n", "d;"), None, "nothing but white space");
        assert_eq!(edited("  a:\n   b\n     c\n", "a:\n  b\n  c", "a:\n  d"), None, "no one rule");
        assert_eq!(edited("a:\n  b\n", "    a:\n      b", "  c"), None, "the new line has less than is taken away");
        assert_eq!(edited("\ta;\n", "    a; ", "    a;\n      b;"), None, "half a tab");
    }

    #[test]
    fn an_error_shows_the_closest_part() {
        let text: String = (1..=100).map(|i| format!("fn number_{i}() {{\n    call({i});\n}}\n")).collect();
        let near = hint(&text, "fn number_50() {\n    call(51);\n}", "fn number_50() {}");
        assert!(near.contains("   148\tfn number_50() {\n   149\t    call(50);") && near.lines().count() < 9, "{near}");
        // Not one line is the same.
        let near = hint("let total = price * count;\nlet x = 1;\n", "const total = price * amount;", "y");
        assert!(near.contains("     1\tlet total = price * count;"), "{near}");
        assert!(hint("one\ntwo\n", "something else entirely", "y").contains("Nothing in the file"));
        assert!(hint("", "a", "b").contains("Nothing in the file"));
        let done = hint("a\nlet total = 2;\n", "let total = 1;", "let total = 2;");
        assert!(done.contains("already, at line 2"), "{done}");
        // A long text doesn't fill the context.
        let old: String = text.replace("call", "dial");
        assert!(hint(&text, &old, "y").lines().count() < SHOWN + 5);
    }
}
