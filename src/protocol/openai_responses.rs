// protocol/openai_responses.rs - OpenAI Responses API (/v1/responses) ↔ Anthropic Messages 协议转换
use serde::Deserialize;
use serde_json::{json, Value};

use crate::protocol::anthropic::{normalize_input_schema, normalize_tool_call_id};
use crate::protocol::openai_chat::{
    convert_request, OaiFunctionDef, OaiFunctionRef, OaiMessage, OaiRequest, OaiTool, OaiToolCall,
};

static RESPONSE_HISTORY_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::VecDeque<(String, Vec<OaiMessage>)>>,
> = std::sync::OnceLock::new();

fn response_cache(
) -> &'static std::sync::Mutex<std::collections::VecDeque<(String, Vec<OaiMessage>)>> {
    RESPONSE_HISTORY_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(64)))
}

pub fn store_response_history(resp_id: &str, base_messages: &[OaiMessage], output_items: &[Value]) {
    if resp_id.is_empty() {
        return;
    }
    let mut history = base_messages.to_vec();
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    for item in output_items {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if let Some(arr) = item.get("content").and_then(Value::as_array) {
                    for part in arr {
                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                text_parts.push(t.to_string());
                            }
                        }
                    }
                }
            }
            Some("function_call") => {
                let call_id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("call_1")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                tool_calls.push(OaiToolCall {
                    id: normalize_tool_call_id(&call_id),
                    function: OaiFunctionRef { name, arguments },
                });
            }
            _ => {}
        }
    }
    if !text_parts.is_empty() || !tool_calls.is_empty() {
        history.push(OaiMessage {
            role: "assistant".to_string(),
            content: if text_parts.is_empty() {
                None
            } else {
                Some(Value::String(text_parts.join("")))
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
        });
    }
    if let Ok(mut q) = response_cache().lock() {
        q.retain(|(id, _)| id != resp_id);
        q.push_front((resp_id.to_string(), history));
        while q.len() > 64 {
            q.pop_back();
        }
    }
}

pub fn load_response_history(resp_id: &str) -> Option<Vec<OaiMessage>> {
    response_cache().lock().ok().and_then(|q| {
        q.iter()
            .find(|(id, _)| id == resp_id)
            .map(|(_, h)| h.clone())
    })
}

#[derive(Debug, Deserialize)]
pub struct ResponsesRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub input: Value,
    pub instructions: Option<String>,
    pub previous_response_id: Option<String>,
    #[serde(default)]
    pub stream: bool,
    pub max_output_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    #[serde(default)]
    pub tools: Vec<Value>,
    pub tool_choice: Option<Value>,
    pub reasoning: Option<Value>,
}

#[cfg(test)]
pub fn convert_responses_request(req: &ResponsesRequest) -> Result<Value, String> {
    convert_responses_request_with_history(req).map(|(body, _)| body)
}

