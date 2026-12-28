//! Provider adapters. Each converts neutral `Request`s to a wire format,
//! streams the response, and assembles a neutral `Completion`.

pub mod anthropic;
pub mod openai;
pub(crate) mod sse;

use crate::config::{ProviderConfig, ProviderKind};
use crate::types::{Completion, OnEvent, Request};
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Debug)]
pub enum ProviderError {
    /// Worth retrying or falling back (429, 5xx, overloaded, network).
    Retryable(String),
    /// Request is wrong or unauthorised; retrying won't help.
    Fatal(String),
    Cancelled,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Retryable(m) => write!(f, "{m}"),
            ProviderError::Fatal(m) => write!(f, "{m}"),
            ProviderError::Cancelled => write!(f, "cancelled"),
        }
    }
}
impl std::error::Error for ProviderError {}

impl From<reqwest::Error> for ProviderError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_builder() {
            ProviderError::Fatal(format!("request error: {e}"))
        } else {
            ProviderError::Retryable(format!("network error: {e}"))
        }
    }
}

pub fn classify_status(status: u16, body: &str) -> ProviderError {
    let snippet: String = body.chars().take(800).collect();
    let msg = format!("HTTP {status}: {snippet}");
    match status {
        408 | 409 | 425 | 429 | 500..=599 => ProviderError::Retryable(msg),
        _ => ProviderError::Fatal(msg),
    }
}

pub struct Provider {
    pub name: String,
    pub cfg: ProviderConfig,
    pub http: reqwest::Client,
}

impl Provider {
    pub fn new(name: &str, cfg: ProviderConfig) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            // Of silence, not for the whole reply: a long one from a slow local model
            // takes more than that, and would be thrown away and started again.
            .read_timeout(Duration::from_secs(cfg.timeout_secs.unwrap_or(600)))
            .user_agent(concat!("noesys/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Provider { name: name.to_string(), cfg, http })
    }

    pub async fn complete(
        &self,
        model: &str,
        req: &Request<'_>,
        on: &mut OnEvent<'_>,
        cancel: &AtomicBool,
    ) -> Result<Completion, ProviderError> {
        match self.cfg.kind {
            ProviderKind::Openai => openai::complete(self, model, req, on, cancel).await,
            ProviderKind::Anthropic => anthropic::complete(self, model, req, on, cancel).await,
        }
    }

    pub async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        match self.cfg.kind {
            ProviderKind::Openai => openai::list_models(self).await,
            ProviderKind::Anthropic => anthropic::list_models(self).await,
        }
    }

    pub async fn probe(&self, model: &str) -> Result<bool, ProviderError> {
        match self.cfg.kind {
            ProviderKind::Openai => openai::probe(self, model).await,
            ProviderKind::Anthropic => anthropic::probe(self, model).await,
        }
    }

    pub(crate) fn apply_headers(&self, mut rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        for (k, v) in &self.cfg.headers {
            rb = rb.header(k, v);
        }
        rb
    }
}

/// The reply, or the error its status and text stand for.
pub(crate) async fn check(resp: reqwest::Response) -> Result<reqwest::Response, ProviderError> {
    let status = resp.status().as_u16();
    if status < 400 {
        return Ok(resp);
    }
    Err(classify_status(status, &resp.text().await.unwrap_or_default()))
}

/// A connection can also close early without an error of its own.
pub(crate) fn cut_off() -> ProviderError {
    ProviderError::Retryable("the connection was closed before the reply was complete".into())
}

/// A tool call's streamed arguments. Anything but a JSON object (cut off,
/// invalid) is flagged for the tool executor, which returns an error result
/// instead of running the tool.
pub(crate) fn parse_tool_input(args: &str) -> serde_json::Value {
    if args.trim().is_empty() {
        return serde_json::json!({});
    }
    match serde_json::from_str::<serde_json::Value>(args) {
        Ok(v) if v.is_object() => v,
        _ => serde_json::json!({"__invalid_json": args}),
    }
}

/// Shallow-merge `extra` (an object) into `body`.
pub(crate) fn merge_extra(body: &mut serde_json::Value, extra: &Option<serde_json::Value>) {
    if let (Some(serde_json::Value::Object(extra)), serde_json::Value::Object(obj)) = (extra, body) {
        for (k, v) in extra {
            obj.insert(k.clone(), v.clone());
        }
    }
}

