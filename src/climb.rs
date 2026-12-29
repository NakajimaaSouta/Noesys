//! Climb: answer with the cheapest model on a list, and move up only when the
//! tests say that its work is wrong.
//!
//! "climb" can be chosen like a model. The web UI then tries the models of
//! `[climb]` in order: a reply that changed code is judged by the tests that ran
//! (see proof.rs), and Noesys runs them itself when the model didn't. After a
//! failure its changes are undone and the next model starts from the same files,
//! told what went wrong. Elsewhere, as in the terminal, "climb" is the first model.

use crate::agent::{wait_cancel, Sink};
use crate::proof::{self, Kind, Outcome, Proof};
use crate::router::Router;
use crate::tools::{self, ToolCtx};
use crate::types::Usage;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

/// The name to choose it by, in place of "provider/model".
pub const NAME: &str = "climb";
pub const MAX_MODELS: usize = 8;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Ladder {
    /// Cheapest first.
    #[serde(default)]
    pub models: Vec<String>,
}

// ---------------------------------------------------------------- what it costs

/// Dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Input read from the provider's cache; a tenth of `input` unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<f64>,
}

impl Price {
    pub fn valid(&self) -> bool {
        [Some(self.input), Some(self.output), self.cached].iter().flatten().all(|n| n.is_finite() && (0.0..=100_000.0).contains(n))
    }
}

/// A model's name without the date of its version: "claude-haiku-4-5-20251001".
pub fn undated(id: &str) -> &str {
    match id.rsplit_once('-') {
        Some((name, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => id,
    }
}

/// The list price of a Claude model, December 2026.
fn claude_price(id: &str) -> Option<Price> {
    let (input, output, cached) = match undated(id) {
        "claude-fable-5-2" | "claude-mythos-5-2" => (8.0, 40.0, 0.2),
        "claude-fable-5-1" | "claude-mythos-5-1" => (10.0, 50.0, 0.25),
        "claude-fable-5" | "claude-mythos-5" => (10.0, 50.0, 1.0),
        "claude-opus-5-6" | "claude-opus-5-5" => (4.0, 20.0, 0.2),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" | "claude-opus-4-5" => (5.0, 25.0, 0.5),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => (2.0, 10.0, 0.1),
        "claude-sonnet-5" => (2.0, 10.0, 0.2),
        "claude-opus-4-1" | "claude-opus-4" => (15.0, 75.0, 1.5),
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" => (3.0, 15.0, 0.3),
        "claude-haiku-5-5" => (0.1, 0.5, 0.01),
        "claude-haiku-4-5" => (1.0, 5.0, 0.1),
        _ => return None,
    };
    Some(Price { input, output, cached: Some(cached) })
}

/// The price Noesys knows without being told: Claude's, and models on this computer are free.
pub fn known_price(router: &Router, model: &str) -> Option<Price> {
    let target = router.canonical(model).ok()?;
    let (provider, id) = target.split_once('/')?;
    claude_price(id.rsplit('/').next()?).or_else(|| {
        let url = &router.providers.get(provider)?.cfg.base_url;
        let local = ["://127.0.0.1", "://localhost", "://[::1]"].iter().any(|h| url.contains(h));
        local.then_some(Price { input: 0.0, output: 0.0, cached: None })
    })
}

/// What `calls` to `model` cost in dollars; None when its price isn't known.
pub fn cost(router: &Router, model: &str, calls: &[Usage]) -> Option<f64> {
    let target = router.canonical(model).ok()?;
    // A price can also be set for an alias of the model that answered.
    let alias = || router.prices.iter().find(|(name, _)| router.canonical(name).is_ok_and(|c| c == target)).map(|(_, p)| p);
    let own = router.prices.get(model).or_else(|| router.prices.get(&target)).or_else(alias).copied();
    let price = own.or_else(|| known_price(router, model))?;
    let cached = price.cached.unwrap_or(price.input / 10.0);
    let call = |u: &Usage| {
        let fresh = u.input_tokens.saturating_sub(u.cache_read_tokens + u.cache_write_tokens) as f64;
        let dollars = fresh * price.input
            + u.cache_write_tokens as f64 * price.input * 1.25
            + u.cache_read_tokens as f64 * cached
            + u.output_tokens as f64 * price.output;
        // Claude Haiku 5.5 costs five times as much for a long prompt.
        let long = own.is_none() && undated(&target).ends_with("/claude-haiku-5-5") && u.input_tokens > 100_000;
        dollars / 1e6 * if long { 5.0 } else { 1.0 }
    };
    Some(calls.iter().map(call).sum())
}

/// The same for the calls of a reply that several models may have worked on.
pub fn cost_of(router: &Router, calls: &[(String, Usage)]) -> Option<f64> {
    calls.iter().map(|(model, tokens)| cost(router, model, &[*tokens])).sum()
}

// ---------------------------------------------------------------- what happened

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// The tests pass.
    Passed,
    /// No code was changed, so there was nothing to test.
    Answered,
    /// Code was changed, but the tests gave no answer (see `why`).
    Unchecked,
    /// A test or build failed; `why` is the command.
    Failed,
    /// The model could not be used.
    Error,
    Stopped,
}

/// One model's try at a message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub model: String,
    pub ended: Ended,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// Dollars, when the price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

/// How a reply came about, kept with the chat.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Climb {
    /// The messages the reply spans, as in `TurnMark`.
    pub start: usize,
    pub end: usize,
    pub attempts: Vec<Attempt>,
    /// The last model of the list.
    pub top: String,
    /// About how many dollars less than with `top` from the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<f64>,
}

