//! Skills, in the format Claude uses: a folder with a SKILL.md whose front
//! matter gives a name and a description, followed by instructions in Markdown.
//! The folder may hold scripts and references the instructions point to.
//!
//! Where they are found (a later one wins when two share a name):
//!   ~/.claude/skills (only when turned on), ~/.noesys/skills,
//!   then .claude/skills and .noesys/skills in the working folder and its parents.
//!
//! The model sees each skill's name and description and loads one with the
//! Skill tool when it fits the task; the user can run one with `/name args`.

use crate::tools::{ToolCtx, ToolOutput};
use crate::types::ToolSpec;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// Start of the text block that carries a skill the user ran with /name.
pub const MARKER: &str = "<skill-invoked name=\"";
const MAX_SKILL_BYTES: u64 = 256 * 1024;
const MAX_DESCRIPTION: usize = 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// "user" (~/.noesys/skills), "claude" (~/.claude/skills) or "project".
    pub source: &'static str,
    pub dir: PathBuf,
    pub enabled: bool,
    /// Only the user can run it (front matter `disable-model-invocation: true`).
    pub user_only: bool,
    /// Lives in ~/.noesys/skills, so the web UI may edit or delete it.
    pub editable: bool,
    /// The folder ships .py scripts (top level or under scripts/).
    pub uses_python: bool,
}

fn default_include_claude() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SkillSettings {
    /// Also load the skills in ~/.claude/skills (on by default: installed
    /// Claude skills should show up without extra setup).
    #[serde(default = "default_include_claude")]
    pub include_claude: bool,
    /// Names of skills turned off.
    #[serde(default)]
    pub disabled: Vec<String>,
}

impl Default for SkillSettings {
    fn default() -> Self {
        SkillSettings { include_claude: default_include_claude(), disabled: Vec::new() }
    }
}

impl SkillSettings {
    fn path() -> PathBuf {
        crate::config::home_dir().join("skills.json")
    }
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }
    fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    /// Change the settings and save them.
    pub fn update(f: impl FnOnce(&mut Self)) -> Result<Self> {
        Self::update_in(&Self::path(), f)
    }
    /// One at a time: of two switches at the same moment, the file would only keep one. And in
    /// one step: who reads half a file finds every skill turned on.
    fn update_in(path: &Path, f: impl FnOnce(&mut Self)) -> Result<Self> {
        static LOCK: Mutex<()> = Mutex::new(());
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = Self::load_from(path);
        f(&mut s);
        crate::config::write_file(path, serde_json::to_vec_pretty(&s)?)?;
        Ok(s)
    }
}

/// ~/.noesys/skills: where new skills are created.
pub fn user_dir() -> PathBuf {
    crate::config::home_dir().join("skills")
}

fn claude_user_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("skills"))
}

/// A name usable as /name and as a folder name.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !n.starts_with('.')
}

/// Front matter fields and the Markdown body of a SKILL.md.
pub struct Parsed {
    pub fields: Vec<(String, String)>,
    pub body: String,
}

impl Parsed {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Parse the small YAML subset skills use: `key: value`, quoted values, and
/// `key: >` / `key: |` followed by indented lines.
pub fn parse(text: &str) -> Parsed {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    let first = lines.clone().next().unwrap_or("");
    if first.trim() != "---" {
        return Parsed { fields: Vec::new(), body: text.to_string() };
    }
    lines.next();
    let mut fields: Vec<(String, String)> = Vec::new();
    // key, lines, and how they go together: Some(true) for |, Some(false) for >,
    // None for a plain or quoted value that runs on over several lines.
    let mut block: Option<(String, Option<bool>, Vec<String>)> = None;
    let finish = |(key, style, buf): (String, Option<bool>, Vec<String>)| {
        let joined = buf.join(if style == Some(true) { "\n" } else { " " });
        let value = if style.is_none() { unquote(joined.trim()) } else { joined.trim().to_string() };
        (key, value)
    };
    let mut body_start = None;
    let all: Vec<&str> = text.lines().collect();
    for (i, line) in all.iter().enumerate().skip(1) {
        if line.trim() == "---" {
            body_start = Some(i + 1);
            break;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if let Some((_, _, buf)) = block.as_mut() {
            if indented || line.trim().is_empty() {
                buf.push(line.trim().to_string());
                continue;
            }
        }
        if let Some(done) = block.take() {
            fields.push(finish(done));
        }
        if indented {
            continue; // nested YAML (metadata: …) is not needed
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_string();
            let v = v.trim();
            if matches!(v, ">" | "|" | ">-" | "|-") {
                block = Some((k, Some(v.starts_with('|')), Vec::new()));
            } else if k == "description" {
                block = Some((k, None, vec![v.to_string()]));
            } else {
                fields.push((k, unquote(v)));
            }
        }
    }
    if let Some(done) = block.take() {
        fields.push(finish(done));
    }
    let body = match body_start {
        Some(s) => all[s.min(all.len())..].join("\n"),
        None => String::new(), // unterminated front matter
    };
    Parsed { fields, body: body.trim().to_string() }
}

/// A value without the quotes around it.
fn unquote(v: &str) -> String {
    match v.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        Some(q) => q.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).unwrap_or(v).to_string(),
    }
}

