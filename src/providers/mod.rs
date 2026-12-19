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
            .timeout(Duration::from_secs(cfg.timeout_secs.unwrap_or(600)))
            .user_agent(concat!("lumen/", env!("CARGO_PKG_VERSION")))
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