impl Climb {
    /// `last`: the calls of the attempt that was kept.
    pub fn new(router: &Router, ladder: &[String], attempts: Vec<Attempt>, last: &[Usage], start: usize, end: usize) -> Climb {
        let top = ladder.last().cloned().unwrap_or_default();
        // The best guess for the top model: the same tokens at its price.
        let spent: Option<f64> = attempts.iter().map(|a| a.cost).sum();
        let good = attempts.last().is_some_and(|a| a.model != top && matches!(a.ended, Ended::Passed | Ended::Answered | Ended::Unchecked));
        let saved = if good { cost(router, &top, last).zip(spent).map(|(t, s)| t - s).filter(|d| *d > 0.0) } else { None };
        Climb { start, end, attempts, top, saved }
    }
}

// ---------------------------------------------------------------- judging an attempt

pub struct Verdict {
    pub ended: Ended,
    pub why: String,
    /// What the failed check printed.
    pub output: String,
}

impl Verdict {
    fn new(ended: Ended, why: impl Into<String>) -> Self {
        Verdict { ended, why: why.into(), output: String::new() }
    }
}

/// The tests never ran, which says nothing about the change.
fn could_not_start(output: &str) -> bool {
    static RAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^test result: |\b[1-9]\d* (?:tests? )?(?:passed|failed|passing|failing)\b|^Ran [1-9]\d* tests?\b|^(?:--- )?FAIL\b|^not ok\b").expect("valid pattern")
    });
    static MISSING: LazyLock<Regex> = LazyLock::new(|| {
        // PowerShell, bash, then the `sh` of Debian and Alpine: "sh: 1: jest: not found".
        Regex::new(r"(?im)is not recognized as |command not found|^\S*sh: (?:(?:line )?\d+: )?[^:\n]+: not found$|No module named '?(?:pytest|unittest|nose)\b|Missing script: |could not find `Cargo\.toml`").expect("valid pattern")
    });
    MISSING.is_match(output) && !RAN.is_match(output)
}

