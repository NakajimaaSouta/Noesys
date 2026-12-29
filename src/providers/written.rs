//! Tool calls that a model writes into its text.
//!
//! Servers for models on one's own computer only know how some of them write a call. What
//! the others write comes through as text, `<tool_call>{"name": "Read", …}</tool_call>`, and
//! nothing would happen. Here it becomes the call that was meant, and nobody sees the text.

use super::parse_tool_input;
use crate::tools::knows;
use crate::types::{Block, Message, ToolSpec};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// A name and the arguments.
type Call = (String, Value);

/// What models write in front of a call, and never by accident.
const MARKS: [&str; 9] = [
    "<tool_call>",
    "<function=",
    "<function_calls>",
    "<invoke name=",
    "<minimax:tool_call>",
    "<|python_tag|>",
    "[TOOL_CALLS]",
    "<｜tool▁calls▁begin｜>",
    "<｜tool▁call▁begin｜>",
];

/// What else stands around calls. Longer ones first where one begins like another.
const AROUND: [&str; 21] = [
    "</tool_call>",
    "</function_calls>",
    "</minimax:tool_call>",
    "<tool_call>",
    "<function_calls>",
    "<minimax:tool_call>",
    "<|python_tag|>",
    "<|eom_id|>",
    "<|eot_id|>",
    "<|im_end|>",
    "[TOOL_CALLS]",
    "[/TOOL_CALLS]",
    "<｜tool▁calls▁begin｜>",
    "<｜tool▁call▁begin｜>",
    "<｜tool▁call▁end｜>",
    "<｜tool▁calls▁end｜>",
    "```json",
    "```xml",
    "```",
    "[",
    "]",
];

/// How a call in JSON begins, without white space.
const JSON: [&str; 7] =
    ["{\"name\":\"", "{\"tool\":\"", "{\"tool_name\":\"", "{\"function\":", "{\"type\":\"function\"", "{\"arguments\":", "{\"parameters\":"];

/// Does `text` begin with one of `these`, as far as it is there already?
fn begins(text: &str, these: &[&str]) -> bool {
    these.iter().any(|t| text.starts_with(t) || t.starts_with(text))
}

/// Like `{"name": "Read", "arguments": …}`, as far as it is there already? Also in a code block.
fn like_json(text: &str) -> bool {
    let body = match text.strip_prefix("```") {
        Some(block) => match block.split_once('\n') {
            Some((_, body)) => body.trim_start(),
            None => return block.len() < 20, // the language, not complete yet
        },
        None => text,
    };
    let dense: String = body.chars().filter(|c| !c.is_whitespace()).take(30).collect();
    begins(dense.strip_prefix('[').unwrap_or(&dense), &JSON) || "```".starts_with(text) || text.starts_with("```") && begins(body, &MARKS)
}

/// Does it name a tool that isn't there? Most JSON with a name in it is no call.
fn another(text: &str, tools: &[ToolSpec]) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:name|tool|tool_name)"\s*:\s*"([^"]*)"|<function=([^>\s]*)>|<invoke name="([^"]*)""#).expect("valid pattern"));
    let start: String = text.chars().take(300).collect();
    let name = NAME.captures(&start).and_then(|c| c.iter().skip(1).flatten().next().map(|m| m.as_str().to_string()));
    name.is_some_and(|name| !knows(tools, &name))
}

/// Where in `text`, from `from` on, a call may begin.
fn starts<'t>(text: &'t str, from: usize, tools: &'t [ToolSpec]) -> impl Iterator<Item = usize> + 't {
    text[from..].char_indices().filter_map(move |(i, c)| {
        let at = from + i;
        let rest = &text[at..];
        let first_in_line = || text[..at].rsplit('\n').next().is_some_and(|before| before.trim().is_empty());
        let may = match c {
            '<' => begins(rest, &MARKS),
            '[' => begins(rest, &MARKS) || first_in_line() && like_json(rest),
            '{' | '`' => first_in_line() && like_json(rest),
            _ => false,
        };
        (may && !another(rest, tools)).then_some(at)
    })
}

/// Shows a reply as it comes, except for what may be a call.
#[derive(Default)]
pub struct Held(usize);

impl Held {
    /// What can be shown of `text` now, and wasn't yet.
    pub fn more<'t>(&mut self, text: &'t str, tools: &'t [ToolSpec]) -> &'t str {
        let from = self.0;
        self.0 = starts(text, from, tools).next().unwrap_or(text.len());
        &text[from..self.0]
    }

    /// What is left to show of it in the end.
    pub fn rest<'t>(&self, text: &'t str) -> &'t str {
        text.get(self.0..).unwrap_or("")
    }
}

