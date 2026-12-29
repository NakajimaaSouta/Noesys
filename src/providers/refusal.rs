//! What an API means when it refuses. Every service says it in its own way, and the
//! status alone doesn't tell: OpenAI answers 429 both to "too fast" and to "nothing left
//! to spend", OpenRouter answers 402 when credit is only held back for a moment, and
//! with some a spending limit is a 400 or a 403.

use super::{ProviderError, Why};
use regex::Regex;
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Duration;

/// Nothing is left to spend, or a spending limit set at the provider is reached.
const NO_CREDIT: [&str; 27] = [
    // Codes: OpenAI and those that imitate it, Anthropic, OpenRouter, Alibaba, OpenCode.
    "insufficient_quota",
    "insufficient_credit",
    "insufficient_balance",
    "insufficient_funds",
    "credit_balance",
    "spend_limit",
    "usage_limit_exceeded",
    "billing_error",
    "billing_hard_limit",
    "billing_not_active",
    "payment_required",
    "openrouter_key_limit",
    "arrearage",
    "creditserror",
    // Messages.
    "insufficient balance",
    "insufficient credit",
    "insufficient funds",
    "credit balance is",
    "requires more credits",
    "out of credits",
    "no credits",
    "budget limit exceeded",
    "key limit exceeded",
    "spending limit",
    "api usage limits",
    // "Balance too low" and "payment overdue", from Chinese services.
    "余额不足",
    "欠费",
];

/// A 403 that means "not so fast".
const TOO_FAST: [&str; 4] = ["rate limit", "rate_limit", "too many requests", "quota"];

/// A 403 about the key, and not about what was asked.
const BAD_KEY: [&str; 9] =
    ["api key", "api_key", "apikey", "permission_denied", "permission_error", "unauthorized", "authentication", "credential", "suspended"];

/// The conversation doesn't fit.
const TOO_LONG: [&str; 11] = [
    "context_length",
    "context length",
    "context window",
    "context size",
    "context limit",
    "is too long",
    "too many tokens",
    "request too large",
    "reduce the length",
    "reduce your message size",
    "maximum number of tokens",
];

/// Never longer than this, whatever the API says: a limit can be raised meanwhile.
const LONGEST: Duration = Duration::from_secs(24 * 3600);

/// What a refusal says, taken apart.
struct Said {
    error: Value,
    /// Codes and message, in lower case.
    text: String,
}

impl Said {
    fn new(body: &str) -> Said {
        let mut json: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        // Gemini's OpenAI-compatible API sends a list with one error in it.
        if let Some(first) = json.get_mut(0) {
            json = first.take();
        }
        let error = match json.get_mut("error") {
            Some(e) if e.is_object() => e.take(),
            _ => json,
        };
        // Without JSON, as from a proxy: the beginning, where the reason is.
        let text = if error.is_null() { body.chars().take(2000).collect() } else { error.to_string() };
        Said { error, text: text.to_lowercase() }
    }

    fn has(&self, signs: &[&str]) -> bool {
        signs.iter().any(|s| self.text.contains(s))
    }

    /// How long it wants to be left alone, if it says so.
    fn wait(&self, headers: &HeaderMap) -> Option<Duration> {
        let named = self.named_wait(headers).map(|w| w.min(LONGEST));
        // Gemini names the seconds until the next minute, also when the day's requests are gone.
        if self.has(&["perday"]) {
            return Some(named.unwrap_or_default().max(HOUR));
        }
        named.or_else(|| self.has(&["per day", "per-day", "daily"]).then_some(HOUR))
    }

