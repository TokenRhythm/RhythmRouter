use super::ir::{
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalRole, CanonicalTool,
    ContentBlock,
};
use super::{extract_anthropic_usage, extract_openai_usage, ByteStream};
use anyhow::{Context, Result};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

fn sse_event(event: &str, data: Value) -> Bytes {
    Bytes::from(format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(&data).unwrap_or_default()
    ))
}

fn parse_data_url(url: &str) -> (String, String) {
    if let Some(rest) = url.strip_prefix("data:") {
        if let Some((meta, data)) = rest.split_once(',') {
            let media = meta.split(';').next().unwrap_or("image/png").to_string();
            return (media, data.to_string());
        }
    }
    ("image/png".into(), url.to_string())
}

fn extract_responses_text(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| {
                p.get("text")
                    .or_else(|| p.get("output_text"))
                    .or_else(|| p.get("input_text"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Object(obj)) => obj
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| Value::Object(obj.clone()).to_string()),
        _ => String::new(),
    }
}

/// Decodes an OpenAI Responses API (`POST /v1/responses`) request body (used by Codex CLI/Desktop)
/// into our canonical protocol-agnostic IR.
pub fn decode_responses_request(body: &Value) -> Result<CanonicalRequest> {
    let obj = body
        .as_object()
        .context("Responses API request body must be a JSON object")?;
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("rhythm/auto")
        .to_string();

    let mut system = Vec::new();
    if let Some(instr) = obj.get("instructions").and_then(Value::as_str) {
        if !instr.trim().is_empty() {
            system.push(instr.to_string());
        }
    }

    let mut messages: Vec<CanonicalMessage> = Vec::new();

    match obj.get("input") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                messages.push(CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text { text: s.clone() }],
                });
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                let item_type = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                match item_type {
                    "function_call" | "custom_tool_call" => {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let raw_args = item
                            .get("arguments")
                            .or_else(|| item.get("input"))
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        let input = serde_json::from_str::<Value>(raw_args)
                            .unwrap_or_else(|_| json!({ "input": raw_args }));
                        let block = ContentBlock::ToolUse {
                            id: call_id,
                            name,
                            input,
                        };
                        if let Some(last) = messages.last_mut() {
                            if last.role == CanonicalRole::Assistant {
                                last.blocks.push(block);
                                continue;
                            }
                        }
                        messages.push(CanonicalMessage {
                            role: CanonicalRole::Assistant,
                            blocks: vec![block],
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let content = extract_responses_text(item.get("output"));
                        messages.push(CanonicalMessage {
                            role: CanonicalRole::Tool,
                            blocks: vec![ContentBlock::ToolResult {
                                tool_use_id: call_id,
                                content,
                                is_error: false,
                            }],
                        });
                    }
                    "reasoning" => {
                        let summary_text = item
                            .get("summary")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        if !summary_text.is_empty() {
                            let block = ContentBlock::Thinking {
                                thinking: summary_text,
                                signature: None,
                            };
                            if let Some(last) = messages.last_mut() {
                                if last.role == CanonicalRole::Assistant {
                                    last.blocks.push(block);
                                    continue;
                                }
                            }
                            messages.push(CanonicalMessage {
                                role: CanonicalRole::Assistant,
                                blocks: vec![block],
                            });
                        }
                    }
                    _ => {
                        // Standard message item (`type: "message"` or omitted)
                        let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        if role_str == "system" || role_str == "developer" {
                            let text = extract_responses_text(item.get("content"));
                            if !text.trim().is_empty() {
                                system.push(text);
                            }
                            continue;
                        }
                        let role = if role_str == "assistant" {
                            CanonicalRole::Assistant
                        } else {
                            CanonicalRole::User
                        };
                        let mut blocks = Vec::new();
                        match item.get("content") {
                            Some(Value::String(s)) if !s.is_empty() => {
                                blocks.push(ContentBlock::Text { text: s.clone() });
                            }
                            Some(Value::Array(parts)) => {
                                for part in parts {
                                    let ptype =
                                        part.get("type").and_then(Value::as_str).unwrap_or("");
                                    match ptype {
                                        "input_text" | "output_text" | "text" => {
                                            if let Some(t) =
                                                part.get("text").and_then(Value::as_str)
                                            {
                                                if !t.is_empty() {
                                                    blocks.push(ContentBlock::Text {
                                                        text: t.to_string(),
                                                    });
                                                }
                                            }
                                        }
                                        "input_image" | "image_url" => {
                                            let url_opt = part.get("image_url").and_then(|u| {
                                                u.as_str().or_else(|| {
                                                    u.get("url").and_then(Value::as_str)
                                                })
                                            });
                                            if let Some(url) = url_opt {
                                                let (media_type, data) = parse_data_url(url);
                                                blocks
                                                    .push(ContentBlock::Image { media_type, data });
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                        if !blocks.is_empty() {
                            messages.push(CanonicalMessage { role, blocks });
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ttype = t.get("type").and_then(Value::as_str).unwrap_or("function");
            match ttype {
                "function" => {
                    // Responses API puts name/description/parameters at top level of tool;
                    // fall back to nested `function` object for robustness.
                    let src = t
                        .get("function")
                        .and_then(Value::as_object)
                        .unwrap_or_else(|| t.as_object().expect("tool must be object"));
                    if let Some(name) = src.get("name").and_then(Value::as_str) {
                        tools.push(CanonicalTool {
                            name: name.to_string(),
                            description: src
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            input_schema: src
                                .get("parameters")
                                .cloned()
                                .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                        });
                    }
                }
                "custom" => {
                    if let Some(name) = t.get("name").and_then(Value::as_str) {
                        tools.push(CanonicalTool {
                            name: name.to_string(),
                            description: t
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            input_schema: json!({
                                "type": "object",
                                "properties": {
                                    "input": { "type": "string" }
                                },
                                "required": ["input"]
                            }),
                        });
                    }
                }
                _ => {
                    // Skip hosted Responses-only tools (`web_search`, `file_search`, etc.)
                }
            }
        }
    }

    let raw_effort = obj
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("reasoning_effort").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (thinking_enabled, reasoning_effort) = match raw_effort {
        Some(e) if matches!(e.to_ascii_lowercase().as_str(), "none" | "off" | "disabled") => {
            (Some(false), None)
        }
        Some(e) => (Some(true), Some(e)),
        None => (None, None),
    };

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        stream: obj.get("stream").and_then(Value::as_bool).unwrap_or(false),
        max_tokens: obj
            .get("max_output_tokens")
            .or_else(|| obj.get("max_completion_tokens"))
            .or_else(|| obj.get("max_tokens"))
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        temperature: obj.get("temperature").and_then(Value::as_f64),
        top_p: obj.get("top_p").and_then(Value::as_f64),
        thinking_enabled,
        reasoning_effort,
    })
}

/// Encodes a non-streaming `CanonicalResponse` as an OpenAI Responses API JSON object.
pub fn encode_responses_response(resp: &CanonicalResponse, client_model: &str) -> Value {
    let resp_id = format!("resp_{}", Uuid::new_v4().simple());
    let created_at = chrono::Utc::now().timestamp();
    let mut output = Vec::new();
    let mut text_parts = Vec::new();
    let mut reasoning_parts = Vec::new();

    for b in &resp.blocks {
        match b {
            ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                reasoning_parts.push(thinking.clone());
            }
            ContentBlock::Text { text } => {
                text_parts.push(text.clone());
            }
            ContentBlock::ToolUse { id, name, input } => {
                output.push(json!({
                    "id": format!("fc_{}", Uuid::new_v4().simple()),
                    "type": "function_call",
                    "status": "completed",
                    "call_id": id,
                    "name": name,
                    "arguments": serde_json::to_string(input).unwrap_or_else(|_| "{}".into())
                }));
            }
            _ => {}
        }
    }

    if !reasoning_parts.is_empty() {
        output.insert(
            0,
            json!({
                "id": format!("rs_{}", Uuid::new_v4().simple()),
                "type": "reasoning",
                "summary": [{ "type": "summary_text", "text": reasoning_parts.join("\n") }]
            }),
        );
    }

    if !text_parts.is_empty() {
        let msg_item = json!({
            "id": format!("msg_{}", Uuid::new_v4().simple()),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": text_parts.join("\n"), "annotations": [] }]
        });
        let pos = usize::from(!reasoning_parts.is_empty());
        output.insert(pos, msg_item);
    }

    let input_total = resp.usage.input_tokens + resp.usage.cache_write_tokens;
    json!({
        "id": resp_id,
        "object": "response",
        "created_at": created_at,
        "status": "completed",
        "model": client_model,
        "output": output,
        "usage": {
            "input_tokens": input_total,
            "input_tokens_details": { "cached_tokens": resp.usage.cache_read_tokens },
            "output_tokens": resp.usage.output_tokens,
            "output_tokens_details": { "reasoning_tokens": resp.usage.reasoning_tokens },
            "total_tokens": input_total + resp.usage.output_tokens
        }
    })
}

fn build_responses_shell(
    resp_id: &str,
    created_at: i64,
    client_model: &str,
    status: &str,
    output: Vec<Value>,
    usage: Option<Value>,
) -> Value {
    let mut obj = json!({
        "id": resp_id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "model": client_model,
        "output": output
    });
    if let Some(u) = usage {
        obj["usage"] = u;
    }
    obj
}

fn close_reasoning_events(output_index: u32, item_id: &str, text: &str) -> (Vec<Bytes>, Value) {
    let item = json!({
        "id": item_id,
        "type": "reasoning",
        "summary": [{ "type": "summary_text", "text": text }]
    });
    let events = vec![
        sse_event(
            "response.reasoning_summary_text.done",
            json!({
                "type": "response.reasoning_summary_text.done",
                "item_id": item_id,
                "output_index": output_index,
                "summary_index": 0,
                "text": text
            }),
        ),
        sse_event(
            "response.reasoning_summary_part.done",
            json!({
                "type": "response.reasoning_summary_part.done",
                "item_id": item_id,
                "output_index": output_index,
                "summary_index": 0,
                "part": { "type": "summary_text", "text": text }
            }),
        ),
        sse_event(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item
            }),
        ),
    ];
    (events, item)
}

fn close_message_events(output_index: u32, item_id: &str, text: &str) -> (Vec<Bytes>, Value) {
    let item = json!({
        "id": item_id,
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": text, "annotations": [] }]
    });
    let events = vec![
        sse_event(
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": item_id,
                "output_index": output_index,
                "content_index": 0,
                "text": text
            }),
        ),
        sse_event(
            "response.content_part.done",
            json!({
                "type": "response.content_part.done",
                "item_id": item_id,
                "output_index": output_index,
                "content_index": 0,
                "part": { "type": "output_text", "text": text, "annotations": [] }
            }),
        ),
        sse_event(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item
            }),
        ),
    ];
    (events, item)
}