/// 转换 Responses 请求并返回完整 OaiMessage 历史（供 previous_response_id 缓存）
pub fn convert_responses_request_with_history(
    req: &ResponsesRequest,
) -> Result<(Value, Vec<OaiMessage>), String> {
    let mut messages: Vec<OaiMessage> = Vec::new();
    if let Some(inst) = &req.instructions {
        if !inst.trim().is_empty() {
            messages.push(OaiMessage {
                role: "system".to_string(),
                content: Some(Value::String(inst.clone())),
                tool_calls: None,
                tool_call_id: None,
            });
        }
    }

    let mut input_messages: Vec<OaiMessage> = Vec::new();
    let items_storage: Vec<Value>;
    let items_slice: Option<&[Value]> = match &req.input {
        Value::String(s) => {
            input_messages.push(OaiMessage {
                role: "user".to_string(),
                content: Some(Value::String(s.clone())),
                tool_calls: None,
                tool_call_id: None,
            });
            None
        }
        Value::Array(items) => Some(items.as_slice()),
        Value::Object(_) => {
            items_storage = vec![req.input.clone()];
            Some(items_storage.as_slice())
        }
        _ => None,
    };

    if let Some(items) = items_slice {
        for item in items {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("message");
            match kind {
                "reasoning" | "item_reference" => continue,
                "function_call" | "custom_tool_call" => {
                    let raw_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_1");
                    let call_id = normalize_tool_call_id(raw_id);
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let arguments = match item.get("arguments").or_else(|| item.get("input")) {
                        Some(Value::String(s)) => {
                            if kind == "custom_tool_call"
                                && serde_json::from_str::<Value>(s).is_err()
                            {
                                json!({ "input": s }).to_string()
                            } else {
                                s.clone()
                            }
                        }
                        Some(Value::Null) | None => "{}".to_string(),
                        Some(other) => other.to_string(),
                    };
                    let tc = OaiToolCall {
                        id: call_id,
                        function: OaiFunctionRef { name, arguments },
                    };
                    if let Some(last) = input_messages.last_mut() {
                        if last.role == "assistant" {
                            last.tool_calls.get_or_insert_with(Vec::new).push(tc);
                            continue;
                        }
                    }
                    input_messages.push(OaiMessage {
                        role: "assistant".to_string(),
                        content: None,
                        tool_calls: Some(vec![tc]),
                        tool_call_id: None,
                    });
                }
                "function_call_output" | "custom_tool_call_output" | "tool_result" => {
                    let raw_id = item
                        .get("call_id")
                        .or_else(|| item.get("tool_use_id"))
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let call_id = normalize_tool_call_id(raw_id);
                    let output = match item.get("output").or_else(|| item.get("content")) {
                        Some(Value::String(s)) => Value::String(s.clone()),
                        Some(Value::Array(arr)) => {
                            let has_image = arr.iter().any(|b| {
                                matches!(
                                    b.get("type").and_then(Value::as_str),
                                    Some("input_image" | "image_url" | "image")
                                )
                            });
                            if has_image {
                                normalize_responses_content(Some(&Value::Array(arr.clone())))
                            } else {
                                let mut parts = Vec::new();
                                for b in arr {
                                    if let Some(s) = b.as_str() {
                                        parts.push(s.to_string());
                                    } else if let Some(t) = b
                                        .get("text")
                                        .or_else(|| b.get("output"))
                                        .and_then(Value::as_str)
                                    {
                                        parts.push(t.to_string());
                                    }
                                }
                                if parts.is_empty() {
                                    Value::String(Value::Array(arr.clone()).to_string())
                                } else {
                                    Value::String(parts.join("\n"))
                                }
                            }
                        }
                        Some(v) => Value::String(v.to_string()),
                        None => Value::String(String::new()),
                    };
                    input_messages.push(OaiMessage {
                        role: "tool".to_string(),
                        content: Some(output),
                        tool_calls: None,
                        tool_call_id: Some(call_id),
                    });
                }
                _ => {
                    let role_opt = item.get("role").and_then(Value::as_str);
                    if kind != "message" && role_opt.is_none() {
                        continue;
                    }
                    let role = role_opt.unwrap_or("user");
                    let role = if role == "developer" { "system" } else { role };
                    let content = normalize_responses_content(item.get("content"));
                    let tool_calls = item
                        .get("tool_calls")
                        .and_then(|v| serde_json::from_value::<Vec<OaiToolCall>>(v.clone()).ok());
                    input_messages.push(OaiMessage {
                        role: role.to_string(),
                        content: Some(content),
                        tool_calls,
                        tool_call_id: item
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .map(normalize_tool_call_id),
                    });
                }
            }
        }
    }

    if let Some(prev_id) = req.previous_response_id.as_deref() {
        let starts_with_tool = input_messages
            .first()
            .map(|m| m.role == "tool")
            .unwrap_or(false);
        if let Some(prev_hist) = load_response_history(prev_id) {
            let is_incremental =
                starts_with_tool || !input_messages.iter().any(|m| m.role == "assistant");
            if is_incremental {
                for m in prev_hist {
                    if m.role == "system" && !messages.is_empty() {
                        continue;
                    }
                    messages.push(m);
                }
            }
        } else if starts_with_tool {
            return Err(
                "previous_response_id 未命中缓存（网关可能已重启或超出 64 轮历史），请传入完整上下文重新发起"
                    .to_string(),
            );
        }
    }
    messages.extend(input_messages);

    let tools: Vec<OaiTool> = req
        .tools
        .iter()
        .filter_map(|t| {
            let src = t.get("function").unwrap_or(t);
            let name = src
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                return None;
            }
            let kind = t.get("type").and_then(Value::as_str).unwrap_or("function");
            let parameters =
                if let Some(p) = src.get("parameters").or_else(|| src.get("input_schema")) {
                    normalize_input_schema(p)
                } else if kind == "custom" {
                    json!({
                        "type": "object",
                        "properties": {
                            "input": { "type": "string", "description": "Freeform input text" }
                        },
                        "required": ["input"]
                    })
                } else {
                    json!({"type":"object","properties":{}})
                };
            Some(OaiTool {
                function: Some(OaiFunctionDef {
                    name,
                    description: src
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    parameters,
                }),
            })
        })
        .collect();

    let reasoning_effort = req
        .reasoning
        .as_ref()
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
        .map(String::from);

    let history_for_cache = messages.clone();
    let oai = OaiRequest {
        model: req.model.clone(),
        messages,
        max_tokens: req.max_output_tokens,
        max_completion_tokens: None,
        temperature: req.temperature,
        top_p: req.top_p,
        stream: req.stream,
        stop: None,
        tools: if tools.is_empty() { None } else { Some(tools) },
        tool_choice: req.tool_choice.clone(),
        reasoning_effort,
    };
    let body = convert_request(&oai)?;
    Ok((body, history_for_cache))
}

