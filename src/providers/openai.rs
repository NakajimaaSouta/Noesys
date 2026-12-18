//! OpenAI-compatible Chat Completions adapter (streaming + function tools).

use super::{classify_status, merge_extra, new_id, parse_tool_input, sse, Provider, ProviderError};
use crate::types::{Block, Completion, Event, Message, OnEvent, Request, Role, StopReason, Usage};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

fn to_wire_messages(system: &str, messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    if !system.is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for m in messages {
        match m.role {
            Role::User => {
                // Tool results must directly follow the assistant tool_calls.
                for b in &m.content {
                    if let Block::ToolResult { tool_use_id, content, is_error } = b {
                        let content = if *is_error { format!("ERROR: {content}") } else { content.clone() };
                        out.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}));
                    }
                }
                let text = m.text();
                let images = m.images();
                if !images.is_empty() {
                    // Vision input: an array of text and image_url parts.
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"type": "text", "text": text}));
                    }
                    for (mt, data) in images {
                        parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mt};base64,{data}")}}));
                    }
                    out.push(json!({"role": "user", "content": parts}));
                } else if !text.is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let text = m.text();
                let calls: Vec<Value> = m
                    .tool_uses()
                    .into_iter()
                    .map(|(id, name, input)| {
                        json!({"id": id, "type": "function",
                               "function": {"name": name, "arguments": input.to_string()}})
                    })
                    .collect();
                // `null` is only valid next to tool_calls.
                let mut msg = json!({"role": "assistant",
                                     "content": if text.is_empty() && !calls.is_empty() { Value::Null } else { Value::String(text) }});
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                out.push(msg);
            }
        }
    }
    out
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
}

/// Which call a streamed piece belongs to. Some servers leave `index` out: a new
/// id then starts a new call, and a piece without an id continues the last one.
fn call_slot(calls: &BTreeMap<u64, PartialCall>, index: Option<u64>, id: Option<&str>) -> u64 {
    let last = calls.keys().next_back().copied();
    match (index, id) {
        (Some(i), _) => i,
        (None, Some(id)) => calls
            .iter()
            .find(|(_, c)| c.id == id)
            .map(|(k, _)| *k)
            .unwrap_or_else(|| last.map_or(0, |l| l.saturating_add(1))),
        (None, None) => last.unwrap_or(0),
    }
}

pub async fn complete(
    p: &Provider,
    model: &str,
    req: &Request<'_>,
    on: &mut OnEvent<'_>,
    cancel: &AtomicBool,
) -> Result<Completion, ProviderError> {
    let mut body = json!({
        "model": model,
        "messages": to_wire_messages(req.system, req.messages),
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    let mt_field = p.cfg.max_tokens_field.as_deref().unwrap_or("max_tokens");
    let params = req.params.cloned().unwrap_or_default();
    body[mt_field] = json!(params.max_tokens.unwrap_or(req.max_tokens));
    let numbers = [
        ("temperature", params.temperature),
        ("top_p", params.top_p),
        ("min_p", params.min_p),
        ("frequency_penalty", params.frequency_penalty),
        ("presence_penalty", params.presence_penalty),
    ];
    for (k, v) in numbers {
        if let Some(v) = v {
            body[k] = json!(v);
        }
    }
    if let Some(k) = params.top_k {
        body["top_k"] = json!(k);
    }
    if let Some(s) = params.seed {
        body["seed"] = json!(s);
    }
    if !params.stop.is_empty() {
        body["stop"] = json!(params.stop);
    }
    if let Some(e) = params.reasoning_effort.filter(|e| !e.is_empty()) {
        body["reasoning_effort"] = json!(e);
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| json!({"type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.input_schema}}))
                .collect(),
        );
    }
    merge_extra(&mut body, &p.cfg.extra_body);

    let url = format!("{}/chat/completions", p.cfg.base_url.trim_end_matches('/'));
    let mut rb = p.http.post(&url).json(&body);
    if let Some(key) = p.cfg.resolve_key() {
        rb = rb.bearer_auth(key);
    }
    let resp = p.apply_headers(rb).send().await?;
    let status = resp.status().as_u16();
    if status >= 400 {
        let text = resp.text().await.unwrap_or_default();
        return Err(classify_status(status, &text));
    }

    let mut text = String::new();
    let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
    let mut finish: Option<String> = None;
    let mut usage = Usage::default();

    sse::for_each_event(resp, cancel, |ev| {
        if ev.data.trim() == "[DONE]" {
            return Ok(false);
        }
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) => return Ok(true),
        };
        if let Some(err) = v.get("error") {
            return Err(ProviderError::Retryable(format!("provider error: {err}")));
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            usage.input_tokens = u["prompt_tokens"].as_u64().unwrap_or(usage.input_tokens);
            usage.output_tokens = u["completion_tokens"].as_u64().unwrap_or(usage.output_tokens);
            usage.cache_read_tokens = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
        }
        let Some(choice) = v["choices"].get(0) else { return Ok(true) };
        let delta = &choice["delta"];
        // Reasoning models behind OpenAI-compatible APIs use various field names.
        for key in ["reasoning_content", "reasoning"] {
            if let Some(r) = delta[key].as_str() {
                if !r.is_empty() {
                    on(Event::Thinking(r));
                }
            }
        }
        if let Some(t) = delta["content"].as_str() {
            if !t.is_empty() {
                text.push_str(t);
                on(Event::Text(t));
            }
        }
        if let Some(tcs) = delta["tool_calls"].as_array() {
            for tc in tcs {
                let id = tc["id"].as_str().filter(|s| !s.is_empty());
                let entry = calls.entry(call_slot(&calls, tc["index"].as_u64(), id)).or_default();
                if let Some(id) = id {
                    entry.id = id.to_string();
                }
                if let Some(name) = tc["function"]["name"].as_str() {
                    if entry.name.is_empty() {
                        entry.name = name.to_string();
                        on(Event::ToolStart(name));
                    }
                }
                match &tc["function"]["arguments"] {
                    Value::String(a) => entry.args.push_str(a),
                    a @ Value::Object(_) => entry.args = a.to_string(), // sent whole by some servers
                    _ => {}
                }
            }
        }
        if let Some(f) = choice["finish_reason"].as_str() {
            finish = Some(f.to_string());
        }
        Ok(true)
    })
    .await?;

    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(Block::Text { text });
    }
    let has_calls = !calls.is_empty();
    for (_, c) in calls {
        let input = parse_tool_input(&c.args);
        let id = if c.id.is_empty() { new_id("call") } else { c.id };
        blocks.push(Block::ToolUse { id, name: c.name, input });
    }
    let stop = match finish.as_deref() {
        Some("length") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::Refusal("content_filter".into()),
        _ if has_calls => StopReason::ToolUse,
        Some("stop") | None => StopReason::EndTurn,
        Some(other) => StopReason::Other(other.to_string()),
    };
    Ok(Completion { blocks, stop, usage, served_by: format!("{}/{}", p.name, model) })
}

