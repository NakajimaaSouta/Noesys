//! What changed between two versions of a text, as a unified diff.

use std::ops::Range;

/// Lines shown around a change.
const CONTEXT: usize = 3;
/// Above this many cells, comparing line by line takes too long: then the whole
/// changed part counts as removed and added.
const MAX_CELLS: usize = 4_000_000;
/// The text of a longer diff is cut; its counts stay right.
const MAX_LINES: usize = 4000;

pub struct Diff {
    pub added: usize,
    pub removed: usize,
    /// Lines that start with ' ', '-' or '+', under "@@" headers.
    pub text: String,
}

type Line<'a> = (char, &'a str);

/// Every line of both versions, in order: ' ' in both, '-' old, '+' new.
fn compare<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Line<'a>> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (a, b) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let mut out: Vec<Line> = old[..start].iter().map(|l| (' ', *l)).collect();
    let width = b.len() + 1;
    let (mut i, mut j) = (0, 0);
    if (a.len() + 1).saturating_mul(width) <= MAX_CELLS {
        // common[i][j]: the most lines that a[i..] and b[j..] can share, in order.
        let mut common = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                common[i * width + j] = match a[i] == b[j] {
                    true => common[(i + 1) * width + j + 1] + 1,
                    false => common[(i + 1) * width + j].max(common[i * width + j + 1]),
                };
            }
        }
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                out.push((' ', a[i]));
                (i, j) = (i + 1, j + 1);
            } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
                out.push(('-', a[i]));
                i += 1;
            } else {
                out.push(('+', b[j]));
                j += 1;
            }
        }
    }
    out.extend(a[i..].iter().map(|l| ('-', *l)));
    out.extend(b[j..].iter().map(|l| ('+', *l)));
    out.extend(old[old.len() - end..].iter().map(|l| (' ', *l)));
    out
}

/// One part of a diff: the lines from its first change to its last.
pub struct Hunk {
    /// Which lines, counted from 0, it takes the place of, and which it puts there.
    pub old: Range<usize>,
    pub new: Range<usize>,
    /// Its lines and those around it, under an "@@" header.
    pub text: Vec<String>,
}

/// The parts of a diff, and how many lines were added and removed.
pub fn hunks(old: &str, new: &str) -> (Vec<Hunk>, usize, usize) {
    let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let lines = compare(&old, &new);
    let count = |kind| lines.iter().filter(|(k, _)| *k == kind).count();
    let mut out = Vec::new();
    let (mut at, mut old_no, mut new_no) = (0, 0, 0);
    while let Some(next) = lines[at..].iter().position(|(k, _)| *k != ' ').map(|n| at + n) {
        let start = next.saturating_sub(CONTEXT).max(at);
        (old_no, new_no) = (old_no + start - at, new_no + start - at);
        // The part goes on until enough unchanged lines follow a change.
        let (mut end, mut last) = (next, next);
        while end < lines.len() && end - last <= 2 * CONTEXT {
            if lines[end].0 != ' ' {
                last = end;
            }
            end += 1;
        }
        let end = (last + 1 + CONTEXT).min(lines.len());
        let mut text = vec![format!("@@ -{} +{} @@", old_no + 1, new_no + 1)];
        let before = next - start;
        let (mut hunk_old, mut hunk_new) = (old_no + before..0, new_no + before..0);
        for (i, (k, l)) in lines[start..end].iter().enumerate() {
            text.push(format!("{k}{l}"));
            old_no += usize::from(*k != '+');
            new_no += usize::from(*k != '-');
            if start + i == last {
                (hunk_old.end, hunk_new.end) = (old_no, new_no);
            }
        }
        out.push(Hunk { old: hunk_old, new: hunk_new, text });
        at = end;
    }
    (out, count('+'), count('-'))
}

/// The text of one part or of a whole file, cut when it is too long to show.
pub fn shown(mut lines: Vec<String>) -> String {
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        lines.push("@@ … the rest is not shown @@".into());
    }
    lines.join("\n")
}

pub fn diff(old: &str, new: &str) -> Diff {
    let (hunks, added, removed) = hunks(old, new);
    Diff { added, removed, text: shown(hunks.into_iter().flat_map(|h| h.text).collect()) }
}

