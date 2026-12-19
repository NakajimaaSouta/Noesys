//! What changed between two versions of a text, as a unified diff.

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

pub fn diff(old: &str, new: &str) -> Diff {
    let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let lines = compare(&old, &new);
    let count = |kind| lines.iter().filter(|(k, _)| *k == kind).count();
    let (added, removed) = (count('+'), count('-'));

    let mut text = Vec::new();
    let (mut at, mut old_no, mut new_no) = (0, 1, 1);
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
        text.push(format!("@@ -{old_no} +{new_no} @@"));
        for (k, l) in &lines[start..end] {
            text.push(format!("{k}{l}"));
            old_no += usize::from(*k != '+');
            new_no += usize::from(*k != '-');
        }
        at = end;
    }
    if text.len() > MAX_LINES {
        text.truncate(MAX_LINES);
        text.push("@@ … the rest is not shown @@".into());
    }
    Diff { added, removed, text: text.join("\n") }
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
}