fn normalize_responses_content(content: Option<&Value>) -> Value {
    let Some(c) = content else {
        return Value::String(String::new());
    };
    match c {
        Value::String(s) => Value::String(s.clone()),
        Value::Array(arr) => {
            let mapped: Vec<Value> = arr
                .iter()
                .filter_map(|b| {
                    if let Some(s) = b.as_str() {
                        return Some(json!({ "type": "text", "text": s }));
                    }
                    let t = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match t {
                        "input_text" | "output_text" | "text" => Some(json!({
                            "type": "text",
                            "text": b.get("text").and_then(Value::as_str).unwrap_or("")
                        })),
                        "refusal" => Some(json!({
                            "type": "text",
                            "text": b.get("refusal").or_else(|| b.get("text")).and_then(Value::as_str).unwrap_or("")
                        })),
                        "input_image" | "image_url" => {
                            let url = b
                                .get("image_url")
                                .and_then(|u| u.as_str().or_else(|| u.get("url").and_then(Value::as_str)))
                                .or_else(|| b.get("url").and_then(Value::as_str))
                                .unwrap_or("");
                            Some(json!({
                                "type": "image_url",
                                "image_url": { "url": url }
                            }))
                        }
                        _ => None,
                    }
                })
                .collect();
            Value::Array(mapped)
        }
        _ => Value::String(String::new()),
    }
}

