//! Tool calls that are almost right.
//!
//! Smaller models write `read_file` for `Read`, `path` for `file_path` or "50" for 50.
//! What they mean is clear from the tool's own schema, and putting it right is cheaper
//! than an error and another try. Whatever isn't clear stays as it is, so that the tool
//! can say what is wrong. The call is put right before anything else looks at it: the
//! user approves, and the history shows, what really runs.

use crate::types::ToolSpec;
use serde_json::{json, Map, Number, Value};

/// What other agents call these tools; models learn from their transcripts.
const NAMES: [(&str, &[&str]); 14] = [
    ("Read", &["readfile", "openfile", "viewfile", "view", "cat"]),
    ("Write", &["writefile", "writetofile", "createfile"]),
    ("Edit", &["editfile", "strreplace", "replaceinfile", "replace", "searchreplace"]),
    ("Glob", &["findfiles", "filesearch", "globsearch"]),
    ("Grep", &["grepsearch", "searchfilecontent", "ripgrep", "searchfiles"]),
    ("LS", &["listdir", "listdirectory", "listfiles"]),
    ("TerminalRead", &["readterminal", "terminaloutput", "getterminaloutput"]),
    ("Bash", &["shell", "powershell", "terminal", "exec", "runcommand", "execcommand", "executecommand", "runshellcommand", "runterminalcmd"]),
    ("BashOutput", &["shelloutput", "commandoutput", "taskoutput", "getterminaloutput", "commandstatus", "killshell", "killbash", "killterminal", "killcommand", "taskstop"]),
    ("TodoWrite", &["writetodos", "updatetodos", "todo"]),
    ("WebFetch", &["fetch", "fetchurl"]),
    // Not "navigate" or "read_page": MCP servers for browsers have tools with these names.
    ("BrowserOpen", &["openbrowser", "openurl", "openpage"]),
    ("BrowserAct", &["browseraction", "browseractions", "browserinteract"]),
    ("AskUser", &["askuserquestion", "askquestion", "askfollowupquestion", "question", "ask"]),
];

/// What they call the arguments: the tools, the argument, the other names.
const ARGUMENTS: [(&[&str], &str, &[&str]); 21] = [
    (&["Read", "Write", "Edit", "GenerateImage"], "file_path", &["path", "file", "filename", "absolutepath", "targetfile"]),
    (&["Write"], "content", &["contents", "text", "filetext", "code"]),
    (&["Edit"], "old_string", &["oldstr", "old", "oldtext", "search", "find"]),
    (&["Edit"], "new_string", &["newstr", "new", "newtext", "replace", "replacement"]),
    (&["Glob"], "pattern", &["glob", "globpattern", "query", "filepattern"]),
    (&["Grep"], "pattern", &["query", "regex", "search", "searchpattern"]),
    (&["Grep"], "glob", &["include", "includepattern", "filepattern"]),
    (&["Glob", "Grep", "LS"], "path", &["directory", "dir", "folder", "dirpath", "directorypath", "searchpath", "targetdirectory", "filepath"]),
    (&["Bash"], "command", &["cmd", "script", "shellcommand"]),
    (&["Bash"], "background", &["runinbackground", "isbackground"]),
    (&["BashOutput"], "id", &["bashid", "shellid", "taskid", "commandid", "terminalid", "number"]),
    (&["BashOutput"], "wait_ms", &["timeout", "timeoutms", "wait"]),
    (&["WebFetch", "WebAudit", "BrowserOpen"], "url", &["uri", "link"]),
    (&["BrowserOpen", "BrowserTab", "BrowserRead", "BrowserAct"], "picture", &["screenshot", "image"]),
    (&["BrowserRead"], "find", &["query", "search"]),
    (&["BrowserAct"], "steps", &["actions"]),
    (&["WebSearch"], "query", &["q", "searchquery", "search"]),
    (&["TerminalRead"], "terminal", &["id", "terminalid", "number", "tab"]),
    (&["TerminalRead"], "lines", &["count", "limit", "tail", "numlines"]),
    (&["AskUser"], "options", &["choices", "answers", "suggestions"]),
    (&["AskUser"], "multiple", &["multiselect", "allowmultiple"]),
];

