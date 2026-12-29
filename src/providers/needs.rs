//! What some services insist on in a conversation and others know nothing of. It comes
//! up when a model goes on with what another one began. They say so in their refusal, so
//! it is learnt from that, and the request is sent again at once.

use regex::Regex;
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::LazyLock;

#[derive(Default)]
pub struct Needs {
    /// Mistral: ids of tool calls made of nine letters and digits. OpenAI takes no long ones.
    short_ids: AtomicBool,
    /// DeepSeek and Kimi: each of the model's messages comes with the thinking before it.
    reasoning: AtomicBool,
    /// Gemini 3: tool calls carry its signature.
    signatures: AtomicBool,
}

/// What Google says to use for tool calls that Gemini didn't make.
const NOT_FROM_GEMINI: &str = "skip_thought_signature_validator";

impl Needs {
    /// Does this refusal name a need that wasn't known? Then it is met from now on.
    pub fn learn(&self, refusal: &str) -> bool {
        static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"tool[ _]?(?:call|use)s?(?:\[\d+\])?[ ._]id").expect("valid pattern"));
        let said = refusal.to_lowercase();
        let need = if said.contains("reasoning_content") {
            &self.reasoning
        } else if ["thought_signature", "thought signature", "thoughtsignature"].iter().any(|s| said.contains(s)) {
            &self.signatures
        } else if ID.is_match(&said) {
            &self.short_ids
        } else {
            return false;
        };
        !need.swap(true, Relaxed)
    }

    /// Is a model's thinking to be kept with what it wrote?
    pub fn reasoning(&self) -> bool {
        self.reasoning.load(Relaxed)
    }

    /// Give the messages of a Chat Completions request what they lack.
    pub fn meet(&self, messages: &mut [Value]) {
        let [short_ids, reasoning, signatures] = [&self.short_ids, &self.reasoning, &self.signatures].map(|n| n.load(Relaxed));
        for m in messages {
            if short_ids {
                if let Some(id) = m["tool_call_id"].as_str().map(short_id) {
                    m["tool_call_id"] = id.into();
                }
            }
            if m["role"] != "assistant" {
                continue;
            }
            if reasoning && m.get("reasoning_content").is_none() {
                m["reasoning_content"] = "".into();
            }
            let Some(calls) = m.get_mut("tool_calls").and_then(Value::as_array_mut) else { continue };
            // Of calls made together, Gemini signs the first.
            if let Some(first) = calls.first_mut().filter(|c| signatures && c.get("extra_content").is_none()) {
                first["extra_content"] = json!({"google": {"thought_signature": NOT_FROM_GEMINI}});
            }
            for c in calls.iter_mut().filter(|_| short_ids) {
                c["id"] = short_id(c["id"].as_str().unwrap_or_default()).into();
            }
        }
    }
}

/// An id of nine letters and digits, the same one for the same `id`: every service takes those.
pub fn short_id(id: &str) -> String {
    if id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return id.to_string();
    }
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    let mut n = h.finish();
    let mut digit = || {
        let d = b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize] as char;
        n /= 36;
        d
    };
    (0..9).map(|_| digit()).collect()
}

/// `id` as Claude takes it: "functions.Bash:0" of Kimi has characters it refuses.
pub fn plain_id(id: &str) -> String {
    let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if plain { id.to_string() } else { short_id(id) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_need_is_learnt_once_from_the_words_of_the_service() {
        for (refusal, need) in [
            (r#"HTTP 400: {"error":{"message":"The `reasoning_content` in the thinking mode must be passed back to the API."}}"#, 0),
            ("HTTP 400: Function call is missing a thought_signature in functionCall parts.", 1),
            ("HTTP 400: Tool call id was toolu_01 but must be a-z, A-Z, 0-9, with a length of 9.", 2),
            ("HTTP 400: Invalid 'messages[2].tool_calls[0].id': string too long. Expected a string with maximum length 40", 2),
        ] {
            let n = Needs::default();
            assert!(n.learn(refusal), "{refusal}");
            assert!(!n.learn(refusal), "asking a third time would be no use");
            let known = [&n.reasoning, &n.signatures, &n.short_ids].map(|k| k.load(Relaxed));
            assert_eq!(known, [need == 0, need == 1, need == 2], "{refusal}");
        }
        assert!(!Needs::default().learn("HTTP 400: tools[0].function.parameters: invalid schema"));
    }

    #[test]
    fn ids_stay_in_pairs() {
        let n = Needs { short_ids: true.into(), ..Default::default() };
        let mut wire = [
            json!({"role": "assistant", "tool_calls": [{"id": "toolu_01"}, {"id": "abcDEF123"}]}),
            json!({"role": "tool", "tool_call_id": "toolu_01"}),
            json!({"role": "tool", "tool_call_id": "abcDEF123"}),
        ];
        n.meet(&mut wire);
        let id = wire[1]["tool_call_id"].as_str().unwrap();
        assert!(id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()), "{id}");
        assert_eq!(wire[0]["tool_calls"][0]["id"], id);
        assert_eq!((&wire[0]["tool_calls"][1]["id"], &wire[2]["tool_call_id"]), (&json!("abcDEF123"), &json!("abcDEF123")));
        assert_eq!([plain_id("toolu_01-x"), plain_id("functions.Bash:0")], ["toolu_01-x".to_string(), short_id("functions.Bash:0")]);
    }
}