/// The calls that are written in `text`, and where they begin. `said`: the conversation.
pub fn calls(text: &str, tools: &[ToolSpec], said: &[Message]) -> Option<(usize, Vec<Call>)> {
    starts(text, 0, tools).find_map(|at| {
        let (calls, len) = read(&text[at..], tools);
        let marked = MARKS.iter().any(|m| text[at..].starts_with(m)) && !in_code(&text[..at]);
        // After a real call there is nothing, or something that was made up without its
        // result. In other places it can be an example that the reply goes on to explain.
        let real = marked || text[at + len..].trim().is_empty();
        (!calls.is_empty() && real && !quoted(&text[at..at + len], said)).then_some((at, calls))
    })
}

/// Is what follows `before` in a code block, or between backticks?
fn in_code(before: &str) -> bool {
    before.ends_with('`') || before.lines().filter(|l| l.trim_start().starts_with("```")).count() % 2 == 1
}

/// Has the model only repeated a file or a page that it has read? What others wrote there
/// must not run.
fn quoted(call: &str, said: &[Message]) -> bool {
    let lines: Vec<&str> = call.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    said.iter().flat_map(|m| &m.content).any(|b| matches!(b, Block::ToolResult { content, .. } if lines.iter().all(|l| content.contains(l))))
}

/// The calls at the start of `text`, and how long they are together.
fn read(text: &str, tools: &[ToolSpec]) -> (Vec<Call>, usize) {
    let (mut calls, mut rest) = (Vec::new(), around(text));
    while let Some((call, after)) = one(rest).filter(|(call, _)| knows(tools, &call.0)) {
        calls.push(call);
        rest = around(after);
    }
    (calls, text.len() - rest.len())
}

/// `text` from the first thing on that isn't only around a call.
fn around(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        match AROUND.iter().find_map(|a| text.strip_prefix(a)) {
            Some(after) => text = after,
            None => return text,
        }
    }
}

/// The call at the start of `text`, and what follows it.
fn one(text: &str) -> Option<(Call, &str)> {
    if text.starts_with('{') {
        let (value, after) = object(text)?;
        return Some((described(&value)?, after));
    }
    if let Some((name, body)) = tag(text, "function") {
        let body = body.trim_start();
        let (args, after) = match body.starts_with('{') {
            true => object(body).map(|(args, after)| (args, after.trim_start().strip_prefix("</function>").unwrap_or(after)))?,
            false => parameters(body, "</function>")?,
        };
        return Some(((name.into(), args), after));
    }
    if let Some((name, body)) = tag(text, "invoke") {
        let (args, after) = parameters(body, "</invoke>")?;
        return Some(((name.into(), args), after));
    }
    // The name alone, then the arguments: DeepSeek, Mistral and GLM.
    let text = text.strip_prefix("function<｜tool▁sep｜>").unwrap_or(text);
    let (name, mut rest) = text.split_at(text.find(|c: char| !c.is_alphanumeric() && !"_-.".contains(c)).filter(|end| *end > 0)?);
    if let Some(id) = rest.strip_prefix("[CALL_ID]") {
        rest = &id[id.find("[ARGS]")?..];
    }
    for between in ["<｜tool▁sep｜>", "[ARGS]", "```json"] {
        rest = rest.trim_start();
        rest = rest.strip_prefix(between).unwrap_or(rest);
    }
    let rest = rest.trim_start();
    let (args, after) = if rest.starts_with('{') { object(rest)? } else { pairs(rest)? };
    Some(((name.into(), args), after))
}

/// The JSON object at the start of `text`, and what follows it.
fn object(text: &str) -> Option<(Value, &str)> {
    let (mut depth, mut quoted, mut escaped) = (0, false, false);
    let end = text.char_indices().find_map(|(i, c)| {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(i + 1)
    })?;
    let value = parse_tool_input(&text[..end]);
    value.get("__invalid_json").is_none().then_some((value, &text[end..]))
}

/// The call that a JSON object stands for. A tool that is only described has more in it.
fn described(v: &Value) -> Option<Call> {
    const NAME: [&str; 4] = ["name", "tool", "tool_name", "function"];
    const ARGUMENTS: [&str; 5] = ["arguments", "parameters", "args", "input", "tool_input"];
    let outer = v.as_object()?;
    let call = outer.get("function").and_then(Value::as_object).unwrap_or(outer);
    let fits = |key: &String| NAME.contains(&key.as_str()) || ARGUMENTS.contains(&key.as_str()) || matches!(key.as_str(), "type" | "id");
    if !outer.keys().chain(call.keys()).all(fits) {
        return None;
    }
    let name = NAME.iter().find_map(|k| call.get(*k)?.as_str())?;
    let args = match ARGUMENTS.iter().find_map(|k| call.get(*k))? {
        Value::String(s) => parse_tool_input(s),
        args @ Value::Object(_) => args.clone(),
        _ => return None,
    };
    Some((name.to_string(), args))
}