/// POST /images/generations (OpenAI Images API and compatible servers).
pub async fn generate_image(p: &Provider, body: &Value) -> Result<Value, ProviderError> {
    let url = format!("{}/images/generations", p.cfg.base_url.trim_end_matches('/'));
    let mut rb = p.http.post(&url).json(body);
    if let Some(key) = p.cfg.resolve_key() {
        rb = rb.bearer_auth(key);
    }
    let resp = p.apply_headers(rb).send().await?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if status >= 400 {
        return Err(classify_status(status, &text));
    }
    serde_json::from_str(&text).map_err(|e| ProviderError::Fatal(format!("bad image response: {e}")))
}

pub async fn list_models(p: &Provider) -> Result<Vec<String>, ProviderError> {
    let url = format!("{}/models", p.cfg.base_url.trim_end_matches('/'));
    let mut rb = p.http.get(&url);
    if let Some(key) = p.cfg.resolve_key() {
        rb = rb.bearer_auth(key);
    }
    let resp = p.apply_headers(rb).send().await?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if status >= 400 {
        return Err(classify_status(status, &text));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| ProviderError::Fatal(e.to_string()))?;
    // OpenAI: {data:[{id}]}; Ollama native would be {models:[{name}]}.
    let list = v["data"].as_array().or_else(|| v["models"].as_array()).cloned().unwrap_or_default();
    Ok(list
        .iter()
        .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()).map(String::from))
        .collect())
}

/// Cheap one-token request to see whether the account may use `model` at all
/// (keys scoped to a package reject most of a server's model list). Rate limits
/// count as usable; only a wrong/forbidden model counts as no.
pub async fn probe(p: &Provider, model: &str) -> Result<bool, ProviderError> {
    let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}], "max_tokens": 1});
    let url = format!("{}/chat/completions", p.cfg.base_url.trim_end_matches('/'));
    let mut rb = p.http.post(&url).json(&body);
    if let Some(key) = p.cfg.resolve_key() {
        rb = rb.bearer_auth(key);
    }
    let resp = p.apply_headers(rb).send().await?;
    let status = resp.status().as_u16();
    if status >= 400 {
        return Ok(matches!(classify_status(status, ""), ProviderError::Retryable(_)));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_pieces_without_an_index() {
        let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
        for (index, id, args) in [(None, Some("a"), "1"), (None, None, "2"), (None, Some("b"), "3"), (None, Some("a"), "4"), (Some(1), None, "5")] {
            let e = calls.entry(call_slot(&calls, index, id)).or_default();
            if let Some(id) = id {
                e.id = id.into();
            }
            e.args.push_str(args);
        }
        let got: Vec<_> = calls.values().map(|c| (c.id.as_str(), c.args.as_str())).collect();
        assert_eq!(got, [("a", "124"), ("b", "35")]);
    }

    #[test]
    fn assistant_content_is_null_only_with_tool_calls() {
        let empty = Message { role: Role::Assistant, content: Vec::new() };
        let call = Message { role: Role::Assistant, content: vec![Block::ToolUse { id: "x".into(), name: "LS".into(), input: json!({}) }] };
        let wire = to_wire_messages("", &[empty, call]);
        assert_eq!(wire[0]["content"], "");
        assert!(wire[1]["content"].is_null());
    }

    #[test]
    fn tool_input_is_always_an_object() {
        assert_eq!(parse_tool_input(""), json!({}));
        assert_eq!(parse_tool_input("{\"a\":1}"), json!({"a": 1}));
        assert_eq!(parse_tool_input("[1]")["__invalid_json"], "[1]");
        assert_eq!(parse_tool_input("{\"a\":")["__invalid_json"], "{\"a\":");
    }
}
