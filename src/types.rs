//! Provider-neutral conversation types. Every provider adapter converts
//! to and from these, so the agent loop never sees a wire format.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// An image, base64-encoded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub media_type: String,
    pub data: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
        /// What the tool shows the model, next to the text in `content`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    /// An image the user attached (user messages only), base64-encoded.
    Image {
        media_type: String,
        data: String,
    },
    /// A provider-specific block (e.g. Anthropic thinking / redacted_thinking)
    /// that must be replayed unchanged to the same provider and is dropped
    /// for every other provider.
    Opaque {
        provider: String,
        value: Value,
    },
}

/// Roughly 1,600 tokens per image, expressed in characters.
const IMAGE_CHARS: usize = 6400;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Message { role: Role::User, content: vec![Block::Text { text: text.into() }] }
    }
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Message { role: Role::Assistant, content: vec![Block::Text { text: text.into() }] }
    }
    /// Concatenated visible text of the message.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.content {
            if let Block::Text { text } = b {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
    pub fn tool_uses(&self) -> Vec<(String, String, Value)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { id, name, input } => Some((id.clone(), name.clone(), input.clone())),
                _ => None,
            })
            .collect()
    }
    /// Rough size in characters, used for context estimates.
    pub fn char_len(&self) -> usize {
        self.content
            .iter()
            .map(|b| match b {
                Block::Text { text } => text.len(),
                Block::ToolUse { input, .. } => input.to_string().len() + 32,
                Block::ToolResult { content, images, .. } => content.len() + 32 + images.len() * IMAGE_CHARS,
                Block::Opaque { value, .. } => value.to_string().len() / 4,
                Block::Image { .. } => IMAGE_CHARS,
            })
            .sum()
    }
    /// Attached images as (media_type, base64 data).
    pub fn images(&self) -> Vec<(&str, &str)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                Block::Image { media_type, data } => Some((media_type.as_str(), data.as_str())),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Part of the input that the provider put in its cache, at an extra price.
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal(String),
    Other(String),
}

#[derive(Clone, Debug)]
pub struct Completion {
    pub blocks: Vec<Block>,
    pub stop: StopReason,
    pub usage: Usage,
    /// "provider/model" that actually answered (after routing/fallback).
    pub served_by: String,
}

/// A request in neutral form; the router fills in the model.
pub struct Request<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub max_tokens: u32,
    /// Optional generation parameters (web UI "Advanced Parameters").
    pub params: Option<&'a Params>,
    /// The next request will repeat these messages and add to them, so it pays
    /// to have the provider cache them (Anthropic; others cache by themselves).
    pub cache: bool,
}

/// Generation parameters set in the web UI. Each provider sends the ones its API
/// accepts: OpenAI-compatible servers get all of them; Anthropic gets only
/// `stop` and `reasoning_effort` (current Claude models reject sampling parameters).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Params {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub min_p: Option<f64>,
    pub frequency_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub seed: Option<i64>,
    pub stop: Vec<String>,
    /// OpenAI `reasoning_effort` / Anthropic `output_config.effort`.
    pub reasoning_effort: Option<String>,
    /// Overrides the configured max_tokens.
    pub max_tokens: Option<u32>,
}

impl Params {
    pub fn is_empty(&self) -> bool {
        *self == Params::default()
    }
}

/// Streaming events surfaced to the UI while a completion is in flight.
pub enum Event<'a> {
    Text(&'a str),
    Thinking(&'a str),
    /// A tool call started streaming (carries the tool name).
    #[allow(dead_code)]
    ToolStart(&'a str),
    Notice(&'a str),
    /// The text and thinking streamed so far for this call is void: the request
    /// failed half-way and starts over.
    Restart,
}

pub type OnEvent<'a> = dyn FnMut(Event<'_>) + Send + 'a;
