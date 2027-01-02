//! The team: agents that a chat's model hands work to, each with a job, the tools it may
//! use and models of its own, so that the expensive model only does what needs it. The
//! user can also let one of them answer a chat.
//!
//! When an agent's model has nothing left to give, the next one in line goes on (see
//! `Router::ask`): its own models in order, the Task Model, then the models of the chat.

use crate::config::Config;
use crate::permissions::{class_of, Class};
use crate::types::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// What an agent may do. One never hands work to another that may do more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Read files, search, and look things up on the web.
    Read,
    /// Also run commands. It has no tools to edit files with.
    Run,
    /// Everything.
    All,
}

impl Access {
    pub fn allows(self, tool: &str) -> bool {
        match (self, class_of(tool)) {
            // It has no commands to look after.
            (Access::Read, _) if tool == "BashOutput" => false,
            (Access::All, _) | (_, Class::ReadOnly) => true,
            (Access::Read, _) => matches!(tool, "WebFetch" | "WebSearch" | "BrowserOpen" | "BrowserTab" | "TerminalRead"),
            // Nobody knows what an MCP tool changes, unless its server says that it doesn't.
            (Access::Run, class) => class == Class::Exec && !tool.starts_with("mcp__"),
        }
    }
}

/// `[agents.<name>]`: an agent of the user's own, or what is different about a built-in one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// What it is for. The chat's model chooses by this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How it is to work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Access>,
    /// The model it uses, then those that stand in for it. Empty: the Task Model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Member {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub tools: Access,
    pub models: Vec<String>,
    pub enabled: bool,
    pub builtin: bool,
}

/// Who hands work to the others: they may do no more than it does, and its models stand
/// in for theirs.
#[derive(Clone, Default)]
pub struct Asker {
    pub role: Option<Member>,
    pub models: Vec<String>,
}