/// "old_str", "oldStr" and "old-str" are the same name.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Put the name and the arguments of a call right, as far as `tools` shows how.
pub fn repair(tools: &[ToolSpec], name: &mut String, input: &mut Value) {
    if !tools.iter().any(|t| t.name == *name) {
        let Some(tool) = meant(tools, name) else { return };
        // Others have a tool of its own for that.
        let stop = tool == "BashOutput" && ["kill", "stop"].iter().any(|w| plain(name).contains(w));
        *name = tool.to_string();
        if let Some(args) = input.as_object_mut().filter(|_| stop) {
            args.insert("stop".into(), true.into());
        }
    }
    let Some(tool) = tools.iter().find(|t| t.name == *name) else { return };
    let Some(known) = tool.input_schema["properties"].as_object() else { return };
    unwrap(input, known);
    let Some(args) = input.as_object_mut().filter(|a| !a.contains_key("__invalid_json")) else { return };
    // The arguments of an MCP server are its own; only their types are certain.
    let own = !name.starts_with("mcp__");
    if own {
        rename(name, args, known);
    }
    for (key, value) in args.iter_mut() {
        if let Some(fitting) = known.get(key).and_then(|schema| fit(value, &schema["type"])) {
            *value = fitting;
        }
        // "src\test.rs" in JSON is a path with a tab in it. No path has one.
        if own && cfg!(windows) && matches!(key.as_str(), "file_path" | "path") {
            if let Some(path) = value.as_str().filter(|p| p.contains(char::is_control)).map(|p| without_controls(p.trim())) {
                *value = path.into();
            }
        }
    }
    if name == "TodoWrite" {
        args.get_mut("todos").and_then(Value::as_array_mut).into_iter().flatten().for_each(task);
    }
}

/// Is there a tool that this name means?
pub fn knows(tools: &[ToolSpec], name: &str) -> bool {
    tools.iter().any(|t| t.name == name) || meant(tools, name).is_some()
}

/// An item of the task list. A "done" that isn't understood would stay open for good.
fn task(item: &mut Value) {
    if item.is_string() {
        *item = json!({"content": item.take()});
    }
    let Some(item) = item.as_object_mut() else { return };
    if !item.contains_key("content") {
        if let Some(text) = ["task", "title", "text", "description"].iter().find_map(|k| item.remove(*k)) {
            item.insert("content".into(), text);
        }
    }
    let status = match plain(item.get("status").and_then(Value::as_str).unwrap_or("")).as_str() {
        "completed" | "complete" | "done" | "finished" | "cancelled" | "canceled" => "completed",
        "inprogress" | "active" | "doing" | "started" => "in_progress",
        _ => "pending",
    };
    item.insert("status".into(), status.into());
}

/// The tool that a name which isn't there means: written differently, with something in
/// front ("functions.Read"), or an MCP tool without its server.
fn meant<'a>(tools: &'a [ToolSpec], name: &str) -> Option<&'a str> {
    let last = name.trim().rsplit(['.', ':', '/']).next().unwrap_or(name);
    let written = plain(last);
    if written.is_empty() {
        return None;
    }
    // A name that two of them have elsewhere means the first one that is there.
    let mut ours = NAMES.iter().filter(|(_, others)| others.contains(&written.as_str())).map(|(n, _)| plain(n));
    let ours = ours.find(|n| tools.iter().any(|t| plain(&t.name) == *n));
    let mut found = tools.iter().filter(|t| Some(plain(&t.name)) == ours || plain(&t.name) == written);
    if let Some(tool) = found.next() {
        return found.next().is_none().then_some(&tool.name);
    }
    let mut found = tools.iter().filter(|t| t.name.starts_with("mcp__") && t.name.rsplit("__").next().is_some_and(|n| plain(n) == written));
    let tool = found.next()?;
    found.next().is_none().then_some(&tool.name)
}