fn read_skill_file(dir: &Path) -> Option<String> {
    let p = dir.join("SKILL.md");
    let meta = std::fs::metadata(&p).ok()?;
    if meta.len() > MAX_SKILL_BYTES {
        return None;
    }
    std::fs::read_to_string(p).ok()
}

/// Whether a Python 3 interpreter can actually be run from PATH. On Windows a
/// missing Python often leaves a Microsoft Store alias behind whose
/// `python --version` exits with 9009, so exit status is what counts.
pub fn python_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let candidates: &[(&str, &[&str])] = if cfg!(windows) {
            &[("python", &["--version"]), ("python3", &["--version"]), ("py", &["-3", "--version"])]
        } else {
            &[("python3", &["--version"]), ("python", &["--version"])]
        };
        for (exe, args) in candidates {
            let mut cmd = Command::new(exe);
            cmd.args(*args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            if matches!(cmd.status(), Ok(s) if s.success()) {
                return true;
            }
        }
        false
    })
}

/// True when the skill folder has Python scripts next to SKILL.md or under
/// scripts/ (recursively, a few levels deep).
fn contains_python(dir: &Path) -> bool {
    fn walk(dir: &Path, depth: usize, max_depth: usize) -> bool {
        if depth > max_depth {
            return false;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "__pycache__" || name == "node_modules" {
                continue;
            }
            let p = e.path();
            if p.is_dir() {
                if walk(&p, depth + 1, max_depth) {
                    return true;
                }
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("py")) {
                return true;
            }
        }
        false
    }
    // Top-level files, plus scripts/ (where Claude skills keep helpers).
    let has_top = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok()).any(|e| {
                let p = e.path();
                p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("py"))
            })
        })
        .unwrap_or(false);
    has_top || walk(&dir.join("scripts"), 0, 3)
}

fn scan(dir: &Path, source: &'static str, editable: bool, out: &mut Vec<Skill>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    entries.sort();
    for d in entries {
        let Some(text) = read_skill_file(&d) else { continue };
        let p = parse(&text);
        let folder = d.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let name = p.get("name").filter(|n| valid_name(n)).map(str::to_string).unwrap_or(folder);
        if !valid_name(&name) {
            continue;
        }
        let mut description: String = p.get("description").unwrap_or("").chars().take(MAX_DESCRIPTION).collect();
        if description.is_empty() {
            description = p.body.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("").chars().take(200).collect();
        }
        let user_only = p.get("disable-model-invocation").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        out.retain(|s| s.name != name); // the later location wins
        let uses_python = contains_python(&d);
        out.push(Skill { name, description, source, dir: d, enabled: true, user_only, editable, uses_python });
    }
}

