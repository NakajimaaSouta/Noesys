//! Anthropic Messages API adapter (raw HTTP + SSE).
//!
//! - Streams text, thinking summaries and tool input (eager_input_streaming).
//! - Replays thinking blocks unchanged to the same provider (stored as Opaque).
//! - Handles `stop_reason: "refusal"` and opts into server-side fallbacks on
//!   models that support them.

use super::needs::plain_id;
use super::{check, cut_off, merge_extra, parse_tool_input, refusal, sse, usable, Provider, ProviderError};
use crate::climb::undated;
use crate::types::{Block, Completion, Event, Message, OnEvent, Request, Role, StopReason, Usage};
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;

const DEFAULT_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

fn supports_server_fallback(model: &str) -> bool {
    matches!(
        model,
        "claude-fable-5-2"
            | "claude-fable-5-1"
            | "claude-fable-5"
            | "claude-mythos-5-2"
            | "claude-mythos-5-1"
            | "claude-opus-5-6"
            | "claude-opus-5-5"
            | "claude-opus-5"
            | "claude-sonnet-5-6"
            | "claude-sonnet-5-5"
    )
}

/// Does a model take adaptive thinking, and an effort? Both are set for a whole connection,
/// and the models from before Claude 4.6 refuse every request that has what they don't know.
fn takes(model: &str) -> (bool, bool) {
    match undated(model) {
        "claude-haiku-4-5" | "claude-sonnet-4-5" => (false, false),
        "claude-opus-4-5" => (false, true),
        _ => (true, true),
    }
}

fn image(media_type: &str, data: &str) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
}

fn to_wire_messages(provider: &str, messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        let mut content = Vec::new();
        // tool_result blocks must come first in a user message.
        let mut ordered: Vec<&Block> = m.content.iter().filter(|b| matches!(b, Block::ToolResult { .. })).collect();
        ordered.extend(m.content.iter().filter(|b| !matches!(b, Block::ToolResult { .. })));
        // Claude takes only text in the result of a failed call: its images follow the results.
        let mut after = Vec::new();
        let results = ordered.iter().filter(|b| matches!(b, Block::ToolResult { .. })).count();
        for (i, b) in ordered.into_iter().enumerate() {
            if i == results {
                content.append(&mut after);
            }
            match b {
                Block::Text { text } if !text.trim().is_empty() => content.push(json!({"type": "text", "text": text})),
                Block::Text { .. } => {}
                Block::ToolUse { id, name, input } => {
                    content.push(json!({"type": "tool_use", "id": plain_id(id), "name": name, "input": input}))
                }
                Block::ToolResult { tool_use_id, content: c, is_error, images } => {
                    let text = if c.is_empty() { "(no output)" } else { c.as_str() };
                    let mut result = json!({"type": "tool_result", "tool_use_id": plain_id(tool_use_id), "content": text, "is_error": is_error});
                    let images = images.iter().map(|i| image(&i.media_type, &i.data));
                    if *is_error {
                        after.extend(images);
                    } else if images.len() > 0 {
                        result["content"] = std::iter::once(json!({"type": "text", "text": text})).chain(images).collect();
                    }
                    content.push(result);
                }
                Block::Image { media_type, data } => content.push(image(media_type, data)),
                Block::Opaque { provider: p, value } if p == provider => content.push(value.clone()),
                Block::Opaque { .. } => {}
            }
        }
        content.append(&mut after);
        if content.is_empty() {
            content.push(json!({"type": "text", "text": "(empty)"}));
        }
        let role = match m.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        out.push(json!({"role": role, "content": content}));
    }
    out
}

/// Cache everything up to the end of the conversation. The next request starts
/// with the same messages and reads them from the cache at a fraction of the
/// price. The marker goes on the block rather than on the request, which servers
/// that imitate this API may not know.
fn cache_conversation(messages: &mut [Value]) {
    let Some(blocks) = messages.last_mut().and_then(|m| m["content"].as_array_mut()) else { return };
    // Thinking blocks can't carry the marker.
    let markable = |b: &&mut Value| matches!(b["type"].as_str(), Some("text" | "image" | "tool_use" | "tool_result"));
    if let Some(b) = blocks.iter_mut().rev().find(markable) {
        b["cache_control"] = json!({"type": "ephemeral"});
    }
}

/// More content blocks than any reply has.
const MAX_BLOCKS: usize = 10_000;

