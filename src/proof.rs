//! Proof: what shows that a reply's changes work.
//!
//! The model's word is not evidence. While a reply runs, Noesys notes the test,
//! build and lint commands that really ran and what the changed files looked like
//! at that moment. When the reply ends it compares that with what the reply says,
//! and looks for tests that were removed, skipped or rewritten. On request it
//! runs the tests in a copy of the folder, with and without the change: tests
//! that pass either way say nothing about it.

use crate::config::plain_path;
use crate::permissions::real_path;
use crate::tools::{self, clip};
use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Test,
    Build,
    Lint,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    /// It succeeded without running a single test.
    Empty,
    Timeout,
    /// A pipe or a later command hid the exit code, and the output doesn't tell.
    Unclear,
}

/// A check the reply ran.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    /// The check itself, without what only shapes its output.
    pub command: String,
    pub kind: Kind,
    pub result: Outcome,
    /// Tests that passed, when the output says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// Files were changed after it.
    #[serde(default)]
    pub stale: bool,
    /// The command changed files itself (a formatter, for example).
    #[serde(default)]
    pub changed_files: bool,
}

/// Something the reply says that the evidence does not show.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub said: String,
    pub why: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Fails without the change, passes with it.
    Proven,
    /// Passes either way.
    Same,
    /// Doesn't fail without the change, but new tests were taken away with it.
    Mixed,
    /// Only tests were changed: there is nothing to take away.
    Tests,
    /// Doesn't pass in the copy, even with the change.
    Broken,
    Unclear,
}

/// The tests with and without the change.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comparison {
    pub command: String,
    pub verdict: Verdict,
    pub with: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub without: Option<Outcome>,
    /// The output that explains the verdict.
    pub output: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Proof {
    pub runs: Vec<Run>,
    pub warnings: Vec<String>,
    pub claims: Vec<Claim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Comparison>,
}

/// A file before and after the reply; None when it didn't exist.
pub struct Change {
    pub path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("valid pattern")
}

// ---------------------------------------------------------------- commands

/// The commands of a line, each with the separator that follows it.
fn split(line: &str) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    let (mut cur, mut quote, mut rest) = (String::new(), None, line);
    while let Some(c) = rest.chars().next() {
        let sep = match quote {
            Some(_) => None,
            None => ["&&", "||", "|", ";", "\n"].into_iter().find(|s| rest.starts_with(s)),
        };
        if let Some(s) = sep {
            out.push((std::mem::take(&mut cur), s));
            rest = &rest[s.len()..];
            continue;
        }
        match quote {
            Some(q) if q == c => quote = None,
            None if c == '"' || c == '\'' => quote = Some(c),
            _ => {}
        }
        cur.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.push((cur, ""));
    out.retain(|(s, _)| !s.trim().is_empty());
    out.into_iter().map(|(s, sep)| (s.trim().to_string(), sep)).collect()
}

/// "C:\x\npm.cmd" -> "npm"
fn program(token: &str) -> String {
    let name = token.rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
    [".exe", ".cmd", ".bat"].iter().find_map(|e| name.strip_suffix(e)).unwrap_or(&name).to_string()
}

/// A script of the project, by its name: "test:unit", "run_tests.py", "build".
fn named(name: &str) -> Option<Kind> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"[^a-z0-9]+"));
    let name = name.to_ascii_lowercase();
    let has = |list: &[&str]| WORDS.split(&name).any(|w| list.contains(&w));
    if has(&["test", "tests", "spec", "specs", "e2e", "pytest", "unittest"]) {
        Some(Kind::Test)
    } else if has(&["build", "compile", "typecheck", "tsc"]) {
        Some(Kind::Build)
    } else if has(&["lint", "check", "eslint"]) {
        Some(Kind::Lint)
    } else {
        None
    }
}

/// Is this one command a check, and of what kind?
fn kind(segment: &str) -> Option<Kind> {
    static ASSIGN: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\$\w+\s*=\s*|\w+=\S*\s+)"));
    let mut s = segment.trim_start_matches(['(', '{', ' ']).trim_end_matches([')', '}', ' ']);
    while let Some(m) = ASSIGN.find(s) {
        s = &s[m.end()..];
    }
    let tokens: Vec<&str> = s.split_whitespace().map(|t| t.trim_matches(['"', '\''])).collect();
    let mut t = tokens.as_slice();
    // Only asks about the tool or the tests.
    if t.iter().any(|a| ["--help", "-h", "--version", "--list", "--collect-only", "--listTests"].contains(a)) {
        return None;
    }
    loop {
        let (a, b) = (program(t.first()?), t.get(1).copied().unwrap_or(""));
        t = match (a.as_str(), b) {
            ("&" | "time" | "env" | "sudo", _) => &t[1..],
            ("npx" | "bunx" | "pnpx", _) => {
                let mut rest = &t[1..];
                while let Some(flag) = rest.first().filter(|f| f.starts_with('-')) {
                    let value = ["-p", "--package"].contains(flag);
                    rest = rest.get(if value { 2 } else { 1 }..)?;
                }
                rest
            }
            ("pnpm" | "npm" | "yarn", "exec" | "dlx") | ("uv" | "poetry" | "pipenv" | "pdm" | "hatch", "run") | ("bundle", "exec") => &t[2..],
            ("python" | "python3" | "py", "-m") => &t[2..],
            _ => break,
        };
    }
    let name = program(t[0]);
    // Options whose value comes as a word of its own, before the task's name.
    let valued: &[&str] = match name.as_str() {
        "npm" => &["--prefix", "-w", "--workspace"],
        "pnpm" => &["--filter", "-F", "-C", "--dir"],
        "yarn" | "bun" => &["--cwd", "--filter"],
        "make" | "nmake" => &["-C", "-f"],
        "go" => &["-C"],
        "cargo" => &["--manifest-path", "--config"],
        _ => &[],
    };
    let (mut args, mut value) = (Vec::new(), false);
    for &a in &t[1..] {
        if !std::mem::replace(&mut value, valued.contains(&a)) && !a.starts_with(['-', '+']) {
            args.push(a);
        }
    }
    // "yarn workspace web test"
    if name == "yarn" && args.first() == Some(&"workspace") {
        args.drain(..args.len().min(2));
    }
    let first = args.first().copied().unwrap_or("");
    let has = |flag: &str| t.contains(&flag);
    // Django's tests, run through python or by themselves.
    if matches!(name.as_str(), "python" | "python3" | "py" | "manage.py") && t.windows(2).any(|w| program(w[0]) == "manage.py" && w[1] == "test") {
        return Some(Kind::Test);
    }
    match name.as_str() {
        "cargo" => match first {
            "test" | "t" | "nextest" if has("--no-run") => Some(Kind::Build),
            "test" | "t" | "nextest" => Some(Kind::Test),
            "build" | "b" | "check" | "c" => Some(Kind::Build),
            "clippy" | "fmt" => Some(Kind::Lint),
            _ => None,
        },
        "go" => match first {
            "test" => Some(Kind::Test),
            "build" => Some(Kind::Build),
            "vet" => Some(Kind::Lint),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" | "bun" => match first {
            "t" => Some(Kind::Test),
            "run" | "run-script" => named(args.get(1)?),
            "test" | "build" | "lint" => named(first),
            // A test tool of the project, run by its name.
            "jest" | "vitest" | "mocha" | "ava" if name != "npm" => Some(Kind::Test),
            "playwright" | "cypress" if name != "npm" => args.get(1).is_some_and(|a| ["test", "run"].contains(a)).then_some(Kind::Test),
            _ if name != "npm" && !["add", "install", "remove", "x", "why", "info"].contains(&first) => named(first),
            _ => None,
        },
        "deno" | "dotnet" | "swift" | "flutter" | "dart" | "mix" | "rails" | "rake" | "zig" => match first {
            "test" => Some(Kind::Test),
            "build" | "compile" | "check" => Some(Kind::Build),
            "lint" | "analyze" => Some(Kind::Lint),
            "task" => named(args.get(1)?),
            _ => None,
        },
        "make" | "just" | "task" | "nmake" => if first.is_empty() { Some(Kind::Build) } else { named(first) },
        "mvn" | "mvnw" | "gradle" | "gradlew" => {
            let any = |list: &[&str]| args.iter().any(|a| list.contains(&a.rsplit(':').next().unwrap_or(a)));
            // Told to leave the tests out, it only builds.
            let skipped = t.iter().any(|a| matches!(*a, "-DskipTests" | "-DskipTests=true" | "-Dmaven.test.skip=true"))
                || t.windows(2).any(|w| matches!(w[0], "-x" | "--exclude-task") && w[1].rsplit(':').next() == Some("test"));
            if skipped {
                any(&["test", "verify", "check", "install", "build", "compile", "package", "assemble"]).then_some(Kind::Build)
            } else if any(&["test", "verify", "check", "install"]) {
                Some(Kind::Test)
            } else {
                any(&["build", "compile", "package", "assemble"]).then_some(if name.starts_with('g') && any(&["build"]) { Kind::Test } else { Kind::Build })
            }
        }
        "pytest" | "py.test" | "unittest" | "tox" | "nox" | "jest" | "vitest" | "mocha" | "ava" | "rspec" | "phpunit" | "pest" | "ctest" => Some(Kind::Test),
        "playwright" | "cypress" => ["test", "run"].contains(&first).then_some(Kind::Test),
        "node" if has("--test") => Some(Kind::Test),
        "tsc" | "vue-tsc" | "msbuild" | "cmake" => Some(Kind::Build),
        "eslint" | "ruff" | "mypy" | "pyright" | "flake8" | "pylint" | "biome" | "golangci-lint" | "rubocop" => Some(Kind::Lint),
        "node" | "python" | "python3" | "py" | "bash" | "sh" | "pwsh" | "powershell" | "ruby" | "php" | "tsx" | "ts-node"
            if !has("-c") && !has("-e") && !has("-Command") =>
        {
            // The first file is the script; a folder called tests says as much as a name.
            let script = args.iter().find(|a| a.contains('.'))?;
            is_test_path(Path::new(&script.replace('\\', "/"))).then_some(Kind::Test).or_else(|| named(script))
        }
        // A script of the project, run directly.
        _ if t[0].starts_with('.') || name.ends_with(".ps1") || name.ends_with(".sh") => named(&name),
        _ => None,
    }
}