    fn named_wait(&self, headers: &HeaderMap) -> Option<Duration> {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
        let seconds = |s: &str| s.parse::<f64>().ok().and_then(|n| Duration::try_from_secs_f64(n).ok());
        if let Some(ms) = header("retry-after-ms").and_then(seconds) {
            return Some(ms / 1000);
        }
        if let Some(after) = header("retry-after") {
            let date = || chrono::DateTime::parse_from_rfc2822(after).ok().map(|d| until(d.timestamp_millis()));
            if let Some(wait) = seconds(after).or_else(date) {
                return Some(wait);
            }
        }
        let e = &self.error;
        // OpenRouter puts headers of its own into the body of a free model's refusal.
        let own = &e["metadata"]["headers"]["X-RateLimit-Reset"];
        if let Some(wait) = [&e["metadata"]["resets_at"], &e["resets_at"], &e["details"]["resets_at"], own].into_iter().find_map(moment) {
            return Some(wait);
        }
        if let Some(s) = e["resets_in_seconds"].as_f64() {
            return Duration::try_from_secs_f64(s).ok();
        }
        // Gemini: {"@type": "…RetryInfo", "retryDelay": "36s"}
        if let Some(wait) = e["details"].as_array().into_iter().flatten().find_map(|d| duration(d["retryDelay"].as_str()?)) {
            return Some(wait);
        }
        // "Please try again in 7m12s"
        static LATER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:try again|retry|wait|available|resets?)(?: (?:again|after|in|for|at least|about))*:? ((?:\d+(?:\.\d+)? ?[a-z]+[ ,]*(?:and )?)+)").expect("valid pattern")
        });
        if let Some(wait) = LATER.captures(&self.text).and_then(|c| duration(&c[1])) {
            return Some(wait);
        }
        // These come with every reply, so they only count for what is used up.
        let gone = |what: &str| header(&format!("x-ratelimit-remaining-{what}")).and_then(seconds).is_some_and(|n| n.is_zero());
        let reset = |what: &str| header(&format!("x-ratelimit-reset-{what}")).and_then(duration);
        ["requests", "tokens"]
            .into_iter()
            .filter(|what| gone(what))
            .filter_map(reset)
            .max()
            .or_else(|| header("x-ratelimit-reset").and_then(|r| moment(&Value::from(r.parse::<f64>().ok()?))))
    }
}

const HOUR: Duration = Duration::from_secs(3600);

/// From now until a time in milliseconds since 1970.
fn until(ms: i64) -> Duration {
    Duration::from_millis((ms - chrono::Utc::now().timestamp_millis()).max(0) as u64)
}

/// A time as text, or as a number: since 1970 in seconds or milliseconds, or from now.
fn moment(v: &Value) -> Option<Duration> {
    if let Some(date) = v.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) {
        return Some(until(date.timestamp_millis()));
    }
    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite() && *n >= 0.0)?;
    Some(match n {
        n if n > 1e11 => until(n as i64),
        n if n > 1e9 => until((n * 1000.0) as i64),
        n => Duration::try_from_secs_f64(n).ok()?,
    })
}

/// "2m59.56s", "34223 seconds", "1 hour and 5 minutes"
fn duration(text: &str) -> Option<Duration> {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?) ?([a-z]+)").expect("valid pattern"));
    let mut sum = None;
    for part in PART.captures_iter(&text.to_lowercase()) {
        let unit = match &part[2] {
            "ms" | "millisecond" | "milliseconds" => 0.001,
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            _ => break,
        };
        let part = Duration::try_from_secs_f64(part[1].parse::<f64>().ok()? * unit).ok()?;
        sum = Some(sum.unwrap_or(Duration::ZERO).saturating_add(part));
    }
    sum
}

/// The error that a refused request stands for.
pub fn read(status: u16, headers: &HeaderMap, body: &str) -> ProviderError {
    let message = format!("HTTP {status}: {}", body.chars().take(800).collect::<String>());
    judge(status, headers, &Said::new(body), message)
}

/// An error that came inside a reply. `status`: what it would have been as a reply of its own.
pub fn in_stream(status: u16, error: &Value, message: String) -> ProviderError {
    judge(status, &HeaderMap::new(), &Said::new(&error.to_string()), message)
}