fn close_function_call_events(
    output_index: u32,
    item_id: &str,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> (Vec<Bytes>, Value) {
    let args = if arguments.trim().is_empty() {
        "{}"
    } else {
        arguments
    };
    let item = json!({
        "id": item_id,
        "type": "function_call",
        "status": "completed",
        "call_id": call_id,
        "name": name,
        "arguments": args
    });
    let events = vec![
        sse_event(
            "response.function_call_arguments.done",
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": item_id,
                "output_index": output_index,
                "arguments": args
            }),
        ),
        sse_event(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item
            }),
        ),
    ];
    (events, item)
}

struct OpenToolCall {
    output_index: u32,
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
}

/// Translates an upstream OpenAI Chat Completions SSE stream into an OpenAI Responses API SSE stream
/// (used when Codex CLI/Desktop routes to OpenAI Chat models like DeepSeek / GLM / Qwen / NeoHorse).
pub fn openai_sse_to_responses_sse<S>(upstream: S, client_model: String) -> ByteStream
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let mut upstream = Box::pin(upstream);
    let resp_id = format!("resp_{}", Uuid::new_v4().simple());
    let created_at = chrono::Utc::now().timestamp();

    let stream = async_stream::stream! {
        let initial = build_responses_shell(&resp_id, created_at, &client_model, "in_progress", vec![], None);
        yield Ok(sse_event("response.created", json!({ "type": "response.created", "response": initial })));
        yield Ok(sse_event("response.in_progress", json!({ "type": "response.in_progress", "response": initial })));

        let mut buf = String::new();
        let mut next_output_index: u32 = 0;
        let mut completed_output: Vec<Value> = Vec::new();

        // Active reasoning item state
        let mut reasoning_state: Option<(u32, String, String)> = None;
        // Active message item state
        let mut message_state: Option<(u32, String, String)> = None;
        // Open tool calls indexed by OpenAI `tool_call.index`
        let mut open_tools: BTreeMap<usize, OpenToolCall> = BTreeMap::new();

        let mut input_tokens: i64 = 0;
        let mut output_tokens: i64 = 0;
        let mut cached_tokens: i64 = 0;
        let mut reasoning_tokens: i64 = 0;

        while let Some(chunk) = upstream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    yield Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
                    return;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(data) else { continue };

                if let Some(u) = val.get("usage") {
                    let parsed = extract_openai_usage(Some(u));
                    if parsed.input_tokens > 0 {
                        input_tokens = parsed.input_tokens;
                    }
                    if parsed.output_tokens > 0 {
                        output_tokens = parsed.output_tokens;
                    }
                    if parsed.cache_read_tokens > 0 {
                        cached_tokens = parsed.cache_read_tokens;
                    }
                    if parsed.reasoning_tokens > 0 {
                        reasoning_tokens = parsed.reasoning_tokens;
                    }
                }

                let Some(choice) = val.get("choices").and_then(Value::as_array).and_then(|c| c.first()) else {
                    continue;
                };
                let Some(delta) = choice.get("delta") else { continue };

                // 1. Reasoning delta (`reasoning_content` / `reasoning`)
                let reasoning_delta = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if let Some(rt) = reasoning_delta {
                    if reasoning_state.is_none() {
                        let out_idx = next_output_index;
                        next_output_index += 1;
                        let item_id = format!("rs_{}", Uuid::new_v4().simple());
                        yield Ok(sse_event(
                            "response.output_item.added",
                            json!({
                                "type": "response.output_item.added",
                                "output_index": out_idx,
                                "item": { "id": item_id, "type": "reasoning", "status": "in_progress", "summary": [] }
                            }),
                        ));
                        yield Ok(sse_event(
                            "response.reasoning_summary_part.added",
                            json!({
                                "type": "response.reasoning_summary_part.added",
                                "item_id": item_id,
                                "output_index": out_idx,
                                "summary_index": 0,
                                "part": { "type": "summary_text", "text": "" }
                            }),
                        ));
                        reasoning_state = Some((out_idx, item_id, String::new()));
                    }
                    if let Some((out_idx, ref item_id, ref mut acc)) = reasoning_state {
                        acc.push_str(rt);
                        yield Ok(sse_event(
                            "response.reasoning_summary_text.delta",
                            json!({
                                "type": "response.reasoning_summary_text.delta",
                                "item_id": item_id,
                                "output_index": out_idx,
                                "summary_index": 0,
                                "delta": rt
                            }),
                        ));
                    }
                }

                // 2. Text content delta
                if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    if let Some((r_idx, r_id, r_text)) = reasoning_state.take() {
                        let (evs, item) = close_reasoning_events(r_idx, &r_id, &r_text);
                        for ev in evs {
                            yield Ok(ev);
                        }
                        completed_output.push(item);
                    }
                    if message_state.is_none() {
                        let out_idx = next_output_index;
                        next_output_index += 1;
                        let item_id = format!("msg_{}", Uuid::new_v4().simple());
                        yield Ok(sse_event(
                            "response.output_item.added",
                            json!({
                                "type": "response.output_item.added",
                                "output_index": out_idx,
                                "item": { "id": item_id, "type": "message", "status": "in_progress", "role": "assistant", "content": [] }
                            }),
                        ));
                        yield Ok(sse_event(
                            "response.content_part.added",
                            json!({
                                "type": "response.content_part.added",
                                "item_id": item_id,
                                "output_index": out_idx,
                                "content_index": 0,
                                "part": { "type": "output_text", "text": "", "annotations": [] }
                            }),
                        ));
                        message_state = Some((out_idx, item_id, String::new()));
                    }
                    if let Some((out_idx, ref item_id, ref mut acc)) = message_state {
                        acc.push_str(text);
                        yield Ok(sse_event(
                            "response.output_text.delta",
                            json!({
                                "type": "response.output_text.delta",
                                "item_id": item_id,
                                "output_index": out_idx,
                                "content_index": 0,
                                "delta": text
                            }),
                        ));
                    }
                }

                // 3. Tool calls delta
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    if let Some((r_idx, r_id, r_text)) = reasoning_state.take() {
                        let (evs, item) = close_reasoning_events(r_idx, &r_id, &r_text);
                        for ev in evs {
                            yield Ok(ev);
                        }
                        completed_output.push(item);
                    }
                    if let Some((m_idx, m_id, m_text)) = message_state.take() {
                        let (evs, item) = close_message_events(m_idx, &m_id, &m_text);
                        for ev in evs {
                            yield Ok(ev);
                        }
                        completed_output.push(item);
                    }
                    for tc in tcs {
                        let tc_idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let call_id_in = tc.get("id").and_then(Value::as_str);
                        let name_in = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str);
                        let args_in = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str);

                        if !open_tools.contains_key(&tc_idx) {
                            let out_idx = next_output_index;
                            next_output_index += 1;
                            let item_id = format!("fc_{}", Uuid::new_v4().simple());
                            let call_id = call_id_in
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("call_{tc_idx}"));
                            let name = name_in.unwrap_or("").to_string();
                            yield Ok(sse_event(
                                "response.output_item.added",
                                json!({
                                    "type": "response.output_item.added",
                                    "output_index": out_idx,
                                    "item": {
                                        "id": item_id,
                                        "type": "function_call",
                                        "status": "in_progress",
                                        "call_id": call_id,
                                        "name": name,
                                        "arguments": ""
                                    }
                                }),
                            ));
                            open_tools.insert(
                                tc_idx,
                                OpenToolCall {
                                    output_index: out_idx,
                                    item_id,
                                    call_id,
                                    name,
                                    arguments: String::new(),
                                },
                            );
                        }
                        if let Some(entry) = open_tools.get_mut(&tc_idx) {
                            if let Some(cid) = call_id_in.filter(|s| !s.is_empty()) {
                                entry.call_id = cid.to_string();
                            }
                            if let Some(n) = name_in.filter(|s| !s.is_empty()) {
                                entry.name.push_str(n);
                            }
                            if let Some(a) = args_in.filter(|s| !s.is_empty()) {
                                entry.arguments.push_str(a);
                                yield Ok(sse_event(
                                    "response.function_call_arguments.delta",
                                    json!({
                                        "type": "response.function_call_arguments.delta",
                                        "item_id": entry.item_id,
                                        "output_index": entry.output_index,
                                        "delta": a
                                    }),
                                ));
                            }
                        }
                    }
                }
            }
        }

        // Flush any remaining open items cleanly
        if let Some((r_idx, r_id, r_text)) = reasoning_state.take() {
            let (evs, item) = close_reasoning_events(r_idx, &r_id, &r_text);
            for ev in evs {
                yield Ok(ev);
            }
            completed_output.push(item);
        }
        if let Some((m_idx, m_id, m_text)) = message_state.take() {
            let (evs, item) = close_message_events(m_idx, &m_id, &m_text);
            for ev in evs {
                yield Ok(ev);
            }
            completed_output.push(item);
        }
        for (_, tc) in open_tools {
            let (evs, item) = close_function_call_events(
                tc.output_index,
                &tc.item_id,
                &tc.call_id,
                &tc.name,
                &tc.arguments,
            );
            for ev in evs {
                yield Ok(ev);
            }
            completed_output.push(item);
        }

        let usage = json!({
            "input_tokens": input_tokens,
            "input_tokens_details": { "cached_tokens": cached_tokens },
            "output_tokens": output_tokens,
            "output_tokens_details": { "reasoning_tokens": reasoning_tokens },
            "total_tokens": input_tokens + output_tokens
        });
        let final_resp = build_responses_shell(
            &resp_id,
            created_at,
            &client_model,
            "completed",
            completed_output,
            Some(usage),
        );
        yield Ok(sse_event(
            "response.completed",
            json!({ "type": "response.completed", "response": final_resp }),
        ));
    };
    Box::pin(stream)
}