/// A check inside a command line.
#[derive(Debug)]
struct Check {
    kind: Kind,
    command: String,
    /// Can the line's exit code be read as the check's, when it is 0 / when it isn't?
    zero: bool,
    nonzero: bool,
}

/// The checks a command line runs.
fn checks(line: &str, windows: bool) -> Vec<Check> {
    static REDIRECT: LazyLock<Regex> = LazyLock::new(|| re(r"\s*(?:[\d*]|&)?>{1,2}\s*(?:&\d|/dev/null|\$null|nul\b)"));
    static SHAPES_OUTPUT: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)^(?:select(?:-object|-string)?|out-(?:string|host|file|null)|tee(?:-object)?|where(?:-object)?|foreach-object|sls|%|\?)(?:\s|$)"));
    let parts = split(line);
    let mut before = Vec::new(); // what the check needs to run again
    let mut out = Vec::new();
    for (i, (text, _)) in parts.iter().enumerate() {
        let lower = text.to_ascii_lowercase();
        if ["cd ", "set-location ", "push-location ", "pushd ", "$env:", "export ", ". ", "source "].iter().any(|p| lower.starts_with(p)) {
            before.push(text.as_str());
            continue;
        }
        let Some(kind) = kind(text) else { continue };
        // Follow the exit code to the end of the line.
        let (mut zero, mut nonzero) = (true, true);
        for j in i..parts.len() {
            let next = parts.get(j + 1).map(|p| p.0.as_str()).unwrap_or("");
            match parts[j].1 {
                "" => break,
                ";" | "\n" if next.is_empty() || next.eq_ignore_ascii_case("exit $LASTEXITCODE") => break,
                // A later command may be the one that failed.
                "&&" => nonzero = false,
                // PowerShell passes a failure on through its own filters, bash doesn't.
                "|" if windows && SHAPES_OUTPUT.is_match(next) => {}
                _ => (zero, nonzero) = (false, false),
            }
        }
        // Windows PowerShell calls any output on stderr a failure when it is redirected.
        if windows && line.contains(">&1") {
            nonzero = false;
        }
        let command = REDIRECT.replace_all(text, "").trim_matches(['(', '{', ')', '}', ' ']).to_string();
        let command = before.iter().copied().chain([command.as_str()]).collect::<Vec<_>>().join("; ");
        out.push(Check { kind, command, zero, nonzero });
    }
    out
}

/// Does this command line run a test, a build or a linter?
pub fn is_check(line: &str) -> bool {
    !checks(line, cfg!(windows)).is_empty()
}

/// How many tests passed, when the output says so.
fn passed_tests(output: &str) -> Option<u32> {
    static COUNT: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?mi)\b(\d+) (?:tests? )?pass(?:ed|ing)\b|^(?:\W|ℹ)*pass (\d+)\s*$|^Ran (\d+) tests?\b|\bPassed:\s+(\d+)|^OK \((\d+) tests?|\b(\d+) examples?, 0 failures")
    });
    static NONE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)no tests? (?:ran|found|collected|to run|files?)|collected 0 items"));
    // Go says it per package: one without tests doesn't mean that none ran.
    static GO_RAN: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^ok\s+\S+\s+(?:\(cached\)|[\d.]+s)(?:\s+coverage:[^\[\n]*)?\s*$"));
    let counts: Vec<u32> =
        COUNT.captures_iter(output).filter_map(|c| c.iter().skip(1).flatten().next()?.as_str().parse().ok()).collect();
    // Jest counts test suites too, on a line of their own above the tests.
    static SUITES: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*(?:Test Suites|Test Files):?\s.*?\b(\d+) passed"));
    let suites: u32 = SUITES.captures_iter(output).filter_map(|c| c[1].parse::<u32>().ok()).fold(0, u32::saturating_add);
    if counts.is_empty() {
        return (NONE.is_match(output) && !GO_RAN.is_match(output)).then_some(0);
    }
    Some(counts.into_iter().fold(0, u32::saturating_add).saturating_sub(suites))
}