fn judge(status: u16, headers: &HeaderMap, said: &Said, message: String) -> ProviderError {
    let mut wait = said.wait(headers);
    // OpenRouter holds credit back for replies that are still being written.
    let held_back = said.has(&["in_flight_budget"]);
    if !held_back && (status == 402 || said.has(&NO_CREDIT)) {
        return ProviderError::Spent { why: Why::Credit, message, wait };
    }
    match status {
        402 | 429 => {}
        403 if said.has(&TOO_FAST) => {}
        401 => return ProviderError::Spent { why: Why::Key, message, wait: None },
        403 if said.has(&BAD_KEY) => return ProviderError::Spent { why: Why::Key, message, wait: None },
        // 498: Groq has no room for it right now.
        408 | 409 | 425 | 498 | 500..=599 => return ProviderError::Retryable(message),
        413 => return ProviderError::TooLong(message),
        400 | 404 | 422 if said.has(&TOO_LONG) => return ProviderError::TooLong(message),
        _ => return ProviderError::Fatal(message),
    }
    if wait.is_none() && headers.get("x-should-retry").is_some_and(|v| v == "false") {
        wait = Some(Duration::from_secs(60));
    }
    ProviderError::Spent { why: Why::Limit, message, wait }
}

/// The words of an error that are meant for people, on one short line.
pub fn brief(message: &str) -> String {
    // The JSON may be cut off, so it isn't parsed as a whole.
    static MESSAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""message"\s*:\s*("(?:[^"\\]|\\.)*")"#).expect("valid pattern"));
    let inner = MESSAGE.captures(message).and_then(|c| serde_json::from_str::<String>(&c[1]).ok()).filter(|m| !m.trim().is_empty());
    let line = inner.as_deref().unwrap_or(message).split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// A shorter reply than this is no use to an agent that writes files.
const FEWEST_TOKENS: u32 = 1000;

/// When a refusal is only about the length of the reply that was asked for, `asked`: a
/// length that is fine. A model may write less than others, or the credit that is left
/// may be enough for a shorter reply.
pub fn fewer_tokens(message: &str, asked: u32) -> Option<u32> {
    let m = message.to_lowercase();
    let about = ["max_tokens", "max_completion_tokens", "max_output_tokens", "max_new_tokens", "completion tokens", "output tokens", "in the output", "in the completion"];
    if !about.iter().any(|a| m.contains(a)) {
        return None;
    }
    static ROOM: LazyLock<Regex> = LazyLock::new(|| {
        // "maximum context length is 32768 tokens. However, you requested 45000 tokens (13000 in the messages, 32000 in the completion)"
        Regex::new(r"maximum context length (?:is|of) (\d+)[\s\S]*?\((\d+) (?:in the|of|tokens from the) (?:messages|text input|input|prompt)").expect("valid pattern")
    });
    static SUM: LazyLock<Regex> = LazyLock::new(|| {
        // "input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000"
        Regex::new(r"(\d+) \+ \d+ > (\d+)").expect("valid pattern")
    });
    let number = |s: &str| s.parse::<u64>().ok();
    let room = ROOM.captures(&m).map(|c| (number(&c[1]), number(&c[2]))).or_else(|| SUM.captures(&m).map(|c| (number(&c[2]), number(&c[1]))));
    let fits = match room {
        // The counts are estimates, and the conversation grows with every step.
        Some((Some(all), Some(input))) => all.saturating_sub(input) * 9 / 10,
        _ => {
            static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").expect("valid pattern"));
            NUMBER.find_iter(&m).filter_map(|n| number(n.as_str())).filter(|n| *n < asked as u64).max()?
        }
    };
    u32::try_from(fits).ok().filter(|n| (FEWEST_TOKENS..asked).contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    /// The kind of an error, and the wait it names in seconds.
    fn kind(e: ProviderError) -> (&'static str, Option<u64>) {
        match e {
            ProviderError::Retryable(_) => ("again", None),
            ProviderError::Fatal(_) => ("no", None),
            ProviderError::TooLong(_) => ("long", None),
            ProviderError::Spent { why, wait, .. } => {
                let why = match why {
                    Why::Limit => "limit",
                    Why::Credit => "credit",
                    Why::Key => "key",
                    Why::Down => "down",
                };
                (why, wait.map(|w| w.as_secs_f64().round() as u64))
            }
            ProviderError::Cancelled => ("cancelled", None),
        }
    }

    #[test]
    fn refusals_of_real_services_are_understood() {
        let gemini = r#"[{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details.\nPlease retry in 36.8s.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"36s"}]}}]"#;
        let gemini_day = r#"[{"error":{"code":429,"message":"You exceeded your current quota.","status":"RESOURCE_EXHAUSTED","details":[{"violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]},{"retryDelay":"12s"}]}}]"#;
        for (name, status, body, expected) in [
            ("OpenAI, nothing left", 429, r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","code":"insufficient_quota"}}"#, ("credit", None)),
            ("OpenAI, too fast", 429, r#"{"error":{"message":"Rate limit reached for gpt-5 on requests per min (RPM): Limit 3, Used 3, Requested 1. Please try again in 20s.","type":"requests","code":"rate_limit_exceeded"}}"#, ("limit", Some(20))),
            ("OpenAI, spending limit", 429, r#"{"error":{"message":"This project has reached its limit.","code":"project_spend_limit_exceeded"}}"#, ("credit", None)),
            ("Groq", 429, r#"{"error":{"message":"Rate limit reached for model `llama` on tokens per day (TPD): Limit 100000, Used 99900, Requested 1500. Please try again in 20m9.6s.","code":"rate_limit_exceeded"}}"#, ("limit", Some(1210))),
            ("Groq, too big for a minute", 413, r#"{"error":{"message":"Request too large for model `llama` on tokens per minute (TPM): Limit 6000, Requested 9000, please reduce your message size and try again.","code":"rate_limit_exceeded"}}"#, ("long", None)),
            ("Gemini, this minute", 429, gemini, ("limit", Some(36))),
            ("Gemini, today", 429, gemini_day, ("limit", Some(3600))),
            ("OpenRouter, no credit", 402, r#"{"error":{"message":"Insufficient credits. Add more using https://openrouter.ai/settings/credits","code":402}}"#, ("credit", None)),
            ("OpenRouter, held back", 402, r#"{"error":{"code":402,"message":"Credits are reserved.","metadata":{"limit_source":"openrouter_in_flight_budget"}}}"#, ("limit", None)),
            ("OpenRouter, key's budget", 403, r#"{"error":{"message":"Key limit exceeded (total limit).","code":403}}"#, ("credit", None)),
            ("OpenRouter, free models", 429, r#"{"error":{"message":"Rate limit exceeded: free-models-per-day. Add 10 credits to unlock 1000 free model requests per day","code":429}}"#, ("limit", Some(3600))),
            ("OpenRouter, moderation", 403, r#"{"error":{"message":"Your input was flagged","code":403}}"#, ("no", None)),
            ("DeepSeek", 402, r#"{"error":{"message":"Insufficient Balance","type":"unknown_error","code":"invalid_request_error"}}"#, ("credit", None)),
            ("Anthropic, no credit", 400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#, ("credit", None)),
            ("Anthropic, own limit", 400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API usage limits."}}"#, ("credit", None)),
            ("Anthropic, overloaded", 529, r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#, ("again", None)),
            ("Anthropic, too long", 400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 215000 tokens > 200000 maximum"}}"#, ("long", None)),
            ("GitHub Models", 429, r#"{"error":{"code":"RateLimitReached","message":"Rate limit of 50 per 86400s exceeded for UserByModelByDay. Please wait 34223 seconds before retrying."}}"#, ("limit", Some(34223))),
            ("SiliconFlow", 403, r#"{"code":30001,"message":"Sorry, your account balance is insufficient: 余额不足","data":null}"#, ("credit", None)),
            ("wrong key", 401, r#"{"error":{"message":"Authentication Fails (no such user)"}}"#, ("key", None)),
            ("blocked key", 403, r#"{"error":{"message":"Your API key was reported as leaked.","status":"PERMISSION_DENIED"}}"#, ("key", None)),
            ("a proxy without JSON", 429, "<html>Too Many Requests</html>", ("limit", None)),
            ("no such model", 404, r#"{"error":{"message":"The model `x` does not exist"}}"#, ("no", None)),
            ("a wrong request", 400, r#"{"error":{"message":"messages: field required"}}"#, ("no", None)),
        ] {
            assert_eq!(kind(read(status, &HeaderMap::new(), body)), expected, "{name}");
        }
    }

    #[test]
    fn the_wait_is_found_wherever_it_stands() {
        let soon = (chrono::Utc::now().timestamp_millis() + 90_000).to_string();
        let date = (chrono::Utc::now() + chrono::Duration::seconds(90)).to_rfc2822();
        let far = (chrono::Utc::now() + chrono::Duration::days(9)).to_rfc3339();
        for (name, pairs, body, expected) in [
            ("seconds", vec![("retry-after", "7")], String::new(), Some(7)),
            ("milliseconds", vec![("retry-after-ms", "2500"), ("retry-after", "9")], String::new(), Some(3)),
            ("a date", vec![("retry-after", date.as_str())], String::new(), Some(90)),
            ("a moment", vec![("x-ratelimit-reset", soon.as_str())], String::new(), Some(90)),
            ("in the body", vec![], format!(r#"{{"error":{{"message":"Rate limit exceeded","metadata":{{"headers":{{"X-RateLimit-Reset":"{soon}"}}}}}}}}"#), Some(90)),
            ("only for what is used up", vec![("x-ratelimit-remaining-requests", "3"), ("x-ratelimit-reset-requests", "2m59.56s"), ("x-ratelimit-remaining-tokens", "0"), ("x-ratelimit-reset-tokens", "7.66s")], String::new(), Some(8)),
            ("nothing is used up", vec![("x-ratelimit-remaining-requests", "3"), ("x-ratelimit-reset-requests", "2m59.56s")], String::new(), None),
            ("a day at most", vec![], format!(r#"{{"error":{{"message":"Rate limited","resets_at":"{far}"}}}}"#), Some(86400)),
            ("asking again is no use", vec![("x-should-retry", "false")], String::new(), Some(60)),
            ("nonsense", vec![("retry-after", "-5"), ("x-ratelimit-reset", "NaN")], String::new(), None),
        ] {
            let got = kind(read(429, &headers(&pairs), &body));
            // The clock goes on while this runs.
            let close = match (got.1, expected) {
                (Some(a), Some(b)) => a.abs_diff(b) <= 1,
                (a, b) => a == b,
            };
            assert!(got.0 == "limit" && close, "{name}: {got:?}");
        }
        for (text, secs) in [("1h2m3.5s", 3723.5), ("20ms", 0.02), ("5 minutes", 300.0), ("1 hour and 30 minutes", 5400.0)] {
            assert_eq!(duration(text), Some(Duration::from_secs_f64(secs)), "{text}");
        }
        assert_eq!([duration("3 requests"), duration("soon")], [None, None]);
    }

    #[test]
    fn a_shorter_reply_is_worked_out_from_the_refusal() {
        for (message, expected) in [
            ("Invalid max_tokens value, the valid range of max_tokens is [1, 8192]", Some(8192)),
            ("max_tokens is too large: 32000. This model supports at most 16384 completion tokens, whereas you provided 32000.", Some(16384)),
            ("This request requires more credits, or fewer max_tokens. You requested up to 32000 tokens, but can only afford 5321", Some(5321)),
            ("This request requires more credits, or fewer max_tokens. You requested up to 32000 tokens, but can only afford 120", None),
            ("This model's maximum context length is 32768 tokens. However, you requested 45000 tokens (12768 in the messages, 32000 in the completion). Please reduce the length", Some(18000)),
            ("input length and `max_tokens` exceed context limit: 188240 + 32000 > 200000, decrease input length or `max_tokens`", Some(10584)),
            // The conversation alone is too long: a shorter reply doesn't help.
            ("This model's maximum context length is 8192 tokens. However, you requested 45000 tokens (13000 in the messages, 32000 in the completion)", None),
            ("messages.4.content: 12 is not a string", None),
        ] {
            assert_eq!(fewer_tokens(message, 32000), expected, "{message}");
        }
    }

    #[test]
    fn people_get_the_words_and_not_the_json() {
        let long = format!("HTTP 402: {{\"error\":{{\"message\":\"Insufficient \\\"credits\\\".\\nAdd more\",\"metadata\":\"{}", "x".repeat(500));
        assert_eq!(brief(&long), "Insufficient \"credits\". Add more");
        assert_eq!(brief("HTTP 502: <html>\n  Bad gateway"), "HTTP 502: <html> Bad gateway");
        assert_eq!(brief(&"ö".repeat(300)).chars().count(), 201);
    }
}
