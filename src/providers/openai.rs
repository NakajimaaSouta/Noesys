//! OpenAI-compatible Chat Completions adapter (streaming + function tools).

use super::{check, cut_off, merge_extra, new_id, parse_tool_input, refusal, sse, usable, written, Provider, ProviderError};
use crate::types::{Block, Completion, Event, Message, OnEvent, Request, Role, StopReason, Usage};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;

async fn send(p: &Provider, mut rb: reqwest::RequestBuilder) -> Result<reqwest::Response, ProviderError> {
    if let Some(key) = p.cfg.resolve_key() {
        rb = rb.bearer_auth(key);
    }
    Ok(p.apply_headers(rb).send().await?)
}

fn to_wire_messages(provider: &str, system: &str, messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    if !system.is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for m in messages {
        match m.role {
            Role::User => {
                let image = |mt: &str, data: &str| json!({"type": "image_url", "image_url": {"url": format!("data:{mt};base64,{data}")}});
                // Only a user message can hold images: those of tools come after all results.
                let mut parts = Vec::new();
                // Tool results must directly follow the assistant tool_calls.
                for b in &m.content {
                    if let Block::ToolResult { tool_use_id, content, is_error, images } = b {
                        let content = if *is_error { format!("ERROR: {content}") } else { content.clone() };
                        out.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}));
                        if !images.is_empty() {
                            parts.push(json!({"type": "text", "text": format!("Returned by the tool call {tool_use_id}, not sent by the user:")}));
                            parts.extend(images.iter().map(|i| image(&i.media_type, &i.data)));
                        }
                    }
                }
                let text = m.text();
                let images = m.images();
                if !images.is_empty() || !parts.is_empty() {
                    // Vision input: an array of text and image_url parts.
                    if !text.is_empty() {
                        parts.push(json!({"type": "text", "text": text}));
                    }
                    for (mt, data) in images {
                        parts.push(image(mt, data));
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
                // What this service wants back as it was (see `kept`).
                for b in &m.content {
                    let Block::Opaque { provider: p, value } = b else { continue };
                    if p != provider {
                        continue;
                    }
                    if let Some(r) = value.get("reasoning_content") {
                        msg["reasoning_content"] = r.clone();
                    }
                    let calls = msg.get_mut("tool_calls").and_then(Value::as_array_mut);
                    if let Some(call) = calls.and_then(|c| c.iter_mut().find(|c| c["id"] == value["tool_call_id"])) {
                        call["extra_content"] = value["extra_content"].clone();
                    }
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
    /// Gemini's signature of the call.
    extra: Value,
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

/// The HTTP status that an error inside a reply stands for. OpenRouter gives it as the
/// code, others a word; without either, asking again is worth a try.
fn stream_status(err: &Value) -> u16 {
    let number = err["code"].as_u64().or_else(|| err["code"].as_str()?.parse().ok());
    match number.and_then(|n| u16::try_from(n).ok()) {
        Some(n) if (400..600).contains(&n) => n,
        _ if [&err["code"], &err["type"]].iter().any(|c| c.as_str().is_some_and(|c| c.contains("rate_limit"))) => 429,
        _ => 500,
    }
}

pub async fn complete(
    p: &Provider,
    model: &str,
    req: &Request<'_>,
    on: &mut OnEvent<'_>,
    cancel: &AtomicBool,
) -> Result<Completion, ProviderError> {
    let mut messages = to_wire_messages(&p.name, req.system, req.messages);
    p.needs.meet(&mut messages);
    let mut body = json!({
        "model": model,
        "messages": messages,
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
    let resp = check(send(p, p.http.post(&url).json(&body)).await?).await?;

    let mut text = String::new();
    let mut held = written::Held::default();
    let mut reasoning = String::new();
    let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
    let mut finish: Option<String> = None;
    let mut usage = Usage::default();
    let mut done = false;

    sse::for_each_event(resp, cancel, |ev| {
        if ev.data.trim() == "[DONE]" {
            done = true;
            return Ok(false);
        }
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) => return Ok(true),
        };
        if let Some(err) = v.get("error") {
            return Err(refusal::in_stream(stream_status(err), err, format!("provider error: {err}")));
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
                if key == "reasoning_content" && p.needs.reasoning() {
                    reasoning.push_str(r);
                }
            }
        }
        if let Some(t) = delta["content"].as_str() {
            if !t.is_empty() {
                text.push_str(t);
                match if req.tools.is_empty() { t } else { held.more(&text, req.tools) } {
                    "" => {}
                    t => on(Event::Text(t)),
                }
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
                if let Some(extra) = tc.get("extra_content") {
                    entry.extra = extra.clone();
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
    if finish.is_none() && !done {
        return Err(cut_off());
    }

    if !req.tools.is_empty() {
        let found = if calls.is_empty() { written::calls(&text, req.tools, req.messages) } else { None };
        if let Some((at, found)) = found {
            text.truncate(text[..at].trim_end().len());
            calls = (0..).zip(found.into_iter().map(|(name, input)| PartialCall { name, args: input.to_string(), ..Default::default() })).collect();
        }
        match held.rest(&text) {
            "" => {}
            rest => on(Event::Text(rest)),
        }
    }

    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(Block::Text { text });
    }
    let has_calls = !calls.is_empty();
    let kept = |value: Value| Block::Opaque { provider: p.name.clone(), value };
    // Some servers start with "call_0" in every reply. Claude, who may go on with this
    // conversation, takes each id only once.
    let mut ids: HashSet<String> = req.messages.iter().flat_map(|m| m.tool_uses()).map(|(id, _, _)| id).collect();
    for (_, c) in calls {
        let input = parse_tool_input(&c.args);
        let id = if c.id.is_empty() || ids.contains(&c.id) { new_id("call") } else { c.id };
        ids.insert(id.clone());
        let extra = (!c.extra.is_null()).then(|| kept(json!({"tool_call_id": id, "extra_content": c.extra})));
        blocks.push(Block::ToolUse { id, name: c.name, input });
        blocks.extend(extra);
    }
    if !reasoning.is_empty() && !blocks.is_empty() {
        blocks.insert(0, kept(json!({"reasoning_content": reasoning})));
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
    let text = check(send(p, p.http.post(&url).json(body)).await?).await?.text().await.unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| ProviderError::Fatal(format!("bad image response: {e}")))
}

pub async fn list_models(p: &Provider) -> Result<Vec<String>, ProviderError> {
    let url = format!("{}/models", p.cfg.base_url.trim_end_matches('/'));
    let text = check(send(p, p.http.get(&url)).await?).await?.text().await.unwrap_or_default();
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
    let status = send(p, p.http.post(&url).json(&body)).await?.status().as_u16();
    Ok(status < 400 || usable(status))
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
        let wire = to_wire_messages("p", "", &[empty, call]);
        assert_eq!(wire[0]["content"], "");
        assert!(wire[1]["content"].is_null());
    }

    #[test]
    fn images_of_tools_follow_all_results() {
        let result = |id: &str, images| Block::ToolResult { tool_use_id: id.into(), content: "shot".into(), is_error: false, images };
        let png = crate::types::Image { media_type: "image/png".into(), data: "AA".into() };
        let m = Message { role: Role::User, content: vec![result("a", vec![png]), result("b", vec![]), Block::Text { text: "hi".into() }] };
        let wire = to_wire_messages("p", "", &[m]);
        assert_eq!(wire.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["tool", "tool", "user"]);
        assert_eq!(wire[0]["content"], "shot");
        let parts = wire[2]["content"].as_array().unwrap();
        assert!(parts[0]["text"].as_str().unwrap().contains("tool call a"));
        assert_eq!((&parts[1]["image_url"]["url"], &parts[2]["text"]), (&json!("data:image/png;base64,AA"), &json!("hi")));
    }

    /// The messages in a request that a test server got.
    fn sent(request: &str) -> Vec<Value> {
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        body["messages"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn a_conversation_that_another_model_began_is_taken_over() {
        use crate::providers::testing::*;
        let refuse = |why: &str| refuse(400, "", why);
        let done = stream(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]);
        let begun = [
            Message::user_text("hi"),
            Message { role: Role::Assistant, content: vec![Block::ToolUse { id: "toolu_01".into(), name: "LS".into(), input: json!({}) }] },
            Message { role: Role::User, content: vec![Block::ToolResult { tool_use_id: "toolu_01".into(), content: "a".into(), is_error: false, images: vec![] }] },
        ];
        let (url, asked) = serve(vec![
            refuse("Tool call id was toolu_01 but must be a-z, A-Z, 0-9, with a length of 9."),
            refuse("Function call is missing a thought_signature in functionCall parts."),
            refuse("The `reasoning_content` in the thinking mode must be passed back to the API."),
            done.clone(),
            done,
            refuse("The `reasoning_content` is wrong."),
        ])
        .await;
        let p = provider("openai", &url, "");
        assert!(ask(&p, "m", &begun).await.is_ok());
        // It stays known: no refusal before the next one.
        assert!(ask(&p, "m", &begun).await.is_ok());
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 5);
        let first = sent(&asked[0]);
        assert_eq!((&first[1]["tool_calls"][0]["id"], first[1].get("reasoning_content")), (&json!("toolu_01"), None));
        for request in &asked[3..] {
            let m = sent(request);
            let call = &m[1]["tool_calls"][0];
            assert_eq!((call["id"].as_str().unwrap().len(), &call["id"]), (9, &m[2]["tool_call_id"]));
            assert_eq!(call["extra_content"]["google"]["thought_signature"], "skip_thought_signature_validator");
            assert_eq!(m[1]["reasoning_content"], "");
        }
        assert!(matches!(ask(&p, "m", &begun).await, Err(ProviderError::Fatal(_))), "what is met already isn't tried again");
    }

    #[tokio::test]
    async fn signatures_and_thinking_go_back_to_the_service_they_came_from() {
        use crate::providers::testing::*;
        let call = r#"{"choices":[{"delta":{"reasoning_content":"hmm","tool_calls":[{"index":0,"id":"call_0","extra_content":{"google":{"thought_signature":"S"}},"function":{"name":"LS","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
        let (url, asked) = serve(vec![stream(&[call]), stream(&[call]), stream(&[call])]).await;
        let p = provider("openai", &url, "");
        let mut chat = vec![Message::user_text("hi")];
        for _ in 0..3 {
            let c = ask(&p, "m", &chat).await.unwrap();
            chat.push(Message { role: Role::Assistant, content: c.blocks });
            let id = chat.last().unwrap().tool_uses()[0].0.clone();
            chat.push(Message { role: Role::User, content: vec![Block::ToolResult { tool_use_id: id, content: "a".into(), is_error: false, images: vec![] }] });
            // From the first refusal on, thinking is kept too.
            p.needs.learn("reasoning_content");
        }
        let m = sent(asked.lock().unwrap().last().unwrap());
        assert_eq!(m.len(), 5);
        assert_eq!([&m[1]["reasoning_content"], &m[3]["reasoning_content"]], [&json!(""), &json!("hmm")]);
        for (a, r) in [(1, 2), (3, 4)] {
            assert_eq!(m[a]["tool_calls"][0]["extra_content"]["google"]["thought_signature"], "S");
            assert_eq!(m[a]["tool_calls"][0]["id"], m[r]["tool_call_id"]);
        }
        assert_ne!(m[1]["tool_calls"][0]["id"], m[3]["tool_calls"][0]["id"], "each call has an id of its own");
        let other = to_wire_messages("other", "", &chat);
        assert!(!json!(other).to_string().contains("signature") && !json!(other).to_string().contains("hmm"));
    }

    #[tokio::test]
    async fn a_call_that_comes_as_text_is_one() {
        use crate::providers::testing::*;
        let say = |t: &str| json!({"choices": [{"delta": {"content": t}}]}).to_string();
        let end = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let pieces = ["I'll look.\n\n<tool", "_call>\n{\"name\": \"LS\", \"argu", "ments\": {\"path\": \"src\"}}\n</tool_call>"];
        let events: Vec<String> = pieces.iter().map(|p| say(p)).chain([end.to_string()]).collect();
        let reply = stream(&events.iter().map(String::as_str).collect::<Vec<_>>());
        let (url, _) = serve(vec![reply.clone(), reply]).await;
        let p = provider("openai", &url, "");
        let messages = [Message::user_text("hi")];
        let tools = crate::tools::specs(true, &Default::default());
        for tools in [&tools[..], &[]] {
            let mut seen = String::new();
            let req = Request { system: "", messages: &messages, tools, max_tokens: 16, params: None, cache: false };
            let mut on = |e: Event<'_>| if let Event::Text(t) = e { seen.push_str(t) };
            let c = p.complete("m", &req, &mut on, &AtomicBool::new(false)).await.unwrap();
            let m = Message { role: Role::Assistant, content: c.blocks };
            if tools.is_empty() {
                // Nothing to call: it stays what it is.
                assert_eq!((seen.as_str(), m.text().as_str(), c.stop), (pieces.concat().as_str(), pieces.concat().as_str(), StopReason::EndTurn));
                continue;
            }
            assert_eq!((seen.trim_end(), m.text().as_str(), c.stop), ("I'll look.", "I'll look.", StopReason::ToolUse));
            let calls = m.tool_uses();
            assert_eq!((calls.len(), calls[0].1.as_str(), &calls[0].2), (1, "LS", &json!({"path": "src"})));
            assert!(!calls[0].0.is_empty());
        }
    }

    #[test]
    fn tool_input_is_always_an_object() {
        assert_eq!(parse_tool_input(""), json!({}));
        assert_eq!(parse_tool_input("{\"a\":1}"), json!({"a": 1}));
        assert_eq!(parse_tool_input("[1]")["__invalid_json"], "[1]");
        assert_eq!(parse_tool_input("{\"a\":")["__invalid_json"], "{\"a\":");
    }
}