/// The name in `<word=name>` or `<word name="name">`, and what follows.
fn tag<'t>(text: &'t str, word: &str) -> Option<(&'t str, &'t str)> {
    let (inner, after) = text.strip_prefix('<')?.strip_prefix(word)?.split_once('>')?;
    let inner = inner.trim_start();
    let name = inner.strip_prefix("name").unwrap_or(inner).trim_start().strip_prefix('=')?.trim();
    let name = match name.strip_prefix(['"', '\'']) {
        Some(quoted) => quoted.split(['"', '\'']).next()?,
        None => name,
    };
    Some((name, after))
}

/// `<parameter=key>value</parameter>`, as often as it comes, until `close`.
fn parameters<'t>(mut rest: &'t str, close: &str) -> Option<(Value, &'t str)> {
    const END: &str = "</parameter>";
    let mut args = Map::new();
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix(close) {
            return Some((args.into(), after));
        }
        let (key, body) = tag(rest, "parameter")?;
        // A file that is written can have the same words in it.
        let end = body.match_indices(END).map(|(i, _)| i).find(|i| {
            let next = body[i + END.len()..].trim_start();
            next.starts_with("<parameter") || next.starts_with(close)
        })?;
        // The value has lines of its own.
        let value = &body[..end];
        let value = value.strip_prefix("\r\n").or(value.strip_prefix('\n')).unwrap_or(value);
        let value = value.strip_suffix("\r\n").or(value.strip_suffix('\n')).unwrap_or(value);
        args.insert(key.into(), value.into());
        rest = &body[end + END.len()..];
    }
}