fn judge(c: &Check, code: i32, output: &str) -> (Outcome, Option<u32>) {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b\[[0-9;?]*[A-Za-z]"));
    static FAIL: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?m)\b[1-9]\d* (?:tests? |examples?, )?(?:failed|failing|failures?|errors?)\b|^test result: FAILED|^(?:--- )?FAIL(?:ED)?\b|^not ok\b|^(?:\W|ℹ)*fail [1-9]|^Failed!|^error(?:\[\w+\])?:|\berror TS\d+")
    });
    static PASS: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^test result: ok|^ok\s+\S|^OK\b|^Passed!|\bBUILD SUCCESS"));
    // Printed before the tests run, so it only speaks for a build.
    static BUILT: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*Finished `|^Build succeeded"));
    let output = ANSI.replace_all(output, "");
    let count = if c.kind == Kind::Test { passed_tests(&output) } else { None };
    let result = match code {
        0 if c.zero => Outcome::Passed,
        1.. | ..=-1 if c.nonzero => Outcome::Failed,
        _ if FAIL.is_match(&output) => Outcome::Failed,
        _ if PASS.is_match(&output) || count.is_some() || c.kind != Kind::Test && BUILT.is_match(&output) => Outcome::Passed,
        _ => Outcome::Unclear,
    };
    match (result, count) {
        (Outcome::Passed, Some(0)) => (Outcome::Empty, None),
        (Outcome::Passed, n) => (result, n),
        _ => (result, None),
    }
}

/// What a command line that just ran shows. `code` is None when it timed out.
pub fn runs(line: &str, code: Option<i32>, output: &str) -> Vec<Run> {
    let judged = checks(line, cfg!(windows)).into_iter().map(|c| {
        let (result, count) = code.map_or((Outcome::Timeout, None), |code| judge(&c, code, output));
        Run { command: clip(&c.command, 500), kind: c.kind, result, count, stale: false, changed_files: false }
    });
    judged.collect()
}

// ---------------------------------------------------------------- tests in the changes

/// Is this file there for the tests only?
fn is_test_path(path: &Path) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:test|tests|conftest)[_.\-]|[_.\-](?:test|tests|spec)\.|^(?:test|tests)$"));
    static CAMEL: LazyLock<Regex> = LazyLock::new(|| re(r"[a-z0-9](?:Test|Tests|Spec)\.\w+$"));
    const DIRS: [&str; 10] = ["test", "tests", "__tests__", "spec", "specs", "e2e", "fixtures", "testdata", "__snapshots__", "__mocks__"];
    let mut parts: Vec<String> = path.components().filter(|c| matches!(c, Component::Normal(_))).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let name = parts.pop().unwrap_or_default();
    NAME.is_match(&name.to_ascii_lowercase()) || CAMEL.is_match(&name) || parts.iter().any(|p| DIRS.contains(&p.to_ascii_lowercase().as_str()))
}

/// Nothing a test could show: prose and pictures.
fn is_prose(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ["md", "txt", "rst", "adoc", "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "pdf"].contains(&ext.as_str())
}

/// The part of a file that holds tests; "" when there is none.
fn test_code<'a>(path: &Path, content: &'a Option<Vec<u8>>) -> &'a str {
    let text = content.as_deref().and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("");
    if is_test_path(path) {
        return text;
    }
    // Rust keeps unit tests next to the code.
    match path.extension().is_some_and(|e| e == "rs") {
        true => text.find("#[cfg(test)]").map_or("", |i| &text[i..]),
        false => "",
    }
}

/// Split a Rust file that ends with its test module: the code, and the module ("" when
/// there is none). None when they can't be told apart for certain.
fn split_rust(text: &str) -> Option<(&str, &str)> {
    static MODULE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^#\[cfg\(test\)\]\s*\r?\nmod \w+ \{"));
    if !text.contains("#[cfg(test)]") {
        return Some((text, ""));
    }
    let at = MODULE.find(text)?.start();
    let (code, module) = text.split_at(at);
    // Its closing brace is the only one at the start of a line, and ends the file.
    let closed = module.trim_end().ends_with("\n}") && module.lines().filter(|l| l.starts_with('}')).count() == 1;
    (closed && !code.contains("#[cfg(test)]")).then_some((code, module))
}

/// The file as it was before the reply, with the tests as they are now. None when
/// that needs no mixing, or can't be done.
fn old_code_new_tests(path: &Path, c: &Change) -> Option<Vec<u8>> {
    if path.extension().is_none_or(|e| e != "rs") {
        return None;
    }
    let (before, after) = (std::str::from_utf8(c.before.as_deref()?).ok()?, std::str::from_utf8(c.after.as_deref()?).ok()?);
    let ((code, _), (_, tests)) = (split_rust(before)?, split_rust(after)?);
    Some(format!("{}\n\n{tests}", code.trim_end()).into_bytes())
}

#[derive(Default)]
struct Tests<'a> {
    tests: usize,
    skipped: usize,
    /// How often each line with an assertion occurs.
    asserts: BTreeMap<&'a str, usize>,
}

impl<'a> Tests<'a> {
    fn add(&mut self, code: &'a str) {
        static TEST: LazyLock<Regex> = LazyLock::new(|| {
            re(r"(?m)^\s*#\[(?:\w+::)*(?:test|rstest)\b|^\s*(?:async\s+)?def\s+test_|(?:^|[^.\w$])(?:it|test)(?:\.(?:only|each|concurrent|skip|todo|fixme))?\s*\(|(?:^|[^.\w$])x(?:it|test)\s*\(|^func\s+Test\w*\(|^\s*@(?:Parameterized)?Test\b|^\s*\[(?:Fact|Theory|Test|TestMethod|TestCase)\b")
        });
        static SKIP: LazyLock<Regex> = LazyLock::new(|| {
            re(r"(?m)#\[ignore|@(?:pytest\.mark|unittest)\.(?:skip|xfail|expectedFailure)|\bpytest\.skip\(|(?:^|[^.\w$])(?:it|test|describe)\.(?:skip|todo|fixme|only)\b|(?:^|[^.\w$])x(?:it|test|describe)\s*\(|\bt\.Skip\w*\(|^\s*@(?:Disabled|Ignore)\b|^\s*\[Ignore|,\s*Skip\s*=")
        });
        static ASSERT: LazyLock<Regex> =
            LazyLock::new(|| re(r"\b(?:debug_)?assert\w*\b|\bexpect\s*\(|\.should\b|\b(?:deepEqual|strictEqual|equal)\s*\(|\bt\.(?:Error|Fatal)"));
        self.tests += TEST.find_iter(code).count();
        self.skipped += SKIP.find_iter(code).count();
        // An import of the assertions is not one.
        for l in code.lines().map(str::trim).filter(|l| ASSERT.is_match(l) && !["import ", "use ", "from ", "const "].iter().any(|p| l.starts_with(p))) {
            *self.asserts.entry(l).or_default() += 1;
        }
    }
}

/// Ways to turn tests green without fixing anything. All files together, so that
/// moving a test is fine.
fn test_warnings(changes: &[Change]) -> Vec<String> {
    let (mut old, mut new) = (Tests::default(), Tests::default());
    for c in changes {
        old.add(test_code(&c.path, &c.before));
        new.add(test_code(&c.path, &c.after));
    }
    let gone: usize = old.asserts.iter().map(|(l, n)| n.saturating_sub(new.asserts.get(l).copied().unwrap_or(0))).sum();
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let were = |n: usize| if n == 1 { "was" } else { "were" };
    let mut out = Vec::new();
    if let n @ 1.. = old.tests.saturating_sub(new.tests) {
        out.push(format!("{n} test{} {} removed", s(n), were(n)));
    }
    if let n @ 1.. = new.skipped.saturating_sub(old.skipped) {
        out.push(format!("{n} more test{} or group{} {} marked to skip, or to run alone", s(n), s(n), were(n)));
    }
    if gone > 0 {
        out.push(format!("{gone} existing assertion{} {} changed or removed", s(gone), were(gone)));
    }
    out
}

// ---------------------------------------------------------------- claims

/// The sentences of a reply that say tests pass or that it builds.
fn claims(said: &str) -> Vec<(Kind, String)> {
    static NOTHING: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:0|no|zero) (?:tests? )?(?:fail\w*|errors?|warnings?)\b"));
    static HEDGE: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)\b(?:not|no|never|cannot|should|would|could|might|may|will|if|once|until|when|whether|unless|before|ensure|make sure|verify|confirm|please|run|fail\w*|unable|want|to see)\b|n['’]t\b|\?")
    });
    static TEST: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)\btests?\b.{0,40}?\b(?:pass(?:es|ed|ing)?|succeed(?:s|ed)?|green)\b|\bpass(?:es|ed|ing)? (?:all|every|\d+)(?: \w+)? tests?\b|\b\d+ (?:tests? )?passed\b")
    });
    static BUILD: LazyLock<Regex> = LazyLock::new(|| {
        // "clean" and "fine" also describe what was built, so only little may stand before them.
        re(r"(?i)\b(?:builds?|built|compiles?|compiled|compilation)\b(?:.{0,20}?\b(?:success\w*|succeed(?:s|ed)?|pass(?:es|ed)|without (?:errors|warnings))\b|(?:\s+(?:is|was|now|also|still|just|again|and|runs?|completed?|completes|finish(?:ed|es)|type-?checks|lints))*\s+(?:clean(?:ly)?|fine)\b)")
    });
    let mut out: Vec<(Kind, String)> = Vec::new();
    let mut code = false;
    for line in said.lines() {
        if line.trim_start().starts_with("```") {
            code = !code;
            continue;
        }
        if code {
            continue;
        }
        for sentence in line.split_inclusive(['.', '!', '?', ';']) {
            let plain = sentence.replace(['*', '`', '_'], "");
            let plain = plain.trim().trim_start_matches(['-', '#', '>', ' ', '✅', '✓', '|']).trim();
            let bare = NOTHING.replace_all(plain, "");
            if HEDGE.is_match(&bare) {
                continue;
            }
            for (kind, pattern) in [(Kind::Test, &*TEST), (Kind::Build, &*BUILD)] {
                if pattern.is_match(plain) && !out.iter().any(|(k, _)| *k == kind) {
                    out.push((kind, plain.chars().take(160).collect()));
                }
            }
        }
    }
    out
}