/// Translates an upstream Anthropic Messages SSE stream into an OpenAI Responses API SSE stream
/// (used when Codex CLI/Desktop routes to Claude / Anthropic plans).
pub fn anthropic_sse_to_responses_sse<S>(upstream: S, client_model: String) -> ByteStream
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let mut upstream = Box::pin(upstream);
    let resp_id = format!("resp_{}", Uuid::new_v4().simple());
    let created_at = chrono::Utc::now().timestamp();

    let stream = async_stream::stream! {
        let initial = build_responses_shell(&resp_id, created_at, &client_model, "in_progress", vec![], None);
        yield Ok(sse_event("response.created", json!({ "type": "response.created", "response": initial })));
        yield Ok(sse_event("response.in_progress", json!({ "type": "response.in_progress", "response": initial })));

        let mut buf = String::new();
        let mut next_output_index: u32 = 0;
        let mut completed_output: Vec<Value> = Vec::new();

        enum ActiveBlock {
            Reasoning { out_idx: u32, item_id: String, text: String },
            Message { out_idx: u32, item_id: String, text: String },
            ToolCall { out_idx: u32, item_id: String, call_id: String, name: String, arguments: String },
        }
        let mut active: Option<ActiveBlock> = None;

        let mut input_tokens: i64 = 0;
        let mut output_tokens: i64 = 0;
        let mut cache_read_tokens: i64 = 0;
        let mut cache_write_tokens: i64 = 0;

        while let Some(chunk) = upstream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    yield Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
                    return;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                let Ok(val) = serde_json::from_str::<Value>(data) else { continue };

                match val.get("type").and_then(Value::as_str) {
                    Some("message_start") => {
                        if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                            let parsed = extract_anthropic_usage(Some(u));
                            if parsed.input_tokens > 0 { input_tokens = parsed.input_tokens; }
                            if parsed.output_tokens > 0 { output_tokens = parsed.output_tokens; }
                            if parsed.cache_read_tokens > 0 { cache_read_tokens = parsed.cache_read_tokens; }
                            if parsed.cache_write_tokens > 0 { cache_write_tokens = parsed.cache_write_tokens; }
                        }
                    }
                    Some("content_block_start") => {
                        if let Some(cb) = val.get("content_block") {
                            match cb.get("type").and_then(Value::as_str) {
                                Some("thinking") => {
                                    let out_idx = next_output_index;
                                    next_output_index += 1;
                                    let item_id = format!("rs_{}", Uuid::new_v4().simple());
                                    yield Ok(sse_event(
                                        "response.output_item.added",
                                        json!({
                                            "type": "response.output_item.added",
                                            "output_index": out_idx,
                                            "item": { "id": item_id, "type": "reasoning", "status": "in_progress", "summary": [] }
                                        }),
                                    ));
                                    yield Ok(sse_event(
                                        "response.reasoning_summary_part.added",
                                        json!({
                                            "type": "response.reasoning_summary_part.added",
                                            "item_id": item_id,
                                            "output_index": out_idx,
                                            "summary_index": 0,
                                            "part": { "type": "summary_text", "text": "" }
                                        }),
                                    ));
                                    active = Some(ActiveBlock::Reasoning { out_idx, item_id, text: String::new() });
                                }
                                Some("text") => {
                                    let out_idx = next_output_index;
                                    next_output_index += 1;
                                    let item_id = format!("msg_{}", Uuid::new_v4().simple());
                                    yield Ok(sse_event(
                                        "response.output_item.added",
                                        json!({
                                            "type": "response.output_item.added",
                                            "output_index": out_idx,
                                            "item": { "id": item_id, "type": "message", "status": "in_progress", "role": "assistant", "content": [] }
                                        }),
                                    ));
                                    yield Ok(sse_event(
                                        "response.content_part.added",
                                        json!({
                                            "type": "response.content_part.added",
                                            "item_id": item_id,
                                            "output_index": out_idx,
                                            "content_index": 0,
                                            "part": { "type": "output_text", "text": "", "annotations": [] }
                                        }),
                                    ));
                                    active = Some(ActiveBlock::Message { out_idx, item_id, text: String::new() });
                                }
                                Some("tool_use") => {
                                    let out_idx = next_output_index;
                                    next_output_index += 1;
                                    let item_id = format!("fc_{}", Uuid::new_v4().simple());
                                    let call_id = cb.get("id").and_then(Value::as_str).unwrap_or("call_0").to_string();
                                    let name = cb.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                                    yield Ok(sse_event(
                                        "response.output_item.added",
                                        json!({
                                            "type": "response.output_item.added",
                                            "output_index": out_idx,
                                            "item": {
                                                "id": item_id,
                                                "type": "function_call",
                                                "status": "in_progress",
                                                "call_id": call_id,
                                                "name": name,
                                                "arguments": ""
                                            }
                                        }),
                                    ));
                                    active = Some(ActiveBlock::ToolCall {
                                        out_idx,
                                        item_id,
                                        call_id,
                                        name,
                                        arguments: String::new(),
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("content_block_delta") => {
                        if let Some(delta) = val.get("delta") {
                            match (delta.get("type").and_then(Value::as_str), &mut active) {
                                (Some("thinking_delta"), Some(ActiveBlock::Reasoning { out_idx, item_id, text })) => {
                                    let t = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                                    if !t.is_empty() {
                                        text.push_str(t);
                                        yield Ok(sse_event(
                                            "response.reasoning_summary_text.delta",
                                            json!({
                                                "type": "response.reasoning_summary_text.delta",
                                                "item_id": item_id,
                                                "output_index": *out_idx,
                                                "summary_index": 0,
                                                "delta": t
                                            }),
                                        ));
                                    }
                                }
                                (Some("text_delta"), Some(ActiveBlock::Message { out_idx, item_id, text })) => {
                                    let t = delta.get("text").and_then(Value::as_str).unwrap_or("");
                                    if !t.is_empty() {
                                        text.push_str(t);
                                        yield Ok(sse_event(
                                            "response.output_text.delta",
                                            json!({
                                                "type": "response.output_text.delta",
                                                "item_id": item_id,
                                                "output_index": *out_idx,
                                                "content_index": 0,
                                                "delta": t
                                            }),
                                        ));
                                    }
                                }
                                (Some("input_json_delta"), Some(ActiveBlock::ToolCall { out_idx, item_id, arguments, .. })) => {
                                    let p = delta.get("partial_json").and_then(Value::as_str).unwrap_or("");
                                    if !p.is_empty() {
                                        arguments.push_str(p);
                                        yield Ok(sse_event(
                                            "response.function_call_arguments.delta",
                                            json!({
                                                "type": "response.function_call_arguments.delta",
                                                "item_id": item_id,
                                                "output_index": *out_idx,
                                                "delta": p
                                            }),
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("content_block_stop") => {
                        if let Some(blk) = active.take() {
                            match blk {
                                ActiveBlock::Reasoning { out_idx, item_id, text } => {
                                    let (evs, item) = close_reasoning_events(out_idx, &item_id, &text);
                                    for ev in evs { yield Ok(ev); }
                                    completed_output.push(item);
                                }
                                ActiveBlock::Message { out_idx, item_id, text } => {
                                    let (evs, item) = close_message_events(out_idx, &item_id, &text);
                                    for ev in evs { yield Ok(ev); }
                                    completed_output.push(item);
                                }
                                ActiveBlock::ToolCall { out_idx, item_id, call_id, name, arguments } => {
                                    let (evs, item) = close_function_call_events(out_idx, &item_id, &call_id, &name, &arguments);
                                    for ev in evs { yield Ok(ev); }
                                    completed_output.push(item);
                                }
                            }
                        }
                    }
                    Some("message_delta") => {
                        if let Some(u) = val.get("usage") {
                            let parsed = extract_anthropic_usage(Some(u));
                            if parsed.input_tokens > 0 { input_tokens = parsed.input_tokens; }
                            if parsed.output_tokens > 0 { output_tokens = parsed.output_tokens; }
                            if parsed.cache_read_tokens > 0 { cache_read_tokens = parsed.cache_read_tokens; }
                            if parsed.cache_write_tokens > 0 { cache_write_tokens = parsed.cache_write_tokens; }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Flush any unclosed block
        if let Some(blk) = active.take() {
            match blk {
                ActiveBlock::Reasoning { out_idx, item_id, text } => {
                    let (evs, item) = close_reasoning_events(out_idx, &item_id, &text);
                    for ev in evs { yield Ok(ev); }
                    completed_output.push(item);
                }
                ActiveBlock::Message { out_idx, item_id, text } => {
                    let (evs, item) = close_message_events(out_idx, &item_id, &text);
                    for ev in evs { yield Ok(ev); }
                    completed_output.push(item);
                }
                ActiveBlock::ToolCall { out_idx, item_id, call_id, name, arguments } => {
                    let (evs, item) = close_function_call_events(out_idx, &item_id, &call_id, &name, &arguments);
                    for ev in evs { yield Ok(ev); }
                    completed_output.push(item);
                }
            }
        }

        let total_input = input_tokens + cache_read_tokens + cache_write_tokens;
        let usage = json!({
            "input_tokens": total_input,
            "input_tokens_details": { "cached_tokens": cache_read_tokens },
            "output_tokens": output_tokens,
            "output_tokens_details": { "reasoning_tokens": 0 },
            "total_tokens": total_input + output_tokens
        });
        let final_resp = build_responses_shell(
            &resp_id,
            created_at,
            &client_model,
            "completed",
            completed_output,
            Some(usage),
        );
        yield Ok(sse_event(
            "response.completed",
            json!({ "type": "response.completed", "response": final_resp }),
        ));
    };
    Box::pin(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_codex_responses_request_with_tools_reasoning_and_tool_outputs() {
        let req = json!({
            "model": "rhythm/auto",
            "instructions": "You are Codex.",
            "stream": true,
            "max_output_tokens": 32768,
            "reasoning": { "effort": "high", "summary": "auto" },
            "tools": [
                {
                    "type": "function",
                    "name": "shell_command",
                    "description": "Run a shell command",
                    "parameters": { "type": "object", "properties": { "cmd": { "type": "string" } } }
                },
                { "type": "web_search" }
            ],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "<environment_context><cwd>/tmp</cwd></environment_context>\nFix the bug" }]
                },
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "shell_command",
                    "arguments": "{\"cmd\":\"ls\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": "main.rs\nlib.rs"
                }
            ]
        });

        let ir = decode_responses_request(&req).unwrap();
        assert_eq!(ir.model, "rhythm/auto");
        assert_eq!(ir.system, vec!["You are Codex."]);
        assert_eq!(ir.tools.len(), 1);
        assert_eq!(ir.tools[0].name, "shell_command");
        assert_eq!(ir.thinking_enabled, Some(true));
        assert_eq!(ir.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(ir.max_tokens, Some(32768));
        assert!(ir.is_tool_result_turn());
        assert_eq!(ir.latest_user_query(), "Fix the bug");
    }

    #[tokio::test]
    async fn openai_sse_to_responses_sse_emits_reasoning_text_tool_calls_and_completed_usage() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Checking files.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Running ls.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"type\":\"function\",\"function\":{\"name\":\"shell_command\",\"arguments\":\"{\\\"cmd\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"ls\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":45,\"prompt_tokens_details\":{\"cached_tokens\":120},\"completion_tokens_details\":{\"reasoning_tokens\":12}}}\n\n",
            "data: [DONE]\n\n"
        );
        let upstream = futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(sse))]);
        let mut out = openai_sse_to_responses_sse(upstream, "rhythm/auto".into());
        let mut combined = String::new();
        while let Some(c) = out.next().await {
            combined.push_str(&String::from_utf8_lossy(&c.unwrap()));
        }

        assert!(combined.contains("event: response.created\n"));
        assert!(combined.contains("event: response.reasoning_summary_text.delta\n"));
        assert!(combined.contains("event: response.output_text.delta\n"));
        assert!(combined.contains("event: response.function_call_arguments.delta\n"));
        assert!(combined.contains("event: response.completed\n"));

        let completed_line = combined
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .find(|v| v["type"] == "response.completed")
            .expect("missing response.completed");
        assert_eq!(completed_line["response"]["usage"]["input_tokens"], 300);
        assert_eq!(completed_line["response"]["usage"]["output_tokens"], 45);
        assert_eq!(
            completed_line["response"]["usage"]["input_tokens_details"]["cached_tokens"],
            120
        );
        let outputs = completed_line["response"]["output"].as_array().unwrap();
        assert_eq!(outputs.len(), 3);
        assert_eq!(outputs[0]["type"], "reasoning");
        assert_eq!(outputs[1]["type"], "message");
        assert_eq!(outputs[2]["type"], "function_call");
        assert_eq!(outputs[2]["call_id"], "call_abc");
        assert_eq!(outputs[2]["arguments"], "{\"cmd\":\"ls\"}");
    }
}