/// 将 Anthropic 非流式响应转换为 OpenAI Responses API 响应（同时写入历史缓存）
pub fn convert_responses_output_with_history(
    up: &Value,
    model: &str,
    req_history: &[OaiMessage],
) -> Value {
    let resp_id = format!(
        "resp_{}",
        up.get("id").and_then(Value::as_str).unwrap_or("unknown")
    );
    let mut output: Vec<Value> = Vec::new();
    let mut text_parts: Vec<String> = Vec::new();

    for block in up
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text_parts.push(t.to_string());
                }
            }
            Some("tool_use") => {
                let raw_id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("call_unknown");
                let call_id = normalize_tool_call_id(raw_id);
                output.push(json!({
                    "type": "function_call",
                    "id": format!("fc_{call_id}"),
                    "call_id": call_id,
                    "name": block.get("name").cloned().unwrap_or(json!("")),
                    "arguments": block.get("input").map(Value::to_string).unwrap_or_else(|| "{}".to_string()),
                    "status": "completed"
                }));
            }
            _ => {}
        }
    }

    if !text_parts.is_empty() || output.is_empty() {
        output.insert(
            0,
            json!({
                "type": "message",
                "id": format!("msg_{}", up.get("id").and_then(Value::as_str).unwrap_or("unknown")),
                "role": "assistant",
                "status": "completed",
                "content": [{
                    "type": "output_text",
                    "text": text_parts.join(""),
                    "annotations": []
                }]
            }),
        );
    }

    if !req_history.is_empty() {
        store_response_history(&resp_id, req_history, &output);
    }

    let usage = up.get("usage").cloned().unwrap_or(json!({}));
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output_tok = usage
        .get("output_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reasoning_tok = usage
        .get("output_tokens_details")
        .and_then(|d| {
            d.get("thinking_tokens")
                .or_else(|| d.get("reasoning_tokens"))
        })
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let stop_reason = up.get("stop_reason").and_then(Value::as_str);
    let (status, incomplete_details) = match stop_reason {
        Some("max_tokens") => ("incomplete", json!({ "reason": "max_output_tokens" })),
        Some("refusal") => ("incomplete", json!({ "reason": "content_filter" })),
        _ => ("completed", Value::Null),
    };

    json!({
        "id": resp_id,
        "object": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "status": status,
        "incomplete_details": incomplete_details,
        "model": model,
        "output": output,
        "parallel_tool_calls": true,
        "usage": {
            "input_tokens": input,
            "output_tokens": output_tok,
            "total_tokens": input + output_tok,
            "input_tokens_details": { "cached_tokens": cached },
            "output_tokens_details": { "reasoning_tokens": reasoning_tok }
        }
    })
}

enum RespBlock {
    Text {
        output_index: usize,
        item_id: String,
        text: String,
    },
    ToolUse {
        output_index: usize,
        item_id: String,
        call_id: String,
        name: String,
        args: String,
        initial_args: Option<String>,
    },
    Other,
}

pub struct ResponsesSseTranslator {
    resp_id: String,
    created_at: i64,
    model: String,
    req_history: Vec<OaiMessage>,
    blocks: std::collections::HashMap<usize, RespBlock>,
    completed_items: Vec<Value>,
    next_out_idx: usize,
    seq: u64,
    in_tok: i64,
    cached_tok: i64,
    out_tok: i64,
    reasoning_tok: i64,
    stop_reason: Option<String>,
    started: bool,
    completed: bool,
}

impl ResponsesSseTranslator {
    #[cfg(test)]
    pub fn new(model: String) -> Self {
        Self::new_with_history(model, Vec::new())
    }

    pub fn new_with_history(model: String, req_history: Vec<OaiMessage>) -> Self {
        Self {
            resp_id: format!("resp_{}", uuid::Uuid::new_v4().simple()),
            created_at: chrono::Utc::now().timestamp(),
            model,
            req_history,
            blocks: std::collections::HashMap::new(),
            completed_items: Vec::new(),
            next_out_idx: 0,
            seq: 0,
            in_tok: 0,
            cached_tok: 0,
            out_tok: 0,
            reasoning_tok: 0,
            stop_reason: None,
            started: false,
            completed: false,
        }
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq += 1;
        s
    }

    pub fn usage(&self) -> (i64, i64) {
        (self.in_tok, self.out_tok)
    }

    pub fn is_completed(&self) -> bool {
        self.completed
    }

    pub fn fail_frame(&self, msg: &str) -> String {
        format!(
            "event: response.failed\ndata: {}",
            json!({
                "type": "response.failed",
                "sequence_number": self.seq,
                "response": {
                    "id": self.resp_id,
                    "object": "response",
                    "created_at": self.created_at,
                    "status": "failed",
                    "model": self.model,
                    "output": self.completed_items,
                    "error": { "message": msg, "code": "upstream_error" }
                }
            })
        )
    }