/// Does the reply that just ended work? Runs the project's tests, with the usual
/// permission, when the model didn't after its last change. `running` hears which.
pub async fn check(ctx: &Arc<ToolCtx>, sink: &Sink, running: impl Fn(&str)) -> Verdict {
    let evidence = || ctx.changes.lock().unwrap().as_ref().and_then(|r| r.evidence(""));
    let tested = |p: &Proof| p.runs.iter().any(|r| r.kind == Kind::Test && !r.stale && matches!(r.result, Outcome::Passed | Outcome::Failed));
    let Some((mut p, mut output)) = evidence() else { return Verdict::new(Ended::Answered, "") };
    if p.status() != "failed" && !tested(&p) {
        let command = proof::suggest(Some(&p), &ctx.cwd);
        if command.is_empty() {
            return Verdict::new(Ended::Unchecked, "no test command was found in this folder");
        }
        running(&command);
        let input = serde_json::json!({"command": command, "timeout_ms": 600_000});
        let before = ctx.background.last();
        let out = tokio::select! {
            out = tools::execute(ctx, "Bash", &input, sink) => out,
            _ = wait_cancel(&ctx.cancel) => return Verdict::new(Ended::Stopped, ""),
        };
        // Tests that hang went on there, but nobody waits for them any more.
        ctx.background.end_after(before).await;
        (p, output) = evidence().unwrap_or((p, output));
        if !tested(&p) {
            let why = if could_not_start(&out.content) { "could not start" } else { "gave no result" };
            return Verdict::new(Ended::Unchecked, format!("`{command}` {why}"));
        }
    }
    if p.status() != "failed" {
        return Verdict::new(Ended::Passed, "");
    }
    let failed = p.runs.iter().rev().find(|r| r.result == Outcome::Failed && !r.stale && r.kind != Kind::Lint);
    let command = failed.map(|r| r.command.clone()).unwrap_or_default();
    if could_not_start(&output) {
        return Verdict::new(Ended::Unchecked, format!("`{command}` could not start"));
    }
    Verdict { ended: Ended::Failed, why: command, output }
}