enum Partial {
    Text(String),
    Thinking { thinking: String, signature: String },
    Redacted(Value),
    ToolUse { id: String, name: String, json: String },
    /// Here one model declined and another one went on.
    Switch(Value),
    Other,
}

fn is_switch(block: &Value) -> bool {
    block["type"] == "fallback"
}

/// The tokens that went in, those from and for the cache among them.
fn count_input(usage: &mut Usage, told: &Value) {
    let n = |key: &str| told[key].as_u64().unwrap_or(0);
    usage.cache_read_tokens = n("cache_read_input_tokens");
    usage.cache_write_tokens = n("cache_creation_input_tokens");
    usage.input_tokens = n("input_tokens") + usage.cache_write_tokens + usage.cache_read_tokens;
}

fn auth(p: &Provider, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let rb = match p.cfg.resolve_key() {
        Some(key) => rb.header("x-api-key", key),
        None => rb,
    };
    rb.header("anthropic-version", p.cfg.api_version.as_deref().unwrap_or(DEFAULT_VERSION))
}

pub async fn complete(
    p: &Provider,
    model: &str,
    req: &Request<'_>,
    on: &mut OnEvent<'_>,
    cancel: &AtomicBool,
) -> Result<Completion, ProviderError> {
    // Sampling parameters (temperature, top_p, top_k) are rejected by current
    // Claude models and this API version, so only these two are passed on.
    let params = req.params.cloned().unwrap_or_default();
    let mut messages = to_wire_messages(&p.name, req.messages);
    if req.cache {
        cache_conversation(&mut messages);
    }
    let mut body = json!({
        "model": model,
        "max_tokens": params.max_tokens.unwrap_or(req.max_tokens),
        "messages": messages,
        "stream": true,
    });
    if !req.system.is_empty() {
        // Cache the (stable) system prompt + tools prefix.
        body["system"] = json!([{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}]);
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description,
                                "input_schema": t.input_schema, "eager_input_streaming": true}))
                .collect(),
        );
    }
    let (adaptive, graded) = takes(model);
    if let Some(th) = p.cfg.thinking.as_ref().filter(|th| adaptive || th["type"] != "adaptive") {
        body["thinking"] = th.clone();
    }
    let effort = params.reasoning_effort.as_ref().filter(|e| !e.is_empty()).or(p.cfg.effort.as_ref());
    if let Some(effort) = effort.filter(|_| graded) {
        body["output_config"] = json!({"effort": effort});
    }
    if !params.stop.is_empty() {
        body["stop_sequences"] = json!(params.stop);
    }
    let use_fallback = p.cfg.server_fallbacks.unwrap_or(true) && supports_server_fallback(model);
    if use_fallback {
        body["fallbacks"] = json!("default");
    }
    merge_extra(&mut body, &p.cfg.extra_body);

    let url = format!("{}/v1/messages", p.cfg.base_url.trim_end_matches('/'));
    let mut rb = auth(p, p.http.post(&url)).json(&body);
    // Without the header a conversation that holds such a switch is refused as well.
    let switched = |b: &Block| matches!(b, Block::Opaque { provider, value } if *provider == p.name && is_switch(value));
    if use_fallback || req.messages.iter().flat_map(|m| &m.content).any(switched) {
        rb = rb.header("anthropic-beta", FALLBACK_BETA);
    }
    let resp = check(p.apply_headers(rb).send().await?).await?;

    let mut parts: Vec<Partial> = Vec::new();
    let mut usage = Usage::default();
    let mut stop_reason: Option<String> = None;
    let mut refusal_category = String::new();
    let mut served_model = model.to_string();
    let mut ended = false;

    sse::for_each_event(resp, cancel, |ev| {
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) => return Ok(true),
        };
        let kind = v["type"].as_str().unwrap_or(ev.event.as_deref().unwrap_or(""));
        match kind {
            "message_start" => {
                let m = &v["message"];
                if let Some(id) = m["model"].as_str() {
                    served_model = id.to_string();
                }
                count_input(&mut usage, &m["usage"]);
            }
            "content_block_start" => {
                let idx = v["index"].as_u64().unwrap_or(parts.len() as u64) as usize;
                if idx > MAX_BLOCKS {
                    return Ok(true); // not a real index; don't allocate up to it
                }
                let cb = &v["content_block"];
                let part = match cb["type"].as_str().unwrap_or("") {
                    "text" => Partial::Text(cb["text"].as_str().unwrap_or("").to_string()),
                    "thinking" => Partial::Thinking {
                        thinking: cb["thinking"].as_str().unwrap_or("").to_string(),
                        signature: cb["signature"].as_str().unwrap_or("").to_string(),
                    },
                    "redacted_thinking" => Partial::Redacted(cb.clone()),
                    "tool_use" => {
                        let name = cb["name"].as_str().unwrap_or("").to_string();
                        on(Event::ToolStart(&name));
                        Partial::ToolUse { id: cb["id"].as_str().unwrap_or("").to_string(), name, json: String::new() }
                    }
                    _ if is_switch(cb) => {
                        if let Some(id) = cb["to"]["model"].as_str() {
                            served_model = id.to_string();
                        }
                        Partial::Switch(cb.clone())
                    }
                    _ => Partial::Other,
                };
                while parts.len() < idx {
                    parts.push(Partial::Other);
                }
                if parts.len() == idx {
                    parts.push(part);
                } else {
                    parts[idx] = part;
                }
            }
            "content_block_delta" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let d = &v["delta"];
                if let Some(part) = parts.get_mut(idx) {
                    match (d["type"].as_str().unwrap_or(""), part) {
                        ("text_delta", Partial::Text(t)) => {
                            let s = d["text"].as_str().unwrap_or("");
                            t.push_str(s);
                            on(Event::Text(s));
                        }
                        ("thinking_delta", Partial::Thinking { thinking, .. }) => {
                            let s = d["thinking"].as_str().unwrap_or("");
                            thinking.push_str(s);
                            on(Event::Thinking(s));
                        }
                        ("signature_delta", Partial::Thinking { signature, .. }) => {
                            signature.push_str(d["signature"].as_str().unwrap_or(""));
                        }
                        ("input_json_delta", Partial::ToolUse { json, .. }) => {
                            json.push_str(d["partial_json"].as_str().unwrap_or(""));
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    stop_reason = Some(s.to_string());
                }
                if let Some(c) = v["delta"]["stop_details"]["category"].as_str() {
                    refusal_category = c.to_string();
                }
                if let Some(o) = v["usage"]["output_tokens"].as_u64() {
                    usage.output_tokens = o;
                }
                // At the start it was what the model read that then declined.
                if v["usage"]["input_tokens"].is_u64() && parts.iter().any(|p| matches!(p, Partial::Switch(_))) {
                    count_input(&mut usage, &v["usage"]);
                }
            }
            "message_stop" => {
                ended = true;
                return Ok(false);
            }
            "error" => {
                let et = v["error"]["type"].as_str().unwrap_or("");
                let msg = format!("{et}: {}", v["error"]["message"].as_str().unwrap_or(""));
                // The status it would have had before the reply began.
                let status = match et {
                    "overloaded_error" => 529,
                    "api_error" | "timeout_error" => 500,
                    "rate_limit_error" => 429,
                    "billing_error" => 402,
                    "authentication_error" => 401,
                    "permission_error" => 403,
                    "request_too_large" => 413,
                    _ => 400,
                };
                return Err(refusal::in_stream(status, &v["error"], msg));
            }
            _ => {}
        }
        Ok(true)
    })
    .await?;
    if stop_reason.is_none() && !ended {
        return Err(cut_off());
    }

    // Whoever went on knows only the text from before the switch. The calls there were not
    // its own, and Claude refuses a conversation that holds any thinking from there.
    if let Some(n) = parts.iter().rposition(|p| matches!(p, Partial::Switch(_))) {
        for part in &mut parts[..n] {
            if !matches!(part, Partial::Text(_) | Partial::Switch(_)) {
                *part = Partial::Other;
            }
        }
    }
    let mut blocks = Vec::new();
    for part in parts {
        match part {
            Partial::Text(t) if !t.is_empty() => blocks.push(Block::Text { text: t }),
            Partial::Thinking { thinking, signature } => blocks.push(Block::Opaque {
                provider: p.name.clone(),
                value: json!({"type": "thinking", "thinking": thinking, "signature": signature}),
            }),
            Partial::Redacted(v) | Partial::Switch(v) => blocks.push(Block::Opaque { provider: p.name.clone(), value: v }),
            Partial::ToolUse { id, name, json } => {
                // With eager input streaming the API does not validate the JSON.
                blocks.push(Block::ToolUse { id, name, input: parse_tool_input(&json) });
            }
            _ => {}
        }
    }
    let stop = match stop_reason.as_deref() {
        Some("tool_use") => StopReason::ToolUse,
        Some("end_turn") | Some("stop_sequence") | None => StopReason::EndTurn,
        Some("max_tokens" | "model_context_window_exceeded") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal(refusal_category),
        Some(other) => StopReason::Other(other.to_string()),
    };
    Ok(Completion { blocks, stop, usage, served_by: format!("{}/{}", p.name, served_model) })
}