/// All skills visible from `cwd`, sorted by name, with their on/off state.
pub fn list(cwd: &Path) -> Vec<Skill> {
    let settings = SkillSettings::load();
    let mut out = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut visit = |dir: PathBuf, source: &'static str, editable: bool, out: &mut Vec<Skill>| {
        let key = std::fs::canonicalize(&dir).unwrap_or(dir.clone());
        if seen.contains(&key) {
            return;
        }
        seen.push(key);
        scan(&dir, source, editable, out);
    };
    let claude = claude_user_dir();
    if settings.include_claude {
        if let Some(c) = &claude {
            visit(c.clone(), "claude", false, &mut out);
        }
    }
    let user = user_dir();
    visit(user.clone(), "user", true, &mut out);
    let mut ancestors: Vec<&Path> = cwd.ancestors().collect();
    ancestors.reverse();
    for a in ancestors {
        for sub in [".claude", ".noesys", ".lumen", ".orion"] {
            let d = a.join(sub).join("skills");
            // The user-level folders were handled above (and ~/.claude only when turned on).
            if Some(&d) == claude.as_ref() || d == user {
                continue;
            }
            visit(d, "project", false, &mut out);
        }
    }
    for s in &mut out {
        s.enabled = !settings.disabled.contains(&s.name);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn find(cwd: &Path, name: &str) -> Option<Skill> {
    list(cwd).into_iter().find(|s| s.name == name)
}

/// Instructions of a skill, with `$ARGUMENTS` filled in.
fn instructions(skill: &Skill, args: &str) -> Result<String> {
    let text = read_skill_file(&skill.dir).with_context(|| format!("cannot read {}", skill.dir.join("SKILL.md").display()))?;
    let mut body = parse(&text).body;
    if body.contains("$ARGUMENTS") {
        body = body.replace("$ARGUMENTS", args);
    } else if !args.trim().is_empty() {
        body.push_str(&format!("\n\nARGUMENTS: {}", args.trim()));
    }
    let mut note = String::new();
    if skill.uses_python && !python_available() {
        note.push_str(
            "\n\nNote: this skill's folder contains Python scripts, but no working Python 3 was found on PATH on this computer. \
             Do not try to run those scripts; follow the Markdown instructions directly and use another tool if needed. \
             Tell the user which step would use Python and that installing Python 3 (and restarting Noesys) enables it.",
        );
    }
    Ok(format!(
        "Base directory for this skill: {}\nRelative paths in these instructions are relative to it.\n\n{body}{note}",
        skill.dir.display()
    ))
}

/// The system-prompt section that lists the skills the model may load.
pub fn prompt_section(cwd: &Path) -> String {
    let skills: Vec<Skill> = list(cwd).into_iter().filter(|s| s.enabled && !s.user_only).collect();
    if skills.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n# Skills\nSkills are packaged instructions for particular kinds of task. When the task matches a skill's \
         description, call the Skill tool with its name before starting, then follow the instructions it returns. \
         Only these names are valid:\n",
    );
    for sk in skills {
        let d: String = sk.description.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
        s.push_str(&format!("- {}: {}\n", sk.name, d));
    }
    s
}

pub fn tool_spec() -> ToolSpec {
    ToolSpec {
        name: "Skill".into(),
        description: "Load a skill's instructions by name (see the Skills section of the system prompt). Follow what it returns for the rest of the task.".into(),
        input_schema: json!({"type":"object","properties":{
            "skill":{"type":"string","description":"The skill's name"},
            "args":{"type":"string","description":"Optional arguments for the skill"}},
            "required":["skill"],"additionalProperties":false}),
    }
}

pub fn run_tool(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let name = input["skill"].as_str().unwrap_or("").trim().trim_start_matches('/');
    let args = input["args"].as_str().unwrap_or("");
    let Some(skill) = find(&ctx.cwd, name) else {
        bail!("no skill named `{name}`");
    };
    if !skill.enabled {
        bail!("the skill `{name}` is turned off");
    }
    if skill.user_only {
        bail!("the skill `{name}` can only be run by the user");
    }
    Ok(ToolOutput::ok(instructions(&skill, args)?))
}

/// When `input` starts with `/name` for a known skill, the text block that
/// carries that skill's instructions (sent along with the user's own text).
pub fn expand(cwd: &Path, input: &str) -> Option<Result<String>> {
    let rest = input.trim_start().strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((rest.trim(), ""));
    let skill = find(cwd, name)?;
    if !skill.enabled {
        return Some(Err(anyhow::anyhow!("the skill `{name}` is turned off")));
    }
    Some(instructions(&skill, args).map(|text| {
        format!(
            "{MARKER}{name}\">\n{text}\n</skill-invoked>\nThe user ran the skill /{name}{}. Follow its instructions above.",
            if args.is_empty() { String::new() } else { format!(" with: {args}") }
        )
    }))
}

/// The skill input runs with /name, if it names an enabled one.
pub fn invoked(cwd: &Path, input: &str) -> Option<String> {
    let rest = input.trim_start().strip_prefix('/')?;
    let name = rest.split(char::is_whitespace).next()?;
    find(cwd, name).filter(|s| s.enabled).map(|s| s.name)
}

/// Name of the skill a marker block carries.
pub fn marker_name(text: &str) -> Option<&str> {
    text.strip_prefix(MARKER)?.split('"').next()
}

/// The folder of the skill in ~/.noesys/skills that goes by `name`. Its front
/// matter can name it otherwise than the folder, as in a copied folder.
pub fn user_skill_dir(name: &str) -> Option<PathBuf> {
    let mut found = Vec::new();
    scan(&user_dir(), "user", true, &mut found);
    found.into_iter().find(|s| s.name == name).map(|s| s.dir)
}