/// Why the runs don't show what the reply says; None when they do.
fn contradiction(kind: Kind, runs: &[Run]) -> Option<String> {
    let what = if kind == Kind::Test { "test" } else { "build" };
    // Tests can't run without a build.
    let relevant: Vec<&Run> = runs.iter().filter(|r| r.kind == kind || (kind == Kind::Build && r.kind == Kind::Test)).collect();
    let now = |o: Outcome| relevant.iter().any(|r| !r.stale && r.result == o);
    if now(Outcome::Failed) {
        return Some(format!("the last {what} run failed"));
    }
    if now(Outcome::Passed) {
        return None;
    }
    Some(match relevant.last() {
        None => format!("no {what} was run in this reply"),
        Some(r) => match r.result {
            Outcome::Passed => format!("files were changed after the last {what} run"),
            Outcome::Failed => format!("the last {what} run failed, and nothing was run after the next change"),
            Outcome::Empty => "the command ran no tests".into(),
            Outcome::Timeout => format!("the {what} run was cut off before it finished"),
            Outcome::Unclear => format!("the output doesn't show whether the {what} run succeeded"),
        },
    })
}

impl Proof {
    /// What the reply's checks, changes and words add up to. None when there is
    /// nothing to prove.
    pub fn new(runs: Vec<Run>, changes: &[Change], said: &str) -> Option<Proof> {
        // Only the last run of each command counts.
        let mut last: Vec<Run> = Vec::new();
        for r in runs {
            last.retain(|o| o.command != r.command);
            last.push(r);
        }
        let claims: Vec<Claim> =
            claims(said).into_iter().filter_map(|(kind, said)| Some(Claim { said, why: contradiction(kind, &last)? })).collect();
        if last.is_empty() && claims.is_empty() && changes.iter().all(|c| is_prose(&c.path)) {
            return None;
        }
        Some(Proof { runs: last, warnings: test_warnings(changes), claims, comparison: None })
    }

    /// In a word: "failed", "proven", "passed", "stale", "built" or "none".
    pub fn status(&self) -> &'static str {
        let is = |kind: Kind, o: Outcome, stale: bool| self.runs.iter().any(|r| r.kind == kind && r.result == o && r.stale == stale);
        let compared = self.comparison.as_ref();
        if is(Kind::Test, Outcome::Failed, false) || is(Kind::Build, Outcome::Failed, false) {
            "failed"
        } else if compared.is_some_and(|c| c.verdict == Verdict::Proven) {
            "proven"
        } else if is(Kind::Test, Outcome::Passed, false) || compared.is_some_and(|c| c.with == Outcome::Passed) {
            "passed"
        } else if is(Kind::Test, Outcome::Passed, true) {
            "stale"
        } else if is(Kind::Build, Outcome::Passed, false) {
            "built"
        } else {
            "none"
        }
    }
}

// ---------------------------------------------------------------- with and without the change

/// The command to compare with: the reply's last test run, or the project's usual one.
pub fn suggest(proof: Option<&Proof>, cwd: &Path) -> String {
    if let Some(p) = proof {
        let test = p.runs.iter().rev().find(|r| r.kind == Kind::Test && r.result != Outcome::Empty);
        if let Some(c) = p.comparison.as_ref().map(|c| &c.command).or(test.map(|r| &r.command)) {
            return c.clone();
        }
    }
    let text = |f: &str| std::fs::read_to_string(cwd.join(f)).unwrap_or_default();
    let npm: serde_json::Value = serde_json::from_str(&text("package.json")).unwrap_or_default();
    let found = if cwd.join("Cargo.toml").exists() {
        "cargo test"
    } else if npm["scripts"]["test"].as_str().is_some_and(|s| !s.contains("no test specified")) {
        "npm test"
    } else if cwd.join("go.mod").exists() {
        "go test ./..."
    } else if cwd.join("pytest.ini").exists() || cwd.join("conftest.py").exists() || text("pyproject.toml").contains("pytest") {
        "python -m pytest"
    } else {
        ""
    };
    found.into()
}

/// A folder under the temp folder that is deleted again.
struct Copy {
    dir: PathBuf,
    /// Links to folders of the original: removed first, so that nothing follows them.
    links: Vec<PathBuf>,
    bytes: u64,
    files: usize,
}

const PREFIX: &str = "noesys-proof-";
const MAX_BYTES: u64 = 500 * 1024 * 1024;
const MAX_FILES: usize = 50_000;
/// For each of the two runs.
const TIMEOUT: Duration = Duration::from_secs(600);

impl Drop for Copy {
    fn drop(&mut self) {
        for l in &self.links {
            // On Windows a junction goes like a folder, elsewhere a link like a file.
            let _ = std::fs::remove_dir(l).or_else(|_| std::fs::remove_file(l));
        }
        if self.links.iter().any(|l| std::fs::symlink_metadata(l).is_ok()) {
            return; // never risk the original; `prune` looks at it again
        }
        for _ in 0..10 {
            match std::fs::remove_dir_all(&self.dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(200)), // still in use
                _ => return,
            }
        }
    }
}