/// Name, description, instructions, access, and whether it is on without a model of its own.
type Builtin = (&'static str, &'static str, &'static str, Access, bool);

const BUILTIN: [Builtin; 6] = [
    (
        "explorer",
        "Finds its way in the project: where things are, how parts fit together, what uses what.",
        "Find what you are asked about and report where it is. Search broadly first, with several names and spellings, \
         in tests and configuration too; then read what matters. Give facts with `path:line` and quote only the few \
         lines that count. Say what you looked for and did not find. Change nothing.",
        Access::Read,
        true,
    ),
    (
        "researcher",
        "Looks things up outside the project: documentation, web pages, how a library or an error works.",
        "Find the answer in good sources: official documentation, source code and release notes before blogs and forums. \
         Check that it fits the versions this project uses. Report the answer first, then what it rests on, with the \
         address of each page, and what remains unclear. Change nothing.",
        Access::Read,
        true,
    ),
    (
        "helper",
        "Does anything else that can be done on its own, such as running commands and summing up what they print.",
        "",
        Access::All,
        true,
    ),
    (
        "builder",
        "Writes code: one well-described change at a time, with its tests.",
        "Make the change you are asked for, all of it and nothing beyond it, in the style of the code around it. Build \
         it, run the tests that cover it, and fix what you broke. Report which files you changed, what you ran and what \
         came of it, and what you left open or had to decide yourself.",
        Access::All,
        false,
    ),
    (
        "reviewer",
        "Checks finished work for mistakes, with fresh eyes. Changes nothing.",
        "Look for real mistakes in the work you are shown: wrong results, missed cases, broken callers, security holes, \
         tests that prove nothing. Read the code around the change, and run the tests or the program where that settles \
         a doubt. Report what you found, the worst first, each with `path:line`, what goes wrong and when. If you find \
         nothing, say so; matters of taste are not mistakes. Change nothing.",
        Access::Run,
        false,
    ),
    (
        "advisor",
        "Thinks hard problems through: a design, a choice between ways, a bug nobody understands. Changes nothing.",
        "Think the problem through before you answer: read the code it is about, and question what you are told. Weigh \
         the ways to solve it and recommend one, with the reasons, the steps and the risks. Keep apart what you know and \
         what you only suspect. Change nothing.",
        Access::Read,
        false,
    ),
];

/// Who does the work when the chat's model names nobody.
const ANYBODY: &str = "helper";
/// The most models in one line. Each is asked before a reply fails.
pub const MAX_MODELS: usize = 8;

impl Member {
    fn new(name: &str, builtin: Option<&Builtin>, own: AgentConfig) -> Member {
        let models = own.models.unwrap_or_default();
        let text = |set: Option<String>, given: Option<&str>| set.unwrap_or_else(|| given.unwrap_or_default().to_string());
        Member {
            name: name.to_string(),
            description: text(own.description, builtin.map(|b| b.1)),
            instructions: text(own.instructions, builtin.map(|b| b.2)),
            tools: own.tools.or(builtin.map(|b| b.3)).unwrap_or(Access::Read),
            // The others wait until the user has chosen a model that is up to the job.
            enabled: own.enabled.unwrap_or(builtin.is_none_or(|b| b.4) || !models.is_empty()),
            models,
            builtin: builtin.is_some(),
        }
    }

    /// The models that are its own: those the user chose, else the Task Model.
    pub fn line(&self, cfg: &Config) -> Vec<String> {
        if self.models.is_empty() { vec![cfg.fast_model().to_string()] } else { self.models.clone() }
    }
}

/// The models that may give a reply, the first choice in front: those of the agent that
/// gives it, then the chat's `model` and those that stand in for it.
pub fn in_line(cfg: &Config, role: Option<&Member>, model: &str, backups: &[String]) -> Vec<String> {
    let own = role.map(|r| r.line(cfg)).unwrap_or_default();
    let mut all: Vec<String> = Vec::new();
    for m in own.iter().map(String::as_str).chain([model]).chain(backups.iter().map(String::as_str)) {
        if !all.iter().any(|a| a == m) {
            all.push(m.to_string());
        }
    }
    all
}

/// Everyone, also who is turned off: the built-in ones first.
pub fn all(cfg: &Config) -> Vec<Member> {
    let own = |name: &str| cfg.agents.get(name).cloned().unwrap_or_default();
    let builtin = BUILTIN.iter().map(|b| Member::new(b.0, Some(b), own(b.0)));
    let others = cfg.agents.iter().filter(|(name, _)| !is_builtin(name)).map(|(name, a)| Member::new(name, None, a.clone()));
    builtin.chain(others).collect()
}

pub fn is_builtin(name: &str) -> bool {
    BUILTIN.iter().any(|b| b.0 == name)
}

/// The agent of that name, if it is turned on.
pub fn find(cfg: &Config, name: &str) -> Option<Member> {
    all(cfg).into_iter().find(|m| m.name == name && m.enabled)
}

/// Those that work can be handed to: `by` the agent that answers the chat, or by the
/// chat's model itself.
pub fn helpers(cfg: &Config, by: Option<&Member>) -> Vec<Member> {
    all(cfg).into_iter().filter(|m| m.enabled && by.is_none_or(|b| m.tools <= b.tools && m.name != b.name)).collect()
}

/// Who of `helpers` is meant by the `agent` of a call.
pub fn choose(helpers: Vec<Member>, name: Option<&str>) -> Result<Member, String> {
    let names = helpers.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ");
    let wanted = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(ANYBODY);
    helpers.into_iter().find(|m| m.name == wanted).ok_or(match name {
        Some(_) => format!("there is no agent `{wanted}` here; choose one of: {names}"),
        None => format!("say which `agent` is to do it: {names}"),
    })
}

/// A name for an agent of the user's own.
pub fn valid_name(name: &str) -> bool {
    (1..=30).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && name.starts_with(|c: char| c.is_ascii_lowercase())
}

/// The tool that hands work over. `helpers` has at least one.
pub fn tool_spec(helpers: &[Member]) -> ToolSpec {
    let list: String = helpers
        .iter()
        .map(|m| {
            let may = match m.tools {
                Access::Read => "only reads",
                Access::Run => "reads and runs commands",
                Access::All => "can change files",
            };
            format!("\n- {}: {} ({may})", m.name, m.description.trim())
        })
        .collect();
    let mut required = vec!["description", "prompt"];
    if !helpers.iter().any(|m| m.name == ANYBODY) {
        required.insert(0, "agent");
    }
    ToolSpec {
        name: "Agent".into(),
        description: format!(
            "Hand a self-contained piece of work to one of your agents, which sends back a written report. Each works in a \
             context of its own, so yours stays small, and on a model of its own, often a cheaper one. It sees nothing of \
             this conversation: give it a complete, specific prompt with the paths, facts and limits it needs, and say what \
             to report. The agents:{list}"
        ),
        input_schema: json!({"type": "object", "properties": {
            "agent": {"type": "string", "enum": helpers.iter().map(|m| &m.name).collect::<Vec<_>>(), "description": "Who is to do it"},
            "description": {"type": "string", "description": "3-5 word task name"},
            "prompt": {"type": "string"}},
            "required": required, "additionalProperties": false}),
    }
}

/// What the instructions of an agent with helpers say about them.
pub const HAND_OVER: &str = "Hand work to your agents (the Agent tool) where one of them suits it: broad searches, well-described changes, \
     reviews. That keeps your own context small and saves the user money. Do yourself what takes only a step or two, \
     and what needs to know this conversation. Check what they report before you build on it.";

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(agents: &str) -> Config {
        toml::from_str(&format!("model = \"a/big\"\nfast_model = \"a/small\"\n{agents}")).unwrap()
    }

    fn names(members: &[Member]) -> Vec<&str> {
        members.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn who_writes_code_waits_for_a_model_of_its_own() {
        assert_eq!(names(&helpers(&cfg(""), None)), ["explorer", "researcher", "helper"]);
        let c = cfg("[agents.builder]\nmodels = [\"a/code\"]\n[agents.helper]\nenabled = false\n[agents.docs]\ndescription = \"Writes the manual\"\n[agents.reviewer]\nmodels = [\"a/code\"]\nenabled = false");
        let on = helpers(&c, None);
        assert_eq!(names(&on), ["explorer", "researcher", "builder", "docs"]);
        assert_eq!(on[2].line(&c), ["a/code"]);
        assert_eq!((on[3].line(&c), on[3].tools, on[3].builtin), (vec!["a/small".to_string()], Access::Read, false));
        // What isn't said about a built-in one stays as it is.
        assert!(on[2].description.starts_with("Writes code") && on[2].tools == Access::All);
        assert!(find(&c, "reviewer").is_none() && find(&c, "docs").is_some());
    }

    #[test]
    fn nobody_hands_work_to_one_that_may_do_more() {
        let c = cfg("[agents.builder]\nenabled = true\n[agents.reviewer]\nenabled = true\n[agents.advisor]\nenabled = true");
        let by = |name: &str| names(&helpers(&c, find(&c, name).as_ref())).join(" ");
        assert_eq!(by("advisor"), "explorer researcher");
        assert_eq!(by("reviewer"), "explorer researcher advisor");
        assert_eq!(by("builder"), "explorer researcher helper reviewer advisor");
        let may = |a: Access| ["Read", "WebFetch", "Bash", "PortScan", "Edit", "Write", "mcp__x__y", "TodoWrite"].map(|t| a.allows(t));
        assert_eq!(may(Access::Read), [true, true, false, false, false, false, false, true]);
        assert_eq!(may(Access::Run), [true, true, true, true, false, false, false, true]);
        assert_eq!(may(Access::All), [true; 8]);
    }

    #[test]
    fn a_call_without_a_name_is_for_anybody() {
        let c = cfg("");
        let ask = |c: &Config, name: Option<&str>| choose(helpers(c, None), name).map(|m| m.name);
        assert_eq!(ask(&c, None), Ok("helper".into()));
        assert_eq!(ask(&c, Some(" explorer ")), Ok("explorer".into()));
        assert_eq!(ask(&c, Some("builder")).unwrap_err(), "there is no agent `builder` here; choose one of: explorer, researcher, helper");
        let required = |c: &Config| tool_spec(&helpers(c, None)).input_schema["required"].to_string();
        assert_eq!(required(&c), r#"["description","prompt"]"#);
        let c = cfg("[agents.helper]\nenabled = false");
        assert_eq!(ask(&c, None).unwrap_err(), "say which `agent` is to do it: explorer, researcher");
        assert_eq!(required(&c), r#"["agent","description","prompt"]"#);
        assert!(["docs", "docs-2"].iter().all(|n| valid_name(n)) && !["", "Docs", "2docs", "a b", "ä"].iter().any(|n| valid_name(n)));
    }
}