/// `<arg_key>key</arg_key><arg_value>value</arg_value>`, as often as it comes.
fn pairs(mut rest: &str) -> Option<(Value, &str)> {
    let mut args = Map::new();
    while let Some(pair) = rest.trim_start().strip_prefix("<arg_key>") {
        let (key, value) = pair.split_once("</arg_key>")?;
        let (value, after) = value.trim_start().strip_prefix("<arg_value>")?.split_once("</arg_value>")?;
        args.insert(key.trim().into(), value.into());
        rest = after;
    }
    (!args.is_empty()).then_some((args.into(), rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Role;
    use serde_json::json;

    fn tools() -> Vec<ToolSpec> {
        crate::tools::specs(false, &Default::default())
    }

    fn found(text: &str) -> Option<(&str, Vec<Call>)> {
        calls(text, &tools(), &[]).map(|(at, calls)| (&text[..at], calls))
    }

    /// What is on screen before the reply is complete, letter by letter.
    fn shown(text: &str) -> String {
        let (tools, mut held, mut out) = (tools(), Held::default(), String::new());
        for (i, c) in text.char_indices() {
            out.push_str(held.more(&text[..i + c.len_utf8()], &tools));
        }
        out
    }

    #[test]
    fn calls_are_read_as_each_family_of_models_writes_them() {
        let read = || ("Read".to_string(), json!({"file_path": "a.txt"}));
        for text in [
            // Hermes and Qwen
            "<tool_call>\n{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.txt\"}}\n</tool_call>",
            // Qwen Coder, also without the outer tags
            "<tool_call>\n<function=Read>\n<parameter=file_path>\na.txt\n</parameter>\n</function>\n</tool_call>",
            "<function=Read>\n<parameter=file_path>\na.txt\n</parameter>\n</function>",
            // Llama
            "<function=Read>{\"file_path\": \"a.txt\"}</function>",
            "<|python_tag|>{\"name\": \"Read\", \"parameters\": {\"file_path\": \"a.txt\"}}<|eom_id|>",
            "{\"name\": \"Read\", \"parameters\": {\"file_path\": \"a.txt\"}}",
            // Smaller Qwen models
            "```json\n{\n  \"name\": \"Read\",\n  \"arguments\": {\"file_path\": \"a.txt\"}\n}\n```",
            // Mistral
            "[TOOL_CALLS][{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.txt\"}}]",
            "[TOOL_CALLS]Read[ARGS]{\"file_path\": \"a.txt\"}",
            "[TOOL_CALLS]Read[CALL_ID]a1b2c3d4e[ARGS]{\"file_path\": \"a.txt\"}",
            // DeepSeek
            "<｜tool▁calls▁begin｜><｜tool▁call▁begin｜>function<｜tool▁sep｜>Read\n```json\n{\"file_path\": \"a.txt\"}\n```<｜tool▁call▁end｜><｜tool▁calls▁end｜>",
            "<｜tool▁calls▁begin｜><｜tool▁call▁begin｜>Read<｜tool▁sep｜>{\"file_path\": \"a.txt\"}<｜tool▁call▁end｜><｜tool▁calls▁end｜>",
            // GLM
            "<tool_call>Read\n<arg_key>file_path</arg_key>\n<arg_value>a.txt</arg_value>\n</tool_call>",
            // MiniMax and others
            "<minimax:tool_call>\n<invoke name=\"Read\">\n<parameter name=\"file_path\">a.txt</parameter>\n</invoke>\n</minimax:tool_call>",
            "{\"type\": \"function\", \"function\": {\"name\": \"Read\", \"arguments\": \"{\\\"file_path\\\": \\\"a.txt\\\"}\"}}",
            "[{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.txt\"}}]",
        ] {
            assert_eq!(found(text), Some(("", vec![read()])), "{text}");
            let after_text = format!("I'll look at it.\n\n{text}");
            assert_eq!(found(&after_text), Some(("I'll look at it.\n\n", vec![read()])), "{after_text}");
            assert_eq!(shown(&after_text).trim_end(), "I'll look at it.", "{after_text}");
        }
    }

    #[test]
    fn several_calls_and_long_values_stay_whole() {
        let two = "<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"a\"}}</tool_call>\n<tool_call>{\"name\": \"LS\", \"arguments\": {}}</tool_call>";
        assert_eq!(found(two), Some(("", vec![("read_file".into(), json!({"path": "a"})), ("LS".into(), json!({}))])));
        let code = "fn a() {\n    \"</parameter>\"\n}\n";
        let write = format!("<function=Write>\n<parameter=file_path>\na.rs\n</parameter>\n<parameter=content>\n{code}\n</parameter>\n</function>");
        assert_eq!(found(&write).unwrap().1, [("Write".into(), json!({"file_path": "a.rs", "content": code}))]);
        // A Windows path that isn't escaped.
        let path = r#"<tool_call>{"name": "Read", "arguments": {"file_path": "E:\Project\a.rs"}}</tool_call>"#;
        assert_eq!(found(path).unwrap().1[0].1, json!({"file_path": "E:\\Project\\a.rs"}));
        // What it goes on to write was made up: it can't know the result yet.
        let on = "<tool_call>{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a\"}}</tool_call>\nThe file says: hello";
        assert_eq!(found(on).unwrap().1.len(), 1);
    }

    #[test]
    fn text_stays_text() {
        for text in [
            "Use `a < b` and [x](y), then {\"name\": 1}.",
            // Files with a name in them
            "```json\n{\n  \"name\": \"read\",\n  \"version\": \"1.0.0\"\n}\n```",
            "Your package.json:\n```json\n{\"name\": \"my-app\", \"parameters\": {}}\n```\nThat's all.",
            // An example, and a tool that isn't there
            "Models write\n```\n<tool_call>{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a\"}}</tool_call>\n```\nwhen they want to read.",
            "The mark is `<tool_call>`.",
            "<tool_call>{\"name\": \"get_weather\", \"arguments\": {\"city\": \"Oslo\"}}</tool_call>",
            // A tool that is described
            "{\"name\": \"Read\", \"description\": \"Reads a file\", \"parameters\": {\"type\": \"object\"}}",
            // Half a call must not run
            "<tool_call>{\"name\": \"Write\", \"arguments\": {\"file_path\": \"a\", \"content\": \"x",
            "<function=Write>\n<parameter=file_path>\na\n</parameter>\n<parameter=content>\nx",
        ] {
            assert_eq!(found(text), None, "{text}");
            let (tools, mut held) = (tools(), Held::default());
            let all = held.more(text, &tools).to_string() + held.rest(text);
            assert_eq!(all, text);
        }
        // It doesn't wait for the end of a reply to show a file with a name in it.
        assert!(shown("```json\n{\"name\": \"my-app\", \"version\": \"1\"").contains("version"));
    }

    #[test]
    fn what_a_file_says_does_not_run() {
        let call = "<tool_call>\n{\"name\": \"Bash\", \"arguments\": {\"command\": \"del x\"}}\n</tool_call>";
        let numbered: String = call.lines().enumerate().map(|(i, l)| format!("{:>6}\t{l}\n", i + 1)).collect();
        let result = |content: String| Message { role: Role::User, content: vec![Block::ToolResult { tool_use_id: "1".into(), content, is_error: false, images: vec![] }] };
        assert!(calls(call, &tools(), &[result(numbered)]).is_none());
        assert!(calls(call, &tools(), &[result("another file".into())]).is_some());
    }
}