/// Write a skill in ~/.noesys/skills.
pub fn save_user_skill(name: &str, description: &str, body: &str, overwrite: bool) -> Result<PathBuf> {
    if !valid_name(name) {
        bail!("use letters, digits, '-', '_' or '.' for the name (at most 64)");
    }
    let found = user_skill_dir(name);
    let taken = found.is_some();
    let dir = found.unwrap_or_else(|| user_dir().join(name));
    if (taken || dir.exists()) && !overwrite {
        bail!("a skill named `{name}` already exists");
    }
    let desc = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let other = std::fs::read_to_string(dir.join("SKILL.md")).map(|t| other_fields(&t)).unwrap_or_default();
    let text = format!("---\nname: {name}\ndescription: {}\n{other}---\n\n{}\n", yaml_str(&desc), body.trim());
    crate::config::write_file(&dir.join("SKILL.md"), text)?;
    Ok(dir)
}

/// The front matter the skill editor doesn't show (allowed-tools,
/// disable-model-invocation...), as it is written in the file.
fn other_fields(text: &str) -> String {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let front: Vec<&str> = lines.by_ref().skip_while(|l| l.trim() != "---").skip(1).take_while(|l| l.trim() != "---").collect();
    if !text.trim_start_matches('\u{feff}').starts_with("---") {
        return String::new();
    }
    let (mut out, mut keep) = (String::new(), false);
    for l in front {
        if !l.starts_with([' ', '\t']) && !l.trim().is_empty() {
            keep = !matches!(l.split(':').next().map(str::trim), Some("name" | "description"));
        }
        if keep {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn yaml_str(s: &str) -> String {
    if s.is_empty() || s.contains(": ") || s.contains(" #") || s.starts_with(|c: char| "\"'&*!|>%@`[{-?,#".contains(c)) {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter() {
        // A description may run on over several lines without `>`.
        for text in ["---\ndescription: Use when\n  asked\n---\n", "---\ndescription:\n  Use when\n  asked\n---\n", "---\ndescription: \"Use when\n  asked\"\n---\n"] {
            assert_eq!(parse(text).get("description"), Some("Use when asked"), "{text}");
        }
        let p = parse("---\nname: pdf\ndescription: >\n  Read and\n  fill PDFs\nmetadata:\n  version: 2\ndisable-model-invocation: true\n---\n\n# PDF\nDo it.");
        assert_eq!(p.get("name"), Some("pdf"));
        assert_eq!(p.get("description"), Some("Read and fill PDFs"));
        assert_eq!(p.get("disable-model-invocation"), Some("true"));
        assert_eq!(p.body, "# PDF\nDo it.");
        let q = parse("---\ndescription: \"Quoted: yes\"\n---\nBody");
        assert_eq!(q.get("description"), Some("Quoted: yes"));
        assert_eq!(parse("No front matter").body, "No front matter");
    }

    #[test]
    fn editing_keeps_fields_the_editor_does_not_show() {
        let text = "---\nname: a\ndescription: >\n  old\n  text\nallowed-tools: Read\nmetadata:\n  v: 2\n---\nbody\n---\nnot: front matter";
        assert_eq!(other_fields(text), "allowed-tools: Read\nmetadata:\n  v: 2\n");
        assert_eq!(other_fields("Just text\n---\na: b\n---\n"), "");
    }

    #[test]
    fn settings_default_includes_claude() {
        assert!(SkillSettings::default().include_claude);
        let parsed: SkillSettings = serde_json::from_str("{}").unwrap();
        assert!(parsed.include_claude);
        let off: SkillSettings = serde_json::from_str(r#"{"include_claude":false}"#).unwrap();
        assert!(!off.include_claude);
    }

    #[test]
    fn every_switch_counts_when_several_change_at_once() {
        let dir = std::env::temp_dir().join(format!("noesys-test-skill-switches-{}", std::process::id()));
        let (file, names) = (&dir.join("skills.json"), ["a", "b", "c", "d", "e", "f"]);
        SkillSettings::update_in(file, |s| s.include_claude = false).unwrap();
        std::thread::scope(|all| {
            for name in names {
                all.spawn(move || {
                    // Off and on again, and off at last.
                    for off in [true, false].repeat(12).into_iter().chain([true]) {
                        SkillSettings::update_in(file, |s| {
                            s.disabled.retain(|n| n != name);
                            if off {
                                s.disabled.push(name.into());
                            }
                        })
                        .unwrap();
                        assert!(!SkillSettings::load_from(file).include_claude, "half a file was read");
                    }
                });
            }
        });
        let mut off = SkillSettings::load_from(file).disabled;
        off.sort();
        assert_eq!(off, names);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names() {
        assert!(valid_name("code-review"));
        assert!(!valid_name("../x"));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("a b"));
        assert_eq!(marker_name("<skill-invoked name=\"pdf\">\n…"), Some("pdf"));
    }
}