    pub fn on_event(&mut self, event: &str, data_str: &str) -> Vec<String> {
        let Ok(data) = serde_json::from_str::<Value>(data_str) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            let seq0 = self.next_seq();
            out.push(format!(
                "event: response.created\ndata: {}",
                json!({
                    "type": "response.created",
                    "sequence_number": seq0,
                    "response": {
                        "id": self.resp_id,
                        "object": "response",
                        "created_at": self.created_at,
                        "status": "in_progress",
                        "model": self.model,
                        "output": [],
                        "parallel_tool_calls": true
                    }
                })
            ));
            let seq1 = self.next_seq();
            out.push(format!(
                "event: response.in_progress\ndata: {}",
                json!({
                    "type": "response.in_progress",
                    "sequence_number": seq1,
                    "response": {
                        "id": self.resp_id,
                        "object": "response",
                        "created_at": self.created_at,
                        "status": "in_progress",
                        "model": self.model,
                        "output": [],
                        "parallel_tool_calls": true
                    }
                })
            ));
        }
        match event {
            "message_start" => {
                if let Some(u) = data.get("message").and_then(|m| m.get("usage")) {
                    self.in_tok = u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    if let Some(c) = u.get("cache_read_input_tokens").and_then(Value::as_i64) {
                        self.cached_tok = c;
                    }
                }
            }
            "content_block_start" => {
                let idx = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let cb = data.get("content_block").cloned().unwrap_or(json!({}));
                match cb.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let output_index = self.next_out_idx;
                        self.next_out_idx += 1;
                        let item_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
                        let seq_item = self.next_seq();
                        out.push(format!(
                            "event: response.output_item.added\ndata: {}",
                            json!({
                                "type": "response.output_item.added",
                                "sequence_number": seq_item,
                                "output_index": output_index,
                                "item": {
                                    "id": item_id,
                                    "type": "message",
                                    "status": "in_progress",
                                    "role": "assistant",
                                    "content": []
                                }
                            })
                        ));
                        let seq_part = self.next_seq();
                        out.push(format!(
                            "event: response.content_part.added\ndata: {}",
                            json!({
                                "type": "response.content_part.added",
                                "sequence_number": seq_part,
                                "item_id": item_id,
                                "output_index": output_index,
                                "content_index": 0,
                                "part": {
                                    "type": "output_text",
                                    "text": "",
                                    "annotations": []
                                }
                            })
                        ));
                        self.blocks.insert(
                            idx,
                            RespBlock::Text {
                                output_index,
                                item_id,
                                text: String::new(),
                            },
                        );
                    }
                    Some("tool_use") => {
                        let output_index = self.next_out_idx;
                        self.next_out_idx += 1;
                        let raw_id = cb.get("id").and_then(Value::as_str).unwrap_or("");
                        let call_id = normalize_tool_call_id(raw_id);
                        let item_id = format!("fc_{call_id}");
                        let name = cb
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let seq_item = self.next_seq();
                        out.push(format!(
                            "event: response.output_item.added\ndata: {}",
                            json!({
                                "type": "response.output_item.added",
                                "sequence_number": seq_item,
                                "output_index": output_index,
                                "item": {
                                    "id": item_id,
                                    "type": "function_call",
                                    "status": "in_progress",
                                    "call_id": call_id,
                                    "name": name,
                                    "arguments": ""
                                }
                            })
                        ));
                        let initial_args = cb
                            .get("input")
                            .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                            .map(|v| v.to_string());
                        self.blocks.insert(
                            idx,
                            RespBlock::ToolUse {
                                output_index,
                                item_id,
                                call_id,
                                name,
                                args: String::new(),
                                initial_args,
                            },
                        );
                    }
                    _ => {
                        self.blocks.insert(idx, RespBlock::Other);
                    }
                }
            }
            "content_block_delta" => {
                let idx = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let delta = data.get("delta").cloned().unwrap_or(json!({}));
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                if let Some(RespBlock::Text {
                                    output_index,
                                    item_id,
                                    text,
                                }) = self.blocks.get_mut(&idx)
                                {
                                    text.push_str(t);
                                    let out_idx = *output_index;
                                    let id_cl = item_id.clone();
                                    let seq = self.next_seq();
                                    out.push(format!(
                                        "event: response.output_text.delta\ndata: {}",
                                        json!({
                                            "type": "response.output_text.delta",
                                            "sequence_number": seq,
                                            "item_id": id_cl,
                                            "output_index": out_idx,
                                            "content_index": 0,
                                            "delta": t
                                        })
                                    ));
                                }
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(p) = delta.get("partial_json").and_then(Value::as_str) {
                            if !p.is_empty() {
                                if let Some(RespBlock::ToolUse {
                                    output_index,
                                    item_id,
                                    call_id,
                                    args,
                                    ..
                                }) = self.blocks.get_mut(&idx)
                                {
                                    args.push_str(p);
                                    let out_idx = *output_index;
                                    let id_cl = item_id.clone();
                                    let call_cl = call_id.clone();
                                    let seq = self.next_seq();
                                    out.push(format!(
                                        "event: response.function_call_arguments.delta\ndata: {}",
                                        json!({
                                            "type": "response.function_call_arguments.delta",
                                            "sequence_number": seq,
                                            "item_id": id_cl,
                                            "call_id": call_cl,
                                            "output_index": out_idx,
                                            "delta": p
                                        })
                                    ));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(block) = self.blocks.remove(&idx) {
                    match block {
                        RespBlock::Text {
                            output_index,
                            item_id,
                            text,
                        } => {
                            let seq1 = self.next_seq();
                            out.push(format!(
                                "event: response.output_text.done\ndata: {}",
                                json!({
                                    "type": "response.output_text.done",
                                    "sequence_number": seq1,
                                    "item_id": item_id,
                                    "output_index": output_index,
                                    "content_index": 0,
                                    "text": text
                                })
                            ));
                            let part = json!({
                                "type": "output_text",
                                "text": text,
                                "annotations": []
                            });
                            let seq2 = self.next_seq();
                            out.push(format!(
                                "event: response.content_part.done\ndata: {}",
                                json!({
                                    "type": "response.content_part.done",
                                    "sequence_number": seq2,
                                    "item_id": item_id,
                                    "output_index": output_index,
                                    "content_index": 0,
                                    "part": part
                                })
                            ));
                            let item = json!({
                                "id": item_id,
                                "type": "message",
                                "status": "completed",
                                "role": "assistant",
                                "content": [part]
                            });
                            let seq3 = self.next_seq();
                            out.push(format!(
                                "event: response.output_item.done\ndata: {}",
                                json!({
                                    "type": "response.output_item.done",
                                    "sequence_number": seq3,
                                    "output_index": output_index,
                                    "item": item
                                })
                            ));
                            self.completed_items.push(item);
                        }
                        RespBlock::ToolUse {
                            output_index,
                            item_id,
                            call_id,
                            name,
                            args,
                            initial_args,
                        } => {
                            let final_args = if !args.is_empty() {
                                args
                            } else {
                                initial_args.unwrap_or_else(|| "{}".to_string())
                            };
                            let seq1 = self.next_seq();
                            out.push(format!(
                                "event: response.function_call_arguments.done\ndata: {}",
                                json!({
                                    "type": "response.function_call_arguments.done",
                                    "sequence_number": seq1,
                                    "item_id": item_id,
                                    "call_id": call_id,
                                    "output_index": output_index,
                                    "arguments": final_args
                                })
                            ));
                            let item = json!({
                                "id": item_id,
                                "type": "function_call",
                                "status": "completed",
                                "call_id": call_id,
                                "name": name,
                                "arguments": final_args
                            });
                            let seq2 = self.next_seq();
                            out.push(format!(
                                "event: response.output_item.done\ndata: {}",
                                json!({
                                    "type": "response.output_item.done",
                                    "sequence_number": seq2,
                                    "output_index": output_index,
                                    "item": item
                                })
                            ));
                            self.completed_items.push(item);
                        }
                        RespBlock::Other => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(sr) = data
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    if !sr.is_empty() && sr != "null" {
                        self.stop_reason = Some(sr.to_string());
                    }
                }
                if let Some(u) = data.get("usage") {
                    if let Some(i) = u.get("input_tokens").and_then(Value::as_i64) {
                        self.in_tok = i;
                    }
                    if let Some(c) = u.get("cache_read_input_tokens").and_then(Value::as_i64) {
                        self.cached_tok = c;
                    }
                    self.out_tok = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                    if let Some(r) = u
                        .get("output_tokens_details")
                        .and_then(|d| {
                            d.get("thinking_tokens")
                                .or_else(|| d.get("reasoning_tokens"))
                        })
                        .and_then(Value::as_i64)
                    {
                        self.reasoning_tok = r;
                    }
                }
            }
            "message_stop" => {
                self.completed = true;
                if !self.req_history.is_empty() || !self.completed_items.is_empty() {
                    store_response_history(&self.resp_id, &self.req_history, &self.completed_items);
                }
                let (event_name, status, incomplete_details) = match self.stop_reason.as_deref() {
                    Some("max_tokens") => (
                        "response.incomplete",
                        "incomplete",
                        json!({ "reason": "max_output_tokens" }),
                    ),
                    Some("refusal") => (
                        "response.incomplete",
                        "incomplete",
                        json!({ "reason": "content_filter" }),
                    ),
                    _ => ("response.completed", "completed", Value::Null),
                };
                let seq = self.next_seq();
                out.push(format!(
                    "event: {event_name}\ndata: {}",
                    json!({
                        "type": event_name,
                        "sequence_number": seq,
                        "response": {
                            "id": self.resp_id,
                            "object": "response",
                            "created_at": self.created_at,
                            "status": status,
                            "incomplete_details": incomplete_details,
                            "model": self.model,
                            "output": self.completed_items,
                            "parallel_tool_calls": true,
                            "usage": {
                                "input_tokens": self.in_tok,
                                "output_tokens": self.out_tok,
                                "total_tokens": self.in_tok + self.out_tok,
                                "input_tokens_details": { "cached_tokens": self.cached_tok },
                                "output_tokens_details": { "reasoning_tokens": self.reasoning_tok }
                            }
                        }
                    })
                ));
            }
            "error" => {
                self.completed = true;
                let msg = data
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("上游错误");
                out.push(self.fail_frame(msg));
                out.push(format!(
                    "event: error\ndata: {}",
                    json!({ "type": "error", "message": msg })
                ));
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{
        convert_responses_request, convert_responses_request_with_history, ResponsesRequest,
        ResponsesSseTranslator,
    };
    use serde_json::{json, Value};

    #[test]
    fn responses_sse_preserves_text_and_tool_use() {
        let mut t = ResponsesSseTranslator::new("MiniMax-M3.1-Flash".into());
        let events = [
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":12}}}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"先查一下。"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":0}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_123","name":"bash","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":\"date\"}"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":1}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ];
        let mut frames = Vec::new();
        for (ev, d) in events {
            frames.extend(t.on_event(ev, d));
        }
        assert!(t.is_completed());
        let arg_delta = frames
            .iter()
            .find(|f| f.starts_with("event: response.function_call_arguments.delta"))
            .expect("arg delta");
        let ad: Value = serde_json::from_str(arg_delta.split_once("data: ").unwrap().1).unwrap();
        assert_eq!(ad["call_id"], "toolu_123");
        assert!(ad["sequence_number"].is_u64());

        let completed = frames
            .iter()
            .find(|f| f.starts_with("event: response.completed"))
            .expect("response.completed");
        let json_str = completed.split_once("data: ").unwrap().1;
        let v: Value = serde_json::from_str(json_str).unwrap();
        let output = v["response"]["output"].as_array().unwrap();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0]["type"], "message");
        assert_eq!(output[1]["type"], "function_call");
        assert_eq!(output[1]["call_id"], "toolu_123");
        assert_eq!(output[1]["name"], "bash");
        assert_eq!(output[1]["arguments"], r#"{"cmd":"date"}"#);
    }

    #[test]
    fn responses_request_handles_tool_choice_reasoning_and_array_output() {
        let rr: ResponsesRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "input": [
                { "type": "reasoning", "id": "rs_1", "summary": [] },
                { "type": "message", "role": "user", "content": "查日期" },
                { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "好的" }] },
                { "type": "function_call", "call_id": "call_1", "name": "bash", "arguments": "{\"cmd\":\"date\"}" },
                { "type": "function_call_output", "call_id": "call_1", "output": [{ "type": "input_text", "text": "2026-11-23" }] }
            ],
            "tools": [{ "type": "function", "name": "bash", "parameters": { "type": "object" } }],
            "tool_choice": { "type": "function", "name": "bash" },
            "reasoning": { "effort": "medium" }
        }))
        .unwrap();
        let body = convert_responses_request(&rr).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["content"][0]["text"], "2026-11-23");
        assert_eq!(body["tool_choice"]["name"], "bash");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "medium");
    }

    #[test]
    fn responses_previous_response_id_stitches_multi_turn_history() {
        let rr1: ResponsesRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "instructions": "be concise",
            "input": "hello",
            "stream": true
        }))
        .unwrap();
        let (_, hist1) = convert_responses_request_with_history(&rr1).unwrap();
        let mut tr = ResponsesSseTranslator::new_with_history("MiniMax-M3.1-Flash".into(), hist1);
        let mut frames = Vec::new();
        for (ev, d) in [
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call_prev","name":"bash","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":\"pwd\"}"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":1}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ] {
            frames.extend(tr.on_event(ev, d));
        }
        let completed = frames
            .iter()
            .find(|f| f.starts_with("event: response.completed"))
            .unwrap();
        let v: Value = serde_json::from_str(completed.split_once("data: ").unwrap().1).unwrap();
        let resp_id = v["response"]["id"].as_str().unwrap().to_string();

        let rr2: ResponsesRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "previous_response_id": resp_id,
            "input": [{ "type": "function_call_output", "call_id": "call_prev", "output": "/workspace" }]
        }))
        .unwrap();
        let body2 = convert_responses_request(&rr2).unwrap();
        let msgs2 = body2["messages"].as_array().unwrap();
        assert_eq!(msgs2.len(), 3);
        assert_eq!(msgs2[0]["role"], "user");
        assert_eq!(msgs2[1]["role"], "assistant");
        assert_eq!(msgs2[1]["content"][0]["id"], "call_prev");
        assert_eq!(msgs2[2]["role"], "user");
        assert_eq!(msgs2[2]["content"][0]["tool_use_id"], "call_prev");
    }

    #[test]
    fn responses_sse_emits_incomplete_on_max_tokens_and_errors_on_missing_prev_id() {
        let mut t = ResponsesSseTranslator::new("MiniMax-M3.1-Flash".into());
        let mut frames = Vec::new();
        for (ev, d) in [
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":0}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":100}}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ] {
            frames.extend(t.on_event(ev, d));
        }
        let inc = frames
            .iter()
            .find(|f| f.starts_with("event: response.incomplete"))
            .expect("response.incomplete");
        let v: Value = serde_json::from_str(inc.split_once("data: ").unwrap().1).unwrap();
        assert_eq!(v["response"]["status"], "incomplete");
        assert_eq!(
            v["response"]["incomplete_details"]["reason"],
            "max_output_tokens"
        );

        let miss: ResponsesRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "previous_response_id": "resp_nonexistent_99999",
            "input": [{ "type": "function_call_output", "call_id": "call_x", "output": "ok" }]
        }))
        .unwrap();
        assert!(convert_responses_request(&miss).is_err());
    }
}