pub(crate) fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}_{:x}{:x}", nanos, COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// For tests: a server that plays a provider.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::types::Message;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// In a reply: 400 ms of silence.
    pub const PAUSE: &str = "\0";

    /// A reply that streams these events and then closes the connection.
    pub fn stream(events: &[&str]) -> String {
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        events.iter().fold(head.to_string(), |all, e| all + &if *e == PAUSE { PAUSE.to_string() } else { format!("data: {e}\n\n") })
    }

    /// Answers its n-th request with `replies[n]`. Returns its address and what it was asked.
    pub async fn serve(replies: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            for r in replies {
                let (mut s, _) = l.accept().await.unwrap();
                let mut got = Vec::new();
                loop {
                    let text = String::from_utf8_lossy(&got).to_lowercase();
                    let size = text.split("content-length: ").nth(1).and_then(|n| n.lines().next()?.trim().parse::<usize>().ok());
                    if text.split_once("\r\n\r\n").is_some_and(|(_, body)| body.len() >= size.unwrap_or(0)) {
                        break;
                    }
                    let mut part = [0u8; 65536];
                    match s.read(&mut part).await {
                        Ok(n) if n > 0 => got.extend_from_slice(&part[..n]),
                        _ => break,
                    }
                }
                log.lock().unwrap().push(String::from_utf8_lossy(&got).into_owned());
                for part in r.split_inclusive(PAUSE) {
                    let _ = s.write_all(part.trim_end_matches(PAUSE).as_bytes()).await;
                    if part.ends_with(PAUSE) {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                }
                let _ = s.shutdown().await;
            }
        });
        (url, asked)
    }

    pub fn provider(kind: &str, url: &str, settings: &str) -> Provider {
        Provider::new("p", toml::from_str(&format!("kind = \"{kind}\"\nbase_url = \"{url}\"\n{settings}")).unwrap()).unwrap()
    }

    /// Ask `model`, ignoring what it streams.
    pub async fn ask(p: &Provider, model: &str, messages: &[Message]) -> Result<Completion, ProviderError> {
        let req = Request { system: "", messages, tools: &[], max_tokens: 16, params: None, cache: false };
        p.complete(model, &req, &mut |_| {}, &AtomicBool::new(false)).await
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::types::Message;

    #[tokio::test]
    async fn only_silence_times_out() {
        let piece = r#"{"choices":[{"delta":{"content":"x"}}]}"#;
        let slow = stream(&[piece, PAUSE, piece, PAUSE, piece, PAUSE, piece, PAUSE, "[DONE]"]);
        let silent = stream(&[piece, PAUSE, PAUSE, PAUSE, PAUSE, PAUSE, "[DONE]"]);
        let (url, _) = serve(vec![slow, silent]).await;
        let p = provider("openai", &url, "timeout_secs = 1");
        let hi = [Message::user_text("hi")];
        let c = ask(&p, "m", &hi).await.expect("a reply may take longer, as long as it goes on");
        assert_eq!(Message { role: crate::types::Role::Assistant, content: c.blocks }.text(), "xxxx");
        assert!(matches!(ask(&p, "m", &hi).await, Err(ProviderError::Retryable(_))));
    }

    #[tokio::test]
    async fn a_reply_without_its_end_is_not_whole() {
        let text = r#"{"choices":[{"delta":{"content":"half"}}]}"#;
        let stop = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let claude = r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"half"}}"#;
        let end_turn = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#;
        let hi = [Message::user_text("hi")];
        for (kind, part, end) in [("openai", text, stop), ("openai", text, "[DONE]"), ("anthropic", claude, end_turn)] {
            let last_line = stream(&[part, end]).trim_end().to_string();
            let (url, _) = serve(vec![stream(&[part]), stream(&[part, end]), last_line]).await;
            let p = provider(kind, &url, "");
            assert!(matches!(ask(&p, "m", &hi).await, Err(ProviderError::Retryable(_))), "{kind}: half a reply was taken for all of it");
            for _ in 0..2 {
                assert!(ask(&p, "m", &hi).await.is_ok(), "{kind} {end}");
            }
        }
    }
}