fn link(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // A junction: a symbolic link would need administrator rights.
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("cmd")
            .raw_arg(format!("/D /C mklink /J \"{}\" \"{}\"", to.display(), from.display()))
            .creation_flags(0x0800_0000) // no window
            .output()?;
        if !out.status.success() {
            bail!("could not link {}", from.display());
        }
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(from, to)?;
    Ok(())
}

impl Copy {
    fn new(from: &Path, cancel: &AtomicBool) -> Result<Copy> {
        let dir = plain_path(&real_path(&std::env::temp_dir())).join(format!("{PREFIX}{}", crate::providers::new_id("p")));
        #[cfg(windows)]
        std::fs::create_dir_all(&dir)?;
        #[cfg(not(windows))]
        {
            // The temporary folder is everyone's here: only the user may open the copy.
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        let mut copy = Copy { dir: dir.clone(), links: Vec::new(), bytes: 0, files: 0 };
        copy.fill(from, &dir, cancel)?;
        Ok(copy)
    }

    fn fill(&mut self, from: &Path, to: &Path, cancel: &AtomicBool) -> Result<()> {
        for e in std::fs::read_dir(from).with_context(|| format!("could not read {}", from.display()))? {
            let e = e?;
            if cancel.load(Ordering::Relaxed) {
                bail!("interrupted");
            }
            let (src, dst, name) = (e.path(), to.join(e.file_name()), e.file_name());
            let t = e.file_type()?;
            if t.is_dir() {
                // Installed packages are big and not part of the change.
                if ["node_modules", ".venv", "venv"].iter().any(|d| name == *d) {
                    link(&src, &dst)?;
                    self.links.push(dst);
                } else if name != ".git" && !src.join("CACHEDIR.TAG").exists() && src != self.dir {
                    std::fs::create_dir(&dst)?;
                    self.fill(&src, &dst, cancel)?;
                }
            } else if t.is_file() {
                self.files += 1;
                self.bytes += std::fs::copy(&src, &dst).with_context(|| format!("could not copy {}", src.display()))?;
                if self.files > MAX_FILES || self.bytes > MAX_BYTES {
                    bail!("this folder is too big to copy (more than {} MB or {MAX_FILES} files, not counting .git, node_modules and build caches)", MAX_BYTES / 1024 / 1024);
                }
            }
        }
        Ok(())
    }
}

/// "file:///C:/a%20b" -> "C:/a b"
fn url_path(url: &str) -> Option<PathBuf> {
    let mut rest = url.strip_prefix("file://")?;
    if cfg!(windows) {
        rest = rest.trim_start_matches('/');
    }
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(&b) = rest.as_bytes().get(i) {
        let hex = (b == b'%').then(|| rest.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).ok().map(PathBuf::from)
}

/// The folders an editable install points Python to.
fn editable(venv: &Path) -> Vec<PathBuf> {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let text = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    let mut out = Vec::new();
    let sites = list(&venv.join("lib")).into_iter().map(|p| p.join("site-packages"));
    for site in sites.chain([venv.join("Lib").join("site-packages")]) {
        for p in list(&site) {
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if name.ends_with(".pth") || name.ends_with(".egg-link") {
                // A line of a .pth file is a path, or code that starts with "import".
                out.extend(text(&p).lines().map(str::trim).filter(|l| !l.is_empty() && *l != "." && !l.starts_with(['#']) && !l.starts_with("import ")).map(|l| site.join(l)));
            } else if name.ends_with(".dist-info") {
                let v: serde_json::Value = serde_json::from_str(&text(&p.join("direct_url.json"))).unwrap_or_default();
                if v["dir_info"]["editable"] == true {
                    out.extend(v["url"].as_str().and_then(url_path));
                }
            }
        }
    }
    out
}

/// An installed package that leads back to one of the changed `files` of `root`:
/// a link in node_modules (workspaces), or an editable install in a virtual
/// environment. Through it the copy runs the original code.
fn leads_back(root: &Path, copy: &Copy, files: &[PathBuf], env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let back = |to: &Path| to.exists() && files.iter().any(|f| f.starts_with(real_path(to)));
    let mut venvs: Vec<PathBuf> = list(root).into_iter().filter(|p| p.join("pyvenv.cfg").is_file()).collect();
    venvs.extend(env.get("VIRTUAL_ENV").cloned().or_else(|| std::env::var("VIRTUAL_ENV").ok()).map(PathBuf::from));
    for l in &copy.links {
        let Ok(rel) = l.strip_prefix(&copy.dir) else { continue };
        let original = root.join(rel);
        if rel.file_name().is_some_and(|n| n == "node_modules") {
            // Packages with a scope are one folder deeper.
            let scoped = |p: PathBuf| if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@')) { list(&p) } else { vec![p] };
            let link = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) && back(p);
            if let Some(p) = list(&original).into_iter().flat_map(scoped).find(link) {
                return Some(p);
            }
        } else {
            venvs.push(original);
        }
    }
    venvs.into_iter().find(|v| editable(v).iter().any(|to| back(to)))
}

/// The command, aimed at the copy instead of the folder itself.
fn retarget(command: &str, cwd: &Path, copy: &Path) -> Result<String> {
    let mut command = command.to_string();
    let from = plain_path(&real_path(cwd)).display().to_string();
    for (a, b) in [(from.clone(), copy.display().to_string()), (from.replace('\\', "/"), copy.display().to_string().replace('\\', "/"))] {
        let flags = if cfg!(windows) { "(?i)" } else { "" };
        command = re(&format!("{flags}{}", regex::escape(&a))).replace_all(&command, regex::NoExpand(&b)).into_owned();
    }
    for (part, _) in split(&command) {
        let mut words = part.splitn(2, char::is_whitespace);
        let cd = ["cd", "set-location", "push-location", "pushd"].contains(&words.next().unwrap_or("").to_ascii_lowercase().as_str());
        let to = words.next().unwrap_or("").trim().trim_matches(['"', '\'']);
        // "~" and variables lead wherever the shell says.
        if cd && (to.starts_with(['~', '$']) || !copy.join(to).starts_with(copy)) || cd && Path::new(to).components().any(|c| c == Component::ParentDir) {
            bail!("the command goes to another folder ({to}), so it would not test the copy");
        }
    }
    Ok(command)
}

/// Run `command` in a copy of `cwd` with the changes, and again with the code (not
/// the tests) as it was before them. The folder itself is only read.
pub async fn compare(cwd: &Path, changes: Vec<Change>, command: &str, env: &BTreeMap<String, String>, cancel: &Arc<AtomicBool>) -> Result<Comparison> {
    let command = command.trim();
    if command.is_empty() {
        bail!("write the command that runs the tests");
    }
    let root = real_path(cwd);
    let inside: Vec<(PathBuf, &Change)> = changes.iter().filter_map(|c| Some((c.path.strip_prefix(&root).ok()?.to_path_buf(), c))).collect();
    if inside.is_empty() {
        bail!("the changed files are outside the chat's folder");
    }
    for c in &changes {
        if std::fs::read(&c.path).ok() != c.after {
            bail!("{} was changed after this reply, so its own change can't be tested any more", plain_path(&c.path).display());
        }
    }
    let copy = {
        let (root, cancel) = (plain_path(&root), cancel.clone());
        tokio::task::spawn_blocking(move || Copy::new(&root, &cancel)).await??
    };
    let result = compare_in(&copy, cwd, &inside, command, env, cancel).await;
    let _ = tokio::task::spawn_blocking(move || drop(copy)).await; // many files take a while
    result
}

async fn compare_in(
    copy: &Copy,
    cwd: &Path,
    inside: &[(PathBuf, &Change)],
    command: &str,
    env: &BTreeMap<String, String>,
    cancel: &Arc<AtomicBool>,
) -> Result<Comparison> {
    let line = retarget(command, cwd, &copy.dir)?;
    let mut env = env.clone();
    // A shared build folder would get the copy's program in place of the real one.
    env.insert("CARGO_TARGET_DIR".into(), copy.dir.join("target").display().to_string());
    let check = Check { kind: Kind::Test, command: command.into(), zero: true, nonzero: true };
    let run = || async {
        let out = tokio::select! {
            out = tools::run_exact(&line, &copy.dir, &env, TIMEOUT) => out?,
            _ = crate::agent::wait_cancel(cancel) => bail!("interrupted"),
        };
        let result: Outcome = out.code.map_or(Outcome::Timeout, |code| judge(&check, code, &out.text).0);
        Ok((result, clip(&out.text, 6_000)))
    };

    let (with, output) = run().await?;
    let done = |verdict, without, output| Ok(Comparison { command: command.into(), verdict, with, without, output });
    match with {
        Outcome::Passed => {}
        Outcome::Failed => return done(Verdict::Broken, None, output),
        _ => return done(Verdict::Unclear, None, output),
    }
    let code: Vec<_> = inside.iter().filter(|(rel, _)| !is_test_path(rel)).collect();
    if code.is_empty() {
        return done(Verdict::Tests, None, output);
    }
    // The old version of a file comes without the new tests in it.
    let mut mixed = false;
    for (rel, c) in &code {
        let path = copy.dir.join(rel);
        let old = old_code_new_tests(rel, c);
        mixed |= old.is_none() && test_code(rel, &c.before) != test_code(rel, &c.after);
        match old.as_ref().or(c.before.as_ref()) {
            Some(bytes) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, bytes)?; // the new time makes build tools look at it
            }
            None if path.exists() => std::fs::remove_file(&path)?,
            None => {}
        }
    }
    let (without, mut output) = run().await?;
    let mut verdict = match without {
        Outcome::Failed => Verdict::Proven,
        Outcome::Passed | Outcome::Empty if mixed => Verdict::Mixed,
        Outcome::Passed => Verdict::Same,
        _ => Verdict::Unclear,
    };
    // A failure shows that the copy's code ran; success may come from the original.
    if matches!(verdict, Verdict::Same | Verdict::Mixed) {
        let root = real_path(cwd);
        let files: Vec<PathBuf> = code.iter().map(|(rel, _)| root.join(rel)).collect();
        if let Some(by) = leads_back(&root, copy, &files, &env) {
            verdict = Verdict::Unclear;
            output = format!("This comparison can't be trusted: {} leads back to the chat's folder, so the tests in the copy may have run the changed code even without the change.\n\n{output}", plain_path(&by).display());
        }
    }
    done(verdict, Some(without), output)
}