/// Cheap one-token request to see whether the account may use `model` at all.
pub async fn probe(p: &Provider, model: &str) -> Result<bool, ProviderError> {
    let body = json!({"model": model, "max_tokens": 1, "messages": [{"role": "user", "content": "hi"}]});
    let url = format!("{}/v1/messages", p.cfg.base_url.trim_end_matches('/'));
    let resp = p.apply_headers(auth(p, p.http.post(&url).json(&body))).send().await?;
    let status = resp.status().as_u16();
    Ok(status < 400 || usable(status))
}

pub async fn list_models(p: &Provider) -> Result<Vec<String>, ProviderError> {
    let url = format!("{}/v1/models?limit=100", p.cfg.base_url.trim_end_matches('/'));
    let resp = check(p.apply_headers(auth(p, p.http.get(&url))).send().await?).await?;
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).map_err(|e| ProviderError::Fatal(e.to_string()))?;
    Ok(v["data"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::testing::{ask, provider, serve, stream};

    #[tokio::test]
    async fn what_a_model_that_declined_left_behind_is_not_sent_back() {
        let text = |t: &str| json!({"type": "text", "text": t});
        let thinking = |signature: &str| json!({"type": "thinking", "thinking": "", "signature": signature});
        let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "Read", "input": {}});
        let switch = json!({"type": "fallback", "from": {"model": "claude-opus-5-6"}, "to": {"model": "claude-opus-5"}, "trigger": {"type": "refusal"}});
        let content = [thinking("first"), text("Start with"), call("t1"), switch.clone(), thinking("second"), text(" the bounds."), call("t2")];
        let tokens = |new: u64, cached: u64, output: u64| json!({"input_tokens": new, "cache_read_input_tokens": cached, "output_tokens": output});
        let end = json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": tokens(700, 0, 30)}).to_string();
        let mut events = vec![json!({"type": "message_start", "message": {"model": "claude-opus-5-6", "usage": tokens(5, 900, 1)}}).to_string()];
        events.extend(content.into_iter().enumerate().map(|(i, b)| json!({"type": "content_block_start", "index": i, "content_block": b}).to_string()));
        events.push(end.clone());
        let end = || stream(&[&end]);
        let (url, asked) = serve(vec![end(), stream(&[&events.join("\n\ndata: ")]), end(), end()]).await;
        let p = provider("anthropic", &url, "");

        let mut chat = vec![Message::user_text("hi")];
        ask(&p, "claude-haiku-5-5", &chat).await.unwrap();
        let c = ask(&p, "claude-opus-5-6", &chat).await.unwrap();
        assert_eq!(c.served_by, "p/claude-opus-5");
        assert_eq!((c.usage.input_tokens, c.usage.cache_read_tokens, c.usage.output_tokens), (700, 0, 30), "the tokens of the one that answered");
        let reply = Message { role: Role::Assistant, content: c.blocks };
        assert_eq!(reply.tool_uses().iter().map(|(id, _, _)| id.as_str()).collect::<Vec<_>>(), ["t2"], "a call of the other one would be run");
        let result = Block::ToolResult { tool_use_id: "t2".into(), content: "x".into(), is_error: false, images: Vec::new() };
        chat.extend([reply, Message { role: Role::User, content: vec![result] }]);
        for model in ["claude-opus-5-6", "claude-haiku-5-5"] {
            ask(&p, model, &chat).await.unwrap();
        }

        let asked = asked.lock().unwrap();
        let asked: Vec<_> = asked.iter().map(|r| r.split_once("\r\n\r\n").unwrap()).collect();
        // Haiku has nobody to take over. But the mark of the switch is only accepted with the header.
        assert_eq!(asked.iter().map(|(_, body)| body.contains("\"fallbacks\":\"default\"")).collect::<Vec<_>>(), [false, true, true, false]);
        assert_eq!(asked.iter().map(|(head, _)| head.contains(FALLBACK_BETA)).collect::<Vec<_>>(), [false, true, true, true]);
        for (_, body) in &asked[2..] {
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["messages"][1]["content"], json!([text("Start with"), switch, thinking("second"), text(" the bounds."), call("t2")]));
        }
    }

    #[tokio::test]
    async fn older_models_are_not_asked_for_what_they_refuse() {
        let end = || stream(&[r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#]);
        let (url, asked) = serve(vec![end(), end(), end()]).await;
        // As in the settings that Noesys comes with, for all models of the connection.
        let p = provider("anthropic", &url, "effort = \"high\"\nthinking = { type = \"adaptive\", display = \"summarized\" }");
        for model in ["claude-haiku-4-5-20251001", "claude-opus-4-5", "claude-haiku-5-5"] {
            ask(&p, model, &[Message::user_text("hi")]).await.unwrap();
        }
        let asked: Vec<_> = asked.lock().unwrap().iter().map(|r| ["\"thinking\":", "\"effort\":"].map(|k| r.contains(k))).collect();
        assert_eq!(asked, [[false, false], [false, true], [true, true]]);
    }

    #[tokio::test]
    async fn a_full_context_cuts_a_reply_off_too() {
        for reason in ["max_tokens", "model_context_window_exceeded"] {
            let end = json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 1}}).to_string();
            let (url, _) = serve(vec![stream(&[&end])]).await;
            let c = ask(&provider("anthropic", &url, ""), "claude-haiku-4-5", &[Message::user_text("hi")]).await.unwrap();
            assert_eq!(c.stop, StopReason::MaxTokens, "{reason}");
        }
    }

    fn markers(v: &Value) -> usize {
        v.to_string().matches("cache_control").count()
    }

    #[test]
    fn the_marker_moves_along_and_changes_nothing_else() {
        let call = Message {
            role: Role::Assistant,
            content: vec![Block::ToolUse { id: "t1".into(), name: "Read".into(), input: json!({"b": 1, "a": 2}) }],
        };
        let result = Message {
            role: Role::User,
            content: vec![Block::ToolResult { tool_use_id: "t1".into(), content: "data".into(), is_error: false, images: Vec::new() }],
        };
        let history = [Message::user_text("hi"), call, result];
        for n in [1, 3] {
            let plain = to_wire_messages("anthropic", &history[..n]);
            let mut marked = plain.clone();
            cache_conversation(&mut marked);
            // One marker, on the last block; without it the bytes are the same.
            assert_eq!(markers(&json!(marked)), 1);
            let last = marked.last_mut().unwrap()["content"].as_array_mut().unwrap().last_mut().unwrap();
            assert_eq!(last.as_object_mut().unwrap().remove("cache_control"), Some(json!({"type": "ephemeral"})));
            assert_eq!(json!(marked).to_string(), json!(plain).to_string());
        }
    }

    #[test]
    fn images_of_tools_go_into_their_result() {
        let result = |id: &str, is_error| Block::ToolResult {
            tool_use_id: id.into(),
            content: "shot".into(),
            is_error,
            images: vec![crate::types::Image { media_type: "image/png".into(), data: id.into() }],
        };
        let m = Message { role: Role::User, content: vec![result("a", true), result("b", false), Block::Text { text: "hi".into() }] };
        let wire = to_wire_messages("p", &[m]);
        let c = wire[0]["content"].as_array().unwrap();
        let types: Vec<_> = c.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["tool_result", "tool_result", "image", "text"]);
        assert_eq!((&c[0]["content"], &c[2]), (&json!("shot"), &image("image/png", "a")), "a failed call's result holds only text");
        assert_eq!(c[1]["content"], json!([{"type": "text", "text": "shot"}, image("image/png", "b")]));
    }

    #[test]
    fn thinking_is_never_marked() {
        let thinking = json!({"type": "thinking", "thinking": "", "signature": "s"});
        let mut m = vec![json!({"role": "assistant", "content": [{"type": "text", "text": "a"}, thinking]})];
        cache_conversation(&mut m);
        assert!(m[0]["content"][0].get("cache_control").is_some());
        assert_eq!(m[0]["content"][1], thinking);
        let mut only = vec![json!({"role": "assistant", "content": [thinking]})];
        cache_conversation(&mut only);
        assert_eq!(markers(&json!(only)), 0);
        cache_conversation(&mut []);
    }
}