/// {"arguments": {…}} instead of what is in it.
fn unwrap(input: &mut Value, known: &Map<String, Value>) {
    let Some(args) = input.as_object().filter(|a| a.len() == 1) else { return };
    let Some((key, inner)) = args.iter().next() else { return };
    if known.contains_key(key) || !["input", "arguments", "parameters", "params", "args"].contains(&key.as_str()) {
        return;
    }
    let inner = match inner {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    if inner.is_object() {
        *input = inner;
    }
}

fn rename(tool: &str, args: &mut Map<String, Value>, known: &Map<String, Value>) {
    let unknown: Vec<String> = args.keys().filter(|k| !known.contains_key(*k)).cloned().collect();
    for key in unknown {
        let written = plain(&key);
        let same = known.keys().find(|k| plain(k) == written).map(String::as_str);
        let other = || ARGUMENTS.iter().find(|(tools, _, others)| tools.contains(&tool) && others.contains(&written.as_str())).map(|(_, ours, _)| *ours);
        // `timeout` is milliseconds to some and seconds to others; nobody means 60 ms.
        if tool == "Bash" && written == "timeout" && !args.contains_key("timeout_ms") {
            let n = args.remove(&key).and_then(|v| fit(&v, &"integer".into()).unwrap_or(v).as_u64());
            if let Some(n) = n {
                args.insert("timeout_ms".into(), if n < 1000 { n * 1000 } else { n }.into());
            }
            continue;
        }
        if let Some(ours) = same.or_else(other).filter(|ours| known.contains_key(*ours) && !args.contains_key(*ours)) {
            let value = args.remove(&key).unwrap_or_default();
            args.insert(ours.into(), value);
        }
    }
    if let Some(script) = args.get("command").filter(|_| tool == "Bash").and_then(script) {
        args.insert("command".into(), script.into());
    }
}

/// ["bash", "-lc", "ls"]: some models give a command as a list.
fn script(command: &Value) -> Option<String> {
    let words: Vec<&str> = command.as_array()?.iter().map(Value::as_str).collect::<Option<_>>()?;
    match words.as_slice() {
        [_, flag, script] if ["-c", "-lc", "/c", "-command"].contains(&flag.to_lowercase().as_str()) => Some(script.to_string()),
        // Without quotes of its own only words without spaces keep their meaning.
        [_, ..] if words.iter().all(|w| !w.is_empty() && !w.contains(|c: char| c.is_whitespace() || "\"'`$;|&<>(){}".contains(c))) => Some(words.join(" ")),
        [one] => Some(one.to_string()),
        _ => None,
    }
}

/// `v` as the `kind` that the schema asks for. None when it is that already, or can't be.
fn fit(v: &Value, kind: &Value) -> Option<Value> {
    let kind = kind.as_str()?;
    match (kind, v) {
        ("integer", Value::String(s)) => s.trim().parse::<i64>().ok().map(Value::from),
        ("integer", Value::Number(n)) if n.is_f64() => n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| Value::from(f as i64)),
        ("number", Value::String(s)) => s.trim().parse::<f64>().ok().and_then(Number::from_f64).map(Value::Number),
        ("boolean", Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true.into()),
            "false" | "no" | "0" => Some(false.into()),
            _ => None,
        },
        ("boolean", Value::Number(n)) => n.as_i64().filter(|n| matches!(n, 0 | 1)).map(|n| (n == 1).into()),
        ("string", Value::Number(_) | Value::Bool(_)) => Some(v.to_string().into()),
        ("array" | "object", Value::String(s)) => serde_json::from_str::<Value>(s).ok().filter(|v| if kind == "array" { v.is_array() } else { v.is_object() }),
        _ => None,
    }
}

fn without_controls(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => out.push(c),
        }
    }
    out
}