/// `text`, with the lines `with` of `from` in place of its lines `at`. They get the line
/// endings that `text` has.
pub fn splice(text: &str, at: Range<usize>, from: &str, with: Range<usize>) -> String {
    let crlf = text.matches("\r\n").count();
    let ending = match text.matches('\n').count() {
        0 => None,
        n if n == crlf => Some("\r\n"),
        _ if crlf == 0 => Some("\n"),
        _ => None, // mixed
    };
    let (lines, put): (Vec<&str>, Vec<&str>) = (text.split_inclusive('\n').collect(), from.split_inclusive('\n').collect());
    let at_the_end = at.end == lines.len() && with.end == put.len();
    let mut out = String::with_capacity(text.len());
    let mut add = |line: &str, own: bool| {
        // The last line of a file may end without one; now something follows it.
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(ending.unwrap_or("\n"));
        }
        match (line.strip_suffix('\n'), ending) {
            (Some(l), Some(e)) if !own => {
                out.push_str(l.strip_suffix('\r').unwrap_or(l));
                out.push_str(e);
            }
            _ => out.push_str(line),
        }
    };
    lines[..at.start].iter().for_each(|l| add(l, true));
    put[with].iter().for_each(|l| add(l, false));
    lines[at.end..].iter().for_each(|l| add(l, true));
    // The last line of `from` may have no ending, and then neither has the one that is last now.
    if at_the_end && !from.ends_with('\n') {
        let own = out.strip_suffix('\n').map_or(out.len(), |l| l.strip_suffix('\r').unwrap_or(l).len());
        out.truncate(own);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_changes_with_the_lines_around_them() {
        let old: Vec<String> = (1..=30).map(|n| n.to_string()).collect();
        let mut new = old.clone();
        new[4] = "five".into();
        new.insert(20, "extra".into());
        let d = diff(&old.join("\n"), &new.join("\n"));
        assert_eq!((d.added, d.removed), (2, 1));
        assert_eq!(d.text, "@@ -2 +2 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n@@ -18 +18 @@\n 18\n 19\n 20\n+extra\n 21\n 22\n 23");
    }

    #[test]
    fn new_empty_and_equal_texts() {
        let d = diff("", "a\nb\n");
        assert_eq!((d.added, d.removed, d.text.as_str()), (2, 0, "@@ -1 +1 @@\n+a\n+b"));
        let d = diff("a\nb", "");
        assert_eq!((d.added, d.removed), (0, 2));
        // Only the line endings differ.
        let d = diff("a\r\nb\r\n", "a\nb\n");
        assert_eq!((d.added, d.removed, d.text.as_str()), (0, 0, ""));
    }

    #[test]
    fn huge_changes_stay_quick() {
        let text = |c: &str| (0..5000).map(|n| format!("{c}{n}")).collect::<Vec<_>>().join("\n");
        let d = diff(&text("a"), &text("b"));
        assert_eq!((d.added, d.removed), (5000, 5000));
        assert_eq!(d.text.lines().count(), MAX_LINES + 1);
    }

    #[test]
    fn each_part_can_be_taken_over_alone() {
        let old = "a\nb\nc\n1\n2\n3\n4\n5\n6\n7\nx\ny\nz";
        let new = "A\nb\nC\n1\n2\n3\n4\n5\n6\n7\ny\nz\nend\n";
        let (parts, added, removed) = hunks(old, new);
        assert_eq!((parts.len(), added, removed), (2, 3, 3));
        // Put back in `new`, or taken over into `old`: either way the other part stays.
        let back = |i: usize| splice(new, parts[i].new.clone(), old, parts[i].old.clone());
        let over = |i: usize| splice(old, parts[i].old.clone(), new, parts[i].new.clone());
        assert_eq!(back(0), "a\nb\nc\n1\n2\n3\n4\n5\n6\n7\ny\nz\nend\n");
        assert_eq!(back(1), "A\nb\nC\n1\n2\n3\n4\n5\n6\n7\nx\ny\nz");
        assert_eq!(over(0), "A\nb\nC\n1\n2\n3\n4\n5\n6\n7\nx\ny\nz");
        assert_eq!(over(1), "a\nb\nc\n1\n2\n3\n4\n5\n6\n7\ny\nz\nend\n");
        // Windows' line ends stay, and lines don't run into each other.
        assert_eq!(splice("a\r\nb\r\n", 1..2, "x\ny\n", 0..2), "a\r\nx\r\ny\r\n");
        assert_eq!(splice("a\nb", 2..2, "c", 0..1), "a\nb\nc");
        assert_eq!((splice("A\nb\nc", 2..3, "a\nb", 2..2), splice("A\r\nb\r\nc\r\n", 2..3, "a\r\nb", 2..2)), ("A\nb".into(), "A\r\nb".into()));
        assert_eq!((splice("", 0..0, "c\r\n", 0..1), splice("a", 0..1, "", 0..0)), ("c\r\n".into(), String::new()));
    }

    #[test]
    fn taking_over_every_part_gives_the_new_text() {
        // Made-up texts of few different lines, so that there is much to mix up.
        let mut seed = 7u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % n
        };
        for _ in 0..300 {
            let mut text = |len: u32| (0..next(len)).map(|_| format!("{}\n", next(5))).collect::<String>();
            let (old, new) = (text(40), text(40));
            let (mut forth, mut back) = (old.clone(), new.clone());
            for h in hunks(&old, &new).0.iter().rev() {
                forth = splice(&forth, h.old.clone(), &new, h.new.clone());
                back = splice(&back, h.new.clone(), &old, h.old.clone());
            }
            assert_eq!((forth, back), (new, old));
        }
    }
}