/// What the next model is told about the attempts before it.
pub fn note(model: &str, v: &Verdict) -> String {
    let mut s = format!(
        "# An earlier attempt\nAnother model ({model}) already worked on the user's last message. Its file changes were undone, \
         so you start from the original files; what its commands changed outside this folder, in Git itself or in files that Git ignores may still be there. "
    );
    match v.ended {
        Ended::Failed => s.push_str(&format!(
            "With its changes, `{}` failed:\n\n<output>\n{}\n</output>\n\nFind the real cause, and don't weaken the tests to make them pass.",
            v.why,
            tools::clip(&v.output, 4_000)
        )),
        _ => s.push_str(&format!("It ended early: {}", v.why)),
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn setup() -> (Config, Router) {
        let cfg: Config = toml::from_str(
            r#"
            model = "climb"
            [climb]
            models = ["small", "off/x", "climb", "claude/claude-sonnet-5-5", "claude/claude-opus-5-5"]
            [aliases]
            small = "here/tiny"
            [prices."far/big"]
            input = 10
            output = 100
            [providers.here]
            kind = "openai"
            base_url = "http://127.0.0.1:1/v1"
            [providers.far]
            kind = "openai"
            base_url = "https://example.com/v1"
            [providers.off]
            kind = "openai"
            base_url = "https://example.com/v1"
            enabled = false
            [providers.claude]
            kind = "anthropic"
            base_url = "https://example.com"
            "#,
        )
        .unwrap();
        let router = Router::from_config(&cfg).unwrap();
        (cfg, router)
    }

    #[test]
    fn the_name_stands_for_the_first_usable_model() {
        let (_, r) = setup();
        assert_eq!(r.canonical("climb").unwrap(), "here/tiny");
        assert_eq!(r.ladder("climb"), ["small", "claude/claude-sonnet-5-5", "claude/claude-opus-5-5"]);
        assert!(r.ladder("small").is_empty());
        let mut none = r;
        none.climb.clear();
        assert!(none.canonical("climb").unwrap_err().to_string().contains("no models it can use"));
    }

    #[test]
    fn costs() {
        let (_, r) = setup();
        let near = |a: Option<f64>, b: f64| assert!((a.unwrap() - b).abs() < 1e-9, "{a:?} is not {b}");
        let call = |input_tokens, cache_read_tokens, cache_write_tokens, output_tokens| Usage { input_tokens, output_tokens, cache_read_tokens, cache_write_tokens };
        near(cost(&r, "claude/claude-opus-5-5", &[call(50_000, 40_000, 0, 15_000)]), 0.04 + 0.008 + 0.30);
        near(cost(&r, "claude/claude-opus-5-5", &[call(10_000, 0, 10_000, 0)]), 0.05);
        near(cost(&r, "far/big", &[call(1_000_000, 500_000, 0, 0)]), 5.5);
        near(cost(&r, "small", &[call(1_000_000, 0, 0, 9)]), 0.0);
        assert_eq!(cost(&r, "far/unknown", &[call(1, 0, 0, 1)]), None);
        near(cost(&r, "claude/claude-opus-5-5-20261101", &[call(1_000_000, 0, 0, 0)]), 4.0);
        near(cost(&r, "claude/claude-mythos-5-2", &[call(1_000_000, 0, 0, 1_000_000)]), 48.0);
        near(cost(&r, "claude/claude-opus-4-1-20250805", &[call(1_000_000, 0, 0, 1_000_000)]), 90.0);
        near(cost(&r, "claude/claude-sonnet-4-20250514", &[call(1_000_000, 0, 0, 1_000_000)]), 18.0);
        // Each call is priced by its own length.
        let haiku = "claude/claude-haiku-5-5";
        near(cost(&r, haiku, &[call(100_000, 0, 0, 0), call(100_001, 0, 0, 0)]), 0.01 + 0.0500005);
    }

    #[test]
    fn savings_count_the_failed_attempts() {
        let (_, r) = setup();
        let ladder = r.ladder("climb");
        let attempt = |model: &str, ended, cost| Attempt { model: model.into(), ended, why: String::new(), cost };
        let calls = [Usage { input_tokens: 1_000_000, ..Default::default() }];
        let saved = |attempts| Climb::new(&r, &ladder, attempts, &calls, 0, 1).saved;
        let (sonnet, opus) = ("claude/claude-sonnet-5-5", "claude/claude-opus-5-5");
        assert_eq!(saved(vec![attempt("small", Ended::Failed, Some(0.5)), attempt(sonnet, Ended::Passed, Some(2.0))]), Some(1.5));
        assert_eq!(saved(vec![attempt("small", Ended::Failed, Some(3.0)), attempt(sonnet, Ended::Passed, Some(2.0))]), None, "it cost more");
        assert_eq!(saved(vec![attempt("small", Ended::Failed, None), attempt(sonnet, Ended::Passed, Some(2.0))]), None, "not known");
        assert_eq!(saved(vec![attempt(opus, Ended::Passed, Some(0.1))]), None, "the top model itself");
        assert_eq!(saved(vec![attempt("small", Ended::Stopped, Some(0.1))]), None);
    }

    #[test]
    fn a_missing_test_program_is_no_failure() {
        assert!(could_not_start("npm : The term 'npm' is not recognized as the name of a cmdlet"));
        assert!(could_not_start("/usr/bin/python: No module named pytest"));
        assert!(could_not_start("> jest\n\nsh: 1: jest: not found\nnpm error code 127"));
        assert!(could_not_start("./test.sh: line 2: jest: not found"));
        assert!(!could_not_start("sh: 1: jest: not found\nTests:       1 failed, 1 total"));
        assert!(!could_not_start("Error: page: not found"));
        assert!(!could_not_start("ModuleNotFoundError: No module named 'shop.cart'"));
        assert!(!could_not_start("AssertionError: 1 != 2"));
        // Tests that ran and failed may well print such words.
        assert!(!could_not_start("sh: foo: command not found\ntest result: FAILED. 0 passed; 1 failed"));
        assert!(!could_not_start("'x' is not recognized as a command\n==== 2 failed, 5 passed in 1s ===="));
        assert!(!could_not_start("bash: rg: command not found\nTests:       1 failed, 1 total"));
    }
}