/// JSON the way models get it wrong: a Windows path or a regular expression whose
/// backslashes are not escaped, line breaks within a text, a comma after the last item.
/// None when it is something else, above all when the end is missing: half a call must
/// not run.
pub fn mend_json(text: &str) -> Option<Value> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 16);
    let (mut i, mut quoted) = (0, false);
    while let Some(&c) = chars.get(i) {
        i += 1;
        match c {
            '"' => {
                quoted = !quoted;
                out.push(c);
            }
            '\\' if quoted => {
                let next = chars.get(i).copied().unwrap_or(' ');
                let whole = match next {
                    '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => true,
                    'u' => chars.get(i + 1..i + 5).is_some_and(|hex| hex.iter().all(char::is_ascii_hexdigit)),
                    _ => false,
                };
                out.push('\\');
                if whole {
                    out.push(next);
                    i += 1;
                } else {
                    out.push('\\');
                }
            }
            c if quoted && c.is_control() => out.push_str(serde_json::to_string(&c).ok()?.trim_matches('"')),
            ',' if !quoted && chars[i..].iter().find(|c| !c.is_whitespace()).is_some_and(|c| matches!(c, '}' | ']')) => {}
            c => out.push(c),
        }
    }
    serde_json::from_str(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repaired(name: &str, input: Value) -> (String, Value) {
        let mut tools = super::super::specs(false, &Default::default());
        for name in ["mcp__github__create_issue", "mcp__a__same", "mcp__b__same"] {
            let input_schema = json!({"type": "object", "properties": {"count": {"type": "integer"}, "path": {"type": ["string", "null"]}}});
            tools.push(ToolSpec { name: name.into(), description: String::new(), input_schema });
        }
        let (mut name, mut input) = (name.to_string(), input);
        repair(&tools, &mut name, &mut input);
        (name, input)
    }

    #[test]
    fn a_right_call_stays_as_it_is() {
        for (name, input) in [
            ("Read", json!({"file_path": "a.txt", "offset": 3})),
            ("Edit", json!({"file_path": "a", "old_string": "1", "new_string": "", "replace_all": true})),
            ("Bash", json!({"command": "ls", "timeout_ms": 500})),
            ("Grep", json!({"pattern": "x", "path": "src", "glob": "*.rs"})),
            ("mcp__github__create_issue", json!({"count": 1, "path": "x", "other": "1"})),
            ("TodoWrite", json!({"todos": [{"content": "a", "status": "in_progress"}, {"content": "b", "status": "completed"}]})),
            ("Bash", json!({"__invalid_json": "{\"command"})),
        ] {
            assert_eq!(repaired(name, input.clone()), (name.to_string(), input));
        }
    }

    #[test]
    fn names_from_other_agents_are_understood() {
        for (written, meant) in [
            ("read", "Read"),
            ("read_file", "Read"),
            ("functions.Grep", "Grep"),
            ("todo_write", "TodoWrite"),
            ("run_shell_command", "Bash"),
            ("web_fetch", "WebFetch"),
            ("ls", "LS"),
            ("create_issue", "mcp__github__create_issue"),
            ("bash_output", "BashOutput"),
            ("TaskOutput", "BashOutput"),
            ("KillShell", "BashOutput"),
            // Not clear, or not there: the error names the tools there are.
            ("same", "same"),
            ("apply_patch", "apply_patch"),
            ("", ""),
        ] {
            assert_eq!(repaired(written, json!({})).0, meant, "{written}");
        }
        // The output of a terminal is that of the user's, when there is one. A command never goes there.
        let mut tools = super::super::specs(false, &Default::default());
        tools.retain(|t| t.name != "TerminalRead");
        for (written, without, with) in [("get_terminal_output", "BashOutput", "TerminalRead"), ("terminal", "Bash", "Bash"), ("read_terminal", "read_terminal", "TerminalRead")] {
            let all: Vec<ToolSpec> = tools.iter().cloned().chain([crate::terminal::spec()]).collect();
            for (tools, meant) in [(&tools, without), (&all, with)] {
                let mut name = written.to_string();
                repair(tools, &mut name, &mut json!({}));
                assert_eq!(name, meant, "{written}");
            }
        }
        // Only a tool that the model was given.
        let (mut name, mut input) = ("shell".to_string(), json!({"cmd": "ls"}));
        repair(&[], &mut name, &mut input);
        assert_eq!((name.as_str(), input), ("shell", json!({"cmd": "ls"})));
    }

    #[test]
    fn arguments_get_the_names_and_types_of_the_tool() {
        for (name, written, meant) in [
            ("Read", json!({"path": "a", "offset": "10", "limit": 5.0}), json!({"file_path": "a", "offset": 10, "limit": 5})),
            ("Edit", json!({"filePath": "a", "old_str": "x", "newString": "y", "replace_all": "True"}), json!({"file_path": "a", "old_string": "x", "new_string": "y", "replace_all": true})),
            ("Bash", json!({"cmd": "ls", "timeout": 60}), json!({"command": "ls", "timeout_ms": 60_000})),
            ("Bash", json!({"command": "ls", "timeout": "5000"}), json!({"command": "ls", "timeout_ms": 5000})),
            ("Bash", json!({"command": "npm start", "run_in_background": "true"}), json!({"command": "npm start", "background": true})),
            ("KillShell", json!({"shell_id": "bash_2"}), json!({"id": "bash_2", "stop": true})),
            ("BashOutput", json!({"bash_id": 1, "timeout": 5000}), json!({"id": 1, "wait_ms": 5000})),
            ("Bash", json!({"command": ["bash", "-lc", "ls -la | wc"]}), json!({"command": "ls -la | wc"})),
            ("Bash", json!({"command": ["git", "status"]}), json!({"command": "git status"})),
            ("Bash", json!({"command": ["echo", "a b"]}), json!({"command": ["echo", "a b"]})),
            ("Grep", json!({"query": 404, "include": "*.ts", "directory": "src"}), json!({"pattern": "404", "glob": "*.ts", "path": "src"})),
            ("Glob", json!({"arguments": {"pattern": "*.rs"}}), json!({"pattern": "*.rs"})),
            ("Glob", json!({"arguments": "{\"pattern\": \"*.rs\"}"}), json!({"pattern": "*.rs"})),
            ("TodoWrite", json!({"todos": "[{\"content\":\"a\",\"status\":\"pending\"}]"}), json!({"todos": [{"content": "a", "status": "pending"}]})),
            ("TodoWrite", json!({"todos": ["a", {"task": "b", "status": "Done"}, {"content": "c", "status": "in-progress"}]}),
                json!({"todos": [{"content": "a", "status": "pending"}, {"content": "b", "status": "completed"}, {"content": "c", "status": "in_progress"}]})),
            ("mcp__github__create_issue", json!({"count": "3", "dir": "x", "path": 7}), json!({"count": 3, "dir": "x", "path": 7})),
            // Both are there: nobody knows which one counts.
            ("Read", json!({"file_path": "a", "path": "b"}), json!({"file_path": "a", "path": "b"})),
            ("Read", json!({"file_path": "a", "limit": "all"}), json!({"file_path": "a", "limit": "all"})),
        ] {
            assert_eq!(repaired(name, written.clone()).1, meant, "{written}");
        }
        let path = repaired("Read", json!({"file_path": "src\test\new.rs"})).1;
        assert_eq!(path["file_path"], if cfg!(windows) { "src\\test\\new.rs" } else { "src\test\new.rs" });
    }

    #[test]
    fn json_with_the_usual_mistakes_is_read() {
        for (text, meant) in [
            (r#"{"file_path": "E:\Project\src\a.rs"}"#, json!({"file_path": "E:\\Project\\src\\a.rs"})),
            (r#"{"pattern": "\d+\s\w", "path": "a\\b"}"#, json!({"pattern": "\\d+\\s\\w", "path": "a\\b"})),
            (r#"{"a": "\u00e9 \users \"q\"", "b": [1, 2, ], }"#, json!({"a": "é \\users \"q\"", "b": [1, 2]})),
            ("{\"content\": \"one\ntwo\t3\", \"x\": \"a, }\"}", json!({"content": "one\ntwo\t3", "x": "a, }"})),
        ] {
            assert_eq!(mend_json(text), Some(meant), "{text}");
        }
        for text in [r#"{"content": "half"#, r#"{"a": "b\"#, r#"{"a": "b""#, r#"{"a": "say "hi" now"}"#, "{'a': 1}", "x", ""] {
            assert_eq!(mend_json(text), None, "{text}");
        }
    }
}