/// Delete copies that a crash left behind.
pub fn prune() {
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(24 * 60 * 60));
        if old && e.file_name().to_string_lossy().starts_with(PREFIX) {
            let mut links = Vec::new();
            find_links(&e.path(), &mut links);
            drop(Copy { dir: e.path(), links, bytes: 0, files: 0 });
        }
    }
}

fn find_links(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match e.file_type() {
            Ok(t) if t.is_symlink() => out.push(e.path()),
            Ok(t) if t.is_dir() => find_links(&e.path(), out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_commands_are_checks() {
        use Kind::*;
        let cases = [
            ("cargo test", Some(Test)),
            ("cargo +nightly test --release foo", Some(Test)),
            ("cargo test --no-run", Some(Build)),
            ("cargo test --help", None),
            ("npm test", Some(Test)),
            ("npm run test:unit -- --watch=false", Some(Test)),
            ("npm run build", Some(Build)),
            ("npm install jest", None),
            ("npm run dev", None),
            ("yarn vitest run", Some(Test)),
            ("pnpm jest", Some(Test)),
            ("bun playwright test", Some(Test)),
            ("pnpm playwright install", None),
            ("npx vitest run", Some(Test)),
            ("CI=1 npx jest src", Some(Test)),
            ("python -m pytest -q", Some(Test)),
            (r"& .\.venv\Scripts\python.exe -m pytest", Some(Test)),
            ("uv run pytest", Some(Test)),
            ("go test ./...", Some(Test)),
            ("./gradlew test", Some(Test)),
            (r".\test-ui.ps1 -Only x", Some(Test)),
            (r".\build.ps1", Some(Build)),
            ("node tests/ui/run.mjs noesys.exe", Some(Test)),
            ("node --test", Some(Test)),
            ("python latest.py", None),
            ("python -c \"import test\"", None),
            ("echo 'cargo test passed'", None),
            ("git commit -m \"fix test\"", None),
            ("npx tsc --noEmit", Some(Build)),
            ("eslint .", Some(Lint)),
        ];
        for (c, k) in cases {
            assert_eq!(checks(c, true).first().map(|c| c.kind), k, "{c}");
        }
        // Each check of a line, with the folder it ran in and without its redirects.
        let c = checks(r". .\.venv\Scripts\Activate.ps1; pytest", true);
        assert_eq!(c[0].command, r". .\.venv\Scripts\Activate.ps1; pytest");
        let c = checks("cd web && npm run lint && npm test 2>&1 | tail -5", false);
        assert_eq!(c.iter().map(|c| c.command.as_str()).collect::<Vec<_>>(), ["cd web; npm run lint", "cd web; npm test"]);
    }

    #[test]
    fn options_before_the_task_and_skipped_tests() {
        use Kind::*;
        let cases = [
            ("npm --prefix web test", Some(Test)),
            ("pnpm --filter web test", Some(Test)),
            ("pnpm -w test", Some(Test)),
            ("yarn workspace web test", Some(Test)),
            ("make -C sub test", Some(Test)),
            ("cargo --manifest-path x/Cargo.toml test", Some(Test)),
            ("npx --yes vitest run", Some(Test)),
            ("npx -p typescript tsc", Some(Build)),
            ("python manage.py test", Some(Test)),
            ("uv run manage.py test shop", Some(Test)),
            ("python manage.py runserver", None),
            ("git add manage.py test", None),
            ("mvn -q install -DskipTests", Some(Build)),
            (r#"mvn verify "-Dmaven.test.skip=true""#, Some(Build)),
            ("mvn install -DskipTests=false", Some(Test)),
            (r".\gradlew.bat build -x test", Some(Build)),
        ];
        for (c, k) in cases {
            assert_eq!(checks(c, true).first().map(|c| c.kind), k, "{c}");
        }
    }

    #[test]
    fn exit_codes_count_only_when_they_are_the_checks() {
        use Outcome::*;
        let run = |line: &str, windows, code, out: &str| judge(&checks(line, windows)[0], code, out);
        assert_eq!(run("cargo test", false, 0, "test result: ok. 7 passed; 0 failed"), (Passed, Some(7)));
        assert_eq!(run("cargo test", false, 101, ""), (Failed, None));
        // bash: the exit code is tail's.
        assert_eq!(run("cargo test | tail -5", false, 0, "test result: FAILED. 6 passed; 1 failed"), (Failed, None));
        assert_eq!(run("cargo test | tail -5", false, 0, "nothing useful"), (Unclear, None));
        assert_eq!(run("npm test || true", false, 0, "Tests: 1 failed, 3 passed"), (Failed, None));
        assert_eq!(run("npm test; echo done", true, 0, "done"), (Unclear, None));
        // PowerShell: redirected stderr alone makes the exit code 1.
        assert_eq!(run("cargo test 2>&1 | Select-Object -Last 5", true, 1, "test result: ok. 7 passed; 0 failed"), (Passed, Some(7)));
        assert_eq!(run("cargo test 2>&1", true, 0, ""), (Passed, None));
        assert_eq!(run("cargo test | Select-Object -Last 5", true, 1, ""), (Failed, None));
        // Node's summary; its "ℹ" counts as a letter.
        assert_eq!(run("node --test | tail -9", false, 0, "ℹ tests 2\nℹ pass 1\nℹ fail 1\n"), (Failed, None));
        assert_eq!(run("node --test | tail -9", false, 0, "ℹ tests 2\r\nℹ pass 2\r\nℹ fail 0\r\n"), (Passed, Some(2)));
        assert_eq!(run("python -m unittest | tail -3", false, 0, "Ran 3 tests in 0.1s\n\nFAILED (failures=1)"), (Failed, None));
        assert_eq!(run("pytest | tail -1", false, 0, "==== 1 failed, 4 passed in 0.12s ===="), (Failed, None));
        assert_eq!(run("pytest | tail -1", false, 0, "==== 5 passed, 1 warning in 0.12s ===="), (Passed, Some(5)));
        assert_eq!(run("go test ./... | tail", false, 0, "--- FAIL: TestX (0.00s)\nFAIL\tx\t0.1s"), (Failed, None));
        // The build may be what failed.
        assert_eq!(run("npm test && npm run build", false, 1, "# pass 3\n# fail 0"), (Passed, Some(3)));
        // What a build prints before the tests run says nothing about them.
        assert_eq!(run("cargo test 2>&1 | head -3", false, 0, "    Finished `test` profile in 2s\n     Running unittests"), (Unclear, None));
        assert_eq!(run("dotnet test | head -3", false, 0, "Build succeeded."), (Unclear, None));
        assert_eq!(run("cargo build | tail -1", false, 0, "    Finished `dev` profile in 2s"), (Passed, None));
        // A Go package without tests next to ones that have them.
        assert_eq!(run("go test ./...", false, 0, "?   \tx/cmd\t[no test files]\r\nok  \tx/pkg\t0.21s\r\n"), (Passed, None));
        assert_eq!(run("go test ./... -run Nope", false, 0, "ok  \tx/pkg\t0.2s [no tests to run]"), (Empty, None));
        // Green, but nothing ran.
        assert_eq!(run("cargo test nosuch", false, 0, "test result: ok. 0 passed; 0 failed; 46 filtered out"), (Empty, None));
        assert_eq!(run("go test ./...", false, 0, "?  x  [no test files]"), (Empty, None));
        assert_eq!(run("npx jest", false, 0, "Test Suites: 2 passed, 2 total\nTests:       9 passed, 9 total"), (Passed, Some(9)));
        assert_eq!(run("npx jest", false, 0, "\u{1b}[32m✓\u{1b}[0m fine"), (Passed, None));
    }

    fn change(path: &str, before: Option<&str>, after: Option<&str>) -> Change {
        let bytes = |s: Option<&str>| s.map(|s| s.as_bytes().to_vec());
        Change { path: path.into(), before: bytes(before), after: bytes(after) }
    }

    #[test]
    fn weakened_tests_are_noticed() {
        let t = "def test_a():\n    assert f(1) == 2\n\ndef test_b():\n    assert f(2) == 3\n";
        let warn = |after: Option<&str>| test_warnings(&[change("tests/test_f.py", Some(t), after)]);
        assert!(warn(Some(&format!("{t}\ndef test_c():\n    assert f(3) == 4\n"))).is_empty(), "adding is fine");
        assert_eq!(warn(Some("def test_a():\n    assert f(1) == 2\n")), ["1 test was removed", "1 existing assertion was changed or removed"]);
        assert_eq!(warn(Some(&t.replace("== 3", "== 99"))), ["1 existing assertion was changed or removed"]);
        assert_eq!(warn(Some(&format!("@pytest.mark.skip\n{t}")))[0], "1 more test or group was marked to skip, or to run alone");
        assert_eq!(warn(None)[0], "2 tests were removed");
        // Moving tests to another file is not removing them.
        assert!(test_warnings(&[change("tests/test_f.py", Some(t), None), change("tests/test_g.py", None, Some(t))]).is_empty());
        // Code that is not a test, and Rust's tests next to the code.
        assert!(test_warnings(&[change("src/a.rs", Some("fn f() { assert!(x); }"), Some("fn f() {}"))]).is_empty());
        let rs = "fn f() {}\n#[cfg(test)]\nmod t {\n    #[test]\n    fn a() { assert!(true); }\n}";
        assert_eq!(test_warnings(&[change("src/a.rs", Some(rs), Some("fn f() {}"))]).len(), 2);
        for (p, yes) in [("src/a.test.ts", true), ("pkg/a_test.go", true), ("FooTest.java", true), ("src/contest.py", false), ("src/latest.rs", false), ("test_x.py", true)] {
            assert_eq!(is_test_path(Path::new(p)), yes, "{p}");
        }
    }

    #[test]
    fn words_are_compared_with_what_ran() {
        let run = |kind, result, stale| Run { command: format!("{kind:?}"), kind, result, count: None, stale, changed_files: false };
        let code = [change("src/a.py", Some("a"), Some("b"))];
        let why = |runs: Vec<Run>, said: &str| Proof::new(runs, &code, said).unwrap().claims.into_iter().map(|c| c.why).collect::<Vec<_>>();
        for said in ["All tests pass.", "Fixed it. The **12 tests** are passing now!", "I ran the tests and they all passed", "73 passed, 0 failed"] {
            assert_eq!(why(vec![], said), ["no test was run in this reply"], "{said}");
            assert!(why(vec![run(Kind::Test, Outcome::Passed, false)], said).is_empty());
        }
        for said in ["I built a clean, minimal settings page.", "I've built a fine-grained permission system."] {
            assert!(why(vec![], said).is_empty(), "{said}");
        }
        for said in ["The build is clean.", "It builds and runs fine."] {
            assert_eq!(why(vec![], said), ["no build was run in this reply"], "{said}");
        }
        for said in ["The tests should pass now.", "Run the tests to check that they pass.", "I couldn't get the tests to pass.", "If the tests pass, merge it.", "Do the tests pass?", "```\nall tests pass\n```", "I added a test for passwords."] {
            assert!(why(vec![], said).is_empty(), "{said}");
        }
        assert_eq!(why(vec![run(Kind::Test, Outcome::Passed, true)], "All tests pass."), ["files were changed after the last test run"]);
        assert_eq!(why(vec![run(Kind::Test, Outcome::Failed, false)], "All tests pass."), ["the last test run failed"]);
        for said in ["It compiles cleanly.", "The build completed cleanly.", "It builds and type-checks cleanly."] {
            assert_eq!(why(vec![], said), ["no build was run in this reply"], "{said}");
        }
        assert!(why(vec![run(Kind::Test, Outcome::Passed, false)], "It builds without errors.").is_empty());

        let status = |runs| Proof::new(runs, &code, "").unwrap().status();
        assert_eq!(status(vec![]), "none");
        assert_eq!(status(vec![run(Kind::Build, Outcome::Passed, false)]), "built");
        assert_eq!(status(vec![run(Kind::Test, Outcome::Passed, true), run(Kind::Build, Outcome::Passed, false)]), "stale");
        assert_eq!(status(vec![run(Kind::Test, Outcome::Failed, true), run(Kind::Test, Outcome::Passed, false)]), "passed", "the last run counts");
        assert_eq!(status(vec![run(Kind::Test, Outcome::Passed, false), run(Kind::Build, Outcome::Failed, false)]), "failed");
        assert!(Proof::new(vec![], &[change("README.md", None, Some("x"))], "Done.").is_none());
    }

    #[test]
    fn rust_tests_next_to_the_code_stay() {
        let module = |n: u32| format!("#[cfg(test)]\nmod tests {{\n    #[test]\n    fn f() {{\n        assert_eq!(super::f(), {n});\n    }}\n}}\n");
        let mix = |before: &str, after: &str| {
            old_code_new_tests(Path::new("src/a.rs"), &change("src/a.rs", Some(before), Some(after))).map(|b| String::from_utf8(b).unwrap())
        };
        let (old, new) = ("fn f() { 1 }\n", "fn f() { 2 }\n");
        let want = format!("fn f() {{ 1 }}\n\n{}", module(2));
        assert_eq!(mix(old, &format!("{new}\n{}", module(2))), Some(want.clone()));
        assert_eq!(mix(&format!("{old}\n{}", module(1)), &format!("{new}\n{}", module(2))), Some(want));
        // Code after the tests, or test-only items in between: the fix could come along.
        assert_eq!(mix(old, &format!("{}\n{new}", module(2))), None);
        assert_eq!(mix(old, &format!("#[cfg(test)]\nuse x::y;\n{new}\n{}", module(2))), None);
        assert_eq!(mix(old, &format!("{}\nfn g() {{\n}}\n", module(2))), None);
        assert!(old_code_new_tests(Path::new("a.py"), &change("a.py", Some("a"), Some("b"))).is_none());
    }

    /// A folder with a program, its "test" and an installed package.
    fn project(name: &str) -> PathBuf {
        let dir = real_path(&std::env::temp_dir()).join(format!("noesys-test-proof-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["tests", "node_modules/dep", "target", ".git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for (f, t) in [("app.txt", "new"), ("tests/want.txt", "new"), ("node_modules/dep/x.txt", "dep"), ("target/CACHEDIR.TAG", ""), (".git/HEAD", "")] {
            std::fs::write(dir.join(f), t).unwrap();
        }
        dir
    }

    const SAME: &str = if cfg!(windows) {
        "if ((Get-Content app.txt) -ne (Get-Content tests/want.txt)) { exit 1 }"
    } else {
        "test \"$(cat app.txt)\" = \"$(cat tests/want.txt)\""
    };

    #[tokio::test]
    async fn with_and_without_the_change() {
        let dir = project("compare");
        let cancel = Arc::new(AtomicBool::new(false));
        let go = |file: &'static str, before: Option<&'static str>, after: &'static str, command: &'static str| {
            let changes = vec![Change { path: dir.join(file), before: before.map(|b| b.into()), after: Some(after.into()) }];
            let (dir, cancel) = (dir.clone(), cancel.clone());
            async move { compare(&plain_path(&dir), changes, command, &BTreeMap::new(), &cancel).await }
        };
        assert_eq!(go("app.txt", Some("old"), "new", SAME).await.unwrap().verdict, Verdict::Proven);
        assert_eq!(go("app.txt", None, "new", "exit 0").await.unwrap().verdict, Verdict::Same);
        assert_eq!(go("tests/want.txt", Some("old"), "new", SAME).await.unwrap().verdict, Verdict::Tests);
        let broken = go("app.txt", Some("old"), "new", "nosuchcommand_x").await.unwrap();
        assert_eq!((broken.verdict, broken.without), (Verdict::Broken, None));
        // Installed packages are there, .git and build caches are not, and the
        // command can't reach the folder itself by its path.
        let look = if cfg!(windows) {
            "if (!(Test-Path node_modules/dep/x.txt) -or (Test-Path .git) -or (Test-Path target/CACHEDIR.TAG)) { exit 1 }; Set-Content app.txt x"
        } else {
            "test -f node_modules/dep/x.txt && ! test -e .git && ! test -e target/CACHEDIR.TAG && echo x > app.txt"
        };
        assert_eq!(go("app.txt", Some("old"), "new", look).await.unwrap().with, Outcome::Passed);
        assert!(go("app.txt", Some("old"), "something else", SAME).await.unwrap_err().to_string().contains("was changed after this reply"));
        assert!(go("app.txt", Some("old"), "new", "cd ..; cargo test").await.unwrap_err().to_string().contains("another folder"));
        for away in ["cd ~/app; npm test", "cd $HOME; npm test", "cd $env:USERPROFILE\\app; npm test"] {
            assert!(go("app.txt", Some("old"), "new", away).await.unwrap_err().to_string().contains("another folder"), "{away}");
        }

        let text = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        assert_eq!((text("app.txt").as_str(), text("node_modules/dep/x.txt").as_str()), ("new", "dep"), "the folder was only read");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Workspaces and editable installs import the folder itself, not its copy.
    #[tokio::test]
    async fn a_package_that_leads_back_makes_the_comparison_unsure() {
        for kind in ["node", "python"] {
            let dir = project(kind);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.txt"), "new").unwrap();
            if kind == "node" {
                link(&plain_path(&dir.join("src")), &plain_path(&dir.join("node_modules")).join("lib")).unwrap();
            } else {
                let site = dir.join(".venv/Lib/site-packages");
                std::fs::create_dir_all(&site).unwrap();
                std::fs::write(site.join("lib.pth"), plain_path(&dir.join("src")).display().to_string()).unwrap();
            }
            let changes = vec![Change { path: dir.join("src/lib.txt"), before: Some("old".into()), after: Some("new".into()) }];
            // Through the link the copy sees the new text even without the change.
            let command = match (kind, cfg!(windows)) {
                ("node", true) => "if ((Get-Content node_modules/lib/lib.txt) -ne 'new') { exit 1 }",
                ("node", false) => "grep -q new node_modules/lib/lib.txt",
                _ => "exit 0",
            };
            let c = compare(&plain_path(&dir), changes, command, &BTreeMap::new(), &Arc::new(AtomicBool::new(false))).await.unwrap();
            assert_eq!(c.verdict, Verdict::Unclear, "{kind}: {}", c.output);
            assert!(c.output.contains("can't be trusted"), "{}", c.output);
            let _ = std::fs::remove_dir(dir.join("node_modules/lib"));
            let _ = std::fs::remove_dir_all(dir);
        }
        assert_eq!(url_path("file:///x/a%20b"), Some(PathBuf::from(if cfg!(windows) { "x/a b" } else { "/x/a b" })));
    }

    #[test]
    fn a_copy_leaves_nothing_behind() {
        let dir = project("copy");
        let copy = Copy::new(&plain_path(&dir), &AtomicBool::new(false)).unwrap();
        let at = copy.dir.clone();
        assert!(at.join("node_modules/dep/x.txt").exists());
        let mut links = Vec::new();
        find_links(&at, &mut links);
        assert_eq!(links, copy.links, "a left-over copy is recognised the same way");
        let cmd = retarget(&format!("cd {}; npm test", plain_path(&dir).display()), &dir, &at).unwrap();
        assert_eq!(cmd, format!("cd {}; npm test", at.display()));
        drop(copy);
        assert!(!at.exists());
        assert!(dir.join("node_modules/dep/x.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
