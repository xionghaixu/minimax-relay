// openai.rs - M3：OpenAI Chat Completions ↔ Anthropic Messages 协议转换
//
// 请求转换：system/developer→顶层 system；tool 消息→user 内 tool_result；
// assistant.tool_calls→tool_use 块；image_url（data URI/http）→ image 块。
// 响应转换：text→content、thinking→reasoning_content、tool_use→tool_calls。
// 流式转换：Anthropic SSE 事件 → OpenAI chunk（含 finish_reason/usage/[DONE]）。
use serde::Deserialize;
use serde_json::{json, Value};

const DEFAULT_MAX_TOKENS: u64 = 8192;

// ---------- 请求结构（只取我们处理的字段） ----------

#[derive(Debug, Deserialize)]
pub struct OaiRequest {
    pub model: String,
    pub messages: Vec<OaiMessage>,
    #[serde(default)]
    pub stream: bool,
    pub max_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stop: Option<Value>,
    pub tools: Option<Vec<OaiTool>>,
    pub tool_choice: Option<Value>,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OaiMessage {
    pub role: String,
    #[serde(default)]
    pub content: Option<Value>,
    pub tool_calls: Option<Vec<OaiToolCall>>,
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OaiToolCall {
    pub id: String,
    #[serde(default)]
    pub r#type: String,
    pub function: OaiFunctionRef,
}

#[derive(Debug, Deserialize)]
pub struct OaiFunctionRef {
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Debug, Deserialize)]
pub struct OaiTool {
    #[serde(default)]
    pub r#type: String,
    pub function: OaiFunctionDef,
}

#[derive(Debug, Deserialize)]
pub struct OaiFunctionDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parameters: Value,
}

// ---------- 请求转换 ----------

/// content 字段（字符串或块数组）抽取纯文本
fn content_as_text(content: &Option<Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(arr)) => {
            let mut out = String::new();
            for b in arr {
                if b.get("type").and_then(Value::as_str) == Some("text") {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        out.push_str(t);
                    }
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// image_url → Anthropic image 块（data URI → base64 source，http(s) → url source）
fn image_block(url: &str) -> Result<Value, String> {
    if let Some(rest) = url.strip_prefix("data:") {
        // data:<media_type>;base64,<data>
        let (meta, data) = rest
            .split_once(",")
            .ok_or_else(|| "data URI 格式非法".to_string())?;
        let media_type = meta
            .split(";")
            .next()
            .unwrap_or("image/png")
            .to_string();
        Ok(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": data }
        }))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Ok(json!({ "type": "image", "source": { "type": "url", "url": url } }))
    } else {
        Err(format!("不支持的 image_url: {}", truncate(url, 60)))
    }
}

/// user content → Anthropic content 块数组（text/image）
fn content_to_blocks(content: &Option<Value>) -> Result<Vec<Value>, String> {
    let mut blocks = vec![];
    match content {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                blocks.push(json!({ "type": "text", "text": s }));
            }
        }
        Some(Value::Array(arr)) => {
            for b in arr {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                blocks.push(json!({ "type": "text", "text": t }));
                            }
                        }
                    }
                    Some("image_url") => {
                        let url = b
                            .get("image_url")
                            .and_then(|iu| iu.get("url"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        blocks.push(image_block(url)?);
                    }
                    // Anthropic 原生块原样透传（客户端直接发 anthropic 块的场景）
                    Some(t) if t == "image" || t == "tool_result" || t == "tool_use" => {
                        blocks.push(b.clone());
                    }
                    _ => {}
                }
            }
        }
        None => {}
        Some(other) => return Err(format!("content 类型不支持: {other}")),
    }
    if blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": "" }));
    }
    Ok(blocks)
}

/// OpenAI Chat Completions 请求 → Anthropic Messages 请求体
pub fn convert_request(oai: &OaiRequest) -> Result<Value, String> {
    let mut system_parts: Vec<String> = vec![];
    let mut messages: Vec<Value> = vec![];

    for (i, m) in oai.messages.iter().enumerate() {
        match m.role.as_str() {
            "system" | "developer" => {
                if let Some(s) = content_as_text(&m.content) {
                    if !s.trim().is_empty() {
                        system_parts.push(s);
                    }
                }
            }
            "user" => {
                let blocks = content_to_blocks(&m.content).map_err(|e| format!("消息 #{i}: {e}"))?;
                messages.push(json!({ "role": "user", "content": blocks }));
            }
            "assistant" => {
                let mut blocks: Vec<Value> = vec![];
                if let Some(text) = content_as_text(&m.content) {
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                }
                if let Some(tcs) = &m.tool_calls {
                    for tc in tcs {
                        let args: Value = if tc.function.arguments.trim().is_empty() {
                            json!({})
                        } else {
                            serde_json::from_str(&tc.function.arguments)
                                .unwrap_or_else(|_| json!({ "_raw": tc.function.arguments }))
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": if tc.id.is_empty() { format!("call_{}", uuid::Uuid::new_v4()) } else { tc.id.clone() },
                            "name": tc.function.name,
                            "input": args
                        }));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                messages.push(json!({ "role": "assistant", "content": blocks }));
            }
            "tool" => {
                let id = m
                    .tool_call_id
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string());
                let text = content_as_text(&m.content).unwrap_or_default();
                let tr = json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": [{ "type": "text", "text": text }]
                });
                // 连续 tool 结果合并进同一条 user 消息（Anthropic 要求 tool_result 在 user 轮内）
                let mergeable = messages
                    .last()
                    .map(|last| {
                        last.get("role").and_then(Value::as_str) == Some("user")
                            && last
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                                })
                                .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if mergeable {
                    messages
                        .last_mut()
                        .unwrap()
                        .get_mut("content")
                        .unwrap()
                        .as_array_mut()
                        .unwrap()
                        .push(tr);
                } else {
                    messages.push(json!({ "role": "user", "content": [tr] }));
                }
            }
            other => return Err(format!("不支持的消息角色: {other}")),
        }
    }

    if messages.is_empty() {
        return Err("messages 不能为空".to_string());
    }

    let max_tokens = oai
        .max_tokens
        .or(oai.max_completion_tokens)
        .unwrap_or(DEFAULT_MAX_TOKENS);

    let mut body = json!({
        "model": oai.model,
        "messages": messages,
        "max_tokens": max_tokens,
    });
    if oai.stream {
        body["stream"] = json!(true);
    }
    if !system_parts.is_empty() {
        body["system"] = json!(system_parts.join("\n\n"));
    }
    if let Some(t) = oai.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(p) = oai.top_p {
        body["top_p"] = json!(p);
    }
    // stop → stop_sequences
    if let Some(s) = &oai.stop {
        let seq: Vec<String> = match s {
            Value::String(x) => vec![x.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            _ => vec![],
        };
        if !seq.is_empty() {
            body["stop_sequences"] = json!(seq);
        }
    }
    // reasoning_effort → thinking adaptive（none/minimal 关闭）
    if let Some(effort) = &oai.reasoning_effort {
        if !matches!(effort.as_str(), "none" | "minimal" | "off") {
            body["thinking"] = json!({ "type": "adaptive" });
        }
    }
    // tools → input_schema
    if let Some(tools) = &oai.tools {
        let choice_none = oai
            .tool_choice
            .as_ref()
            .map(|c| c == "none")
            .unwrap_or(false);
        if !choice_none && !tools.is_empty() {
            let arr: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.function.name,
                        "description": t.function.description,
                        "input_schema": if t.function.parameters.is_object() {
                            t.function.parameters.clone()
                        } else {
                            json!({ "type": "object", "properties": {} })
                        }
                    })
                })
                .collect();
            body["tools"] = json!(arr);
            // tool_choice 映射
            match &oai.tool_choice {
                Some(Value::String(s)) => match s.as_str() {
                    "required" => body["tool_choice"] = json!({ "type": "any" }),
                    _ => {} // auto / other → 默认 auto，不传
                },
                Some(Value::Object(o)) => {
                    if o.get("type").and_then(Value::as_str) == Some("function") {
                        if let Some(name) = o
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                        {
                            body["tool_choice"] = json!({ "type": "tool", "name": name });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(body)
}

// ---------- 非流式响应转换 ----------

/// stop_reason → OpenAI finish_reason
fn finish_reason(sr: Option<&str>) -> &'static str {
    match sr {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    }
}

/// Anthropic Messages 响应 → OpenAI chat.completion 响应
pub fn convert_response(up: &Value, request_model: &str) -> Value {
    let mut content_text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<Value> = vec![];

    for block in up.get("content").and_then(Value::as_array).into_iter().flatten() {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    content_text.push_str(t);
                }
            }
            Some("thinking") => {
                if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                    reasoning.push_str(t);
                }
            }
            Some("tool_use") => {
                tool_calls.push(json!({
                    "id": block.get("id").cloned().unwrap_or(json!("call_unknown")),
                    "type": "function",
                    "function": {
                        "name": block.get("name").cloned().unwrap_or(json!("")),
                        "arguments": block
                            .get("input")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "{}".to_string())
                    }
                }));
            }
            _ => {}
        }
    }

    let mut message = json!({ "role": "assistant" });
    if content_text.is_empty() && !tool_calls.is_empty() {
        message["content"] = Value::Null;
    } else {
        message["content"] = json!(content_text);
    }
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
        message["tool_calls"] = json!(tool_calls);
    }

    let usage = up.get("usage").cloned().unwrap_or(json!({}));
    let input = usage.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
    let output = usage.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
    let cache = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    json!({
        "id": format!("chatcmpl-{}", up.get("id").and_then(Value::as_str).unwrap_or("unknown")),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": request_model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason(up.get("stop_reason").and_then(Value::as_str))
        }],
        "usage": {
            "prompt_tokens": input,
            "completion_tokens": output,
            "total_tokens": input + output,
            "prompt_tokens_details": { "cached_tokens": cache }
        }
    })
}

pub fn error_body(message: &str, code: &str) -> Value {
    json!({ "error": { "message": message, "type": "api_error", "code": code } })
}

// ---------- 流式转换（Anthropic SSE 事件 → OpenAI chunk） ----------

#[derive(Debug, Clone, Copy, PartialEq)]
enum BlockKind {
    Text,
    Thinking,
    ToolUse,
}

/// 有状态转换器：逐个喂入 Anthropic SSE 事件，产出 OpenAI chunk JSON 字符串
#[derive(Debug)]
pub struct Sse2OpenAi {
    id: String,
    created: i64,
    model: String,
    saw_role: bool,
    block_kinds: std::collections::HashMap<i64, BlockKind>,
    block_tool_idx: std::collections::HashMap<i64, usize>,
    tool_count: usize,
    finish: Option<&'static str>,
    usage_out: Option<Value>,
}

impl Sse2OpenAi {
    pub fn new(model: &str) -> Self {
        Self {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            created: chrono::Utc::now().timestamp(),
            model: model.to_string(),
            saw_role: false,
            block_kinds: Default::default(),
            block_tool_idx: Default::default(),
            tool_count: 0,
            finish: None,
            usage_out: None,
        }
    }

    fn chunk(&self, delta: Value, finish: Option<&str>) -> String {
        json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }]
        })
        .to_string()
    }

    /// 喂入一个事件；返回要下发的 chunk 行（含 "data: " 前缀）
    pub fn feed(&mut self, event: &str, data: &Value) -> Vec<String> {
        let mut out = vec![];
        match event {
            "message_start" => {
                let role_delta = json!({ "role": "assistant" });
                self.saw_role = true;
                out.push(format!("data: {}", self.chunk(role_delta, None)));
            }
            "content_block_start" => {
                let idx = data.get("index").and_then(Value::as_i64).unwrap_or(0);
                let block = data.get("content_block").cloned().unwrap_or(json!({}));
                let kind = match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        let ti = self.tool_count;
                        self.tool_count += 1;
                        self.block_tool_idx.insert(idx, ti);
                        out.push(format!(
                            "data: {}",
                            self.chunk(
                                json!({ "tool_calls": [{
                                    "index": ti,
                                    "id": block.get("id").cloned().unwrap_or(json!("call_unknown")),
                                    "type": "function",
                                    "function": {
                                        "name": block.get("name").cloned().unwrap_or(json!("")),
                                        "arguments": ""
                                    }
                                }]}),
                                None
                            )
                        ));
                        BlockKind::ToolUse
                    }
                    Some("thinking") => BlockKind::Thinking,
                    _ => BlockKind::Text,
                };
                self.block_kinds.insert(idx, kind);
            }
            "content_block_delta" => {
                let idx = data.get("index").and_then(Value::as_i64).unwrap_or(0);
                let delta = data.get("delta").cloned().unwrap_or(json!({}));
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str) {
                            out.push(format!(
                                "data: {}",
                                self.chunk(json!({ "content": t }), None)
                            ));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                            out.push(format!(
                                "data: {}",
                                self.chunk(json!({ "reasoning_content": t }), None)
                            ));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(ti) = self.block_tool_idx.get(&idx) {
                            if let Some(p) = delta.get("partial_json").and_then(Value::as_str) {
                                out.push(format!(
                                    "data: {}",
                                    self.chunk(
                                        json!({ "tool_calls": [{
                                            "index": ti,
                                            "function": { "arguments": p }
                                        }]}),
                                        None
                                    )
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) = data.get("delta").and_then(|d| d.get("stop_reason")) {
                    self.finish = Some(finish_reason(
                        sr.as_str().or(Some("stop")).filter(|s| *s != "null"),
                    ));
                }
                if let Some(u) = data.get("usage") {
                    let input = u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    let output = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.usage_out = Some(json!({
                        "prompt_tokens": input,
                        "completion_tokens": output,
                        "total_tokens": input + output
                    }));
                }
            }
            "message_stop" => {
                let finish = self.finish.unwrap_or("stop");
                let mut final_delta = json!({});
                if !self.saw_role {
                    final_delta["role"] = json!("assistant");
                }
                let mut chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{ "index": 0, "delta": final_delta, "finish_reason": finish }]
                });
                if let Some(u) = &self.usage_out {
                    chunk["usage"] = u.clone();
                }
                out.push(format!("data: {chunk}"));
                out.push("data: [DONE]".to_string());
            }
            "error" => {
                let msg = data
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("上游错误");
                out.push(format!(
                    "data: {}",
                    error_body(msg, "upstream_error").to_string()
                ));
                out.push("data: [DONE]".to_string());
            }
            _ => {} // ping 等忽略
        }
        out
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}...", &s[..n])
    }
}

// ---------- OpenAI Responses API (/v1/responses) ----------

#[derive(Debug, Deserialize)]
pub struct ResponsesRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub input: Value,
    pub instructions: Option<String>,
    #[serde(default)]
    pub stream: bool,
    pub max_output_tokens: Option<u64>,
    pub temperature: Option<f64>,
    #[serde(default)]
    pub tools: Vec<Value>,
}

/// 将 OpenAI Responses API 请求转换为内部 OaiRequest，再复用 convert_request
pub fn convert_responses_request(req: &ResponsesRequest) -> Result<Value, String> {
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

    match &req.input {
        Value::String(s) => {
            messages.push(OaiMessage {
                role: "user".to_string(),
                content: Some(Value::String(s.clone())),
                tool_calls: None,
                tool_call_id: None,
            });
        }
        Value::Array(items) => {
            for item in items {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("message");
                match kind {
                    "function_call" => {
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
                        messages.push(OaiMessage {
                            role: "assistant".to_string(),
                            content: None,
                            tool_calls: Some(vec![OaiToolCall {
                                id: call_id,
                                r#type: "function".to_string(),
                                function: OaiFunctionRef { name, arguments },
                            }]),
                            tool_call_id: None,
                        });
                    }
                    "function_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let output = match item.get("output") {
                            Some(Value::String(s)) => Value::String(s.clone()),
                            Some(v) => Value::String(v.to_string()),
                            None => Value::String(String::new()),
                        };
                        messages.push(OaiMessage {
                            role: "tool".to_string(),
                            content: Some(output),
                            tool_calls: None,
                            tool_call_id: Some(call_id),
                        });
                    }
                    _ => {
                        let role = item
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("user");
                        let role = if role == "developer" { "system" } else { role };
                        let content = normalize_responses_content(item.get("content"));
                        messages.push(OaiMessage {
                            role: role.to_string(),
                            content: Some(content),
                            tool_calls: None,
                            tool_call_id: None,
                        });
                    }
                }
            }
        }
        _ => {}
    }

    let tools: Vec<OaiTool> = req
        .tools
        .iter()
        .map(|t| {
            let src = t.get("function").unwrap_or(t);
            OaiTool {
                r#type: "function".to_string(),
                function: OaiFunctionDef {
                    name: src
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    description: src
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    parameters: src
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"object","properties":{}})),
                },
            }
        })
        .collect();

    let oai = OaiRequest {
        model: req.model.clone(),
        messages,
        max_tokens: req.max_output_tokens,
        max_completion_tokens: None,
        temperature: req.temperature,
        top_p: None,
        stream: req.stream,
        stop: None,
        tools: if tools.is_empty() { None } else { Some(tools) },
        tool_choice: None,
        reasoning_effort: None,
    };
    convert_request(&oai)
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
                    let t = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match t {
                        "input_text" | "output_text" | "text" => Some(json!({
                            "type": "text",
                            "text": b.get("text").and_then(Value::as_str).unwrap_or("")
                        })),
                        "input_image" | "image_url" => {
                            let url = b
                                .get("image_url")
                                .and_then(|u| u.as_str().or_else(|| u.get("url").and_then(Value::as_str)))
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

/// 将 Anthropic 非流式响应转换为 OpenAI Responses API 响应
pub fn convert_responses_output(up: &Value, model: &str) -> Value {
    let resp_id = format!(
        "resp_{}",
        up.get("id").and_then(Value::as_str).unwrap_or("unknown")
    );
    let mut output: Vec<Value> = Vec::new();
    let mut text_parts: Vec<String> = Vec::new();

    for block in up.get("content").and_then(Value::as_array).into_iter().flatten() {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text_parts.push(t.to_string());
                }
            }
            Some("tool_use") => {
                output.push(json!({
                    "type": "function_call",
                    "id": block.get("id").cloned().unwrap_or(json!("fc_unknown")),
                    "call_id": block.get("id").cloned().unwrap_or(json!("call_unknown")),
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

    let usage = up.get("usage").cloned().unwrap_or(json!({}));
    let input = usage.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
    let output_tok = usage.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);

    json!({
        "id": resp_id,
        "object": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "status": "completed",
        "model": model,
        "output": output,
        "usage": {
            "input_tokens": input,
            "output_tokens": output_tok,
            "total_tokens": input + output_tok
        }
    })
}

/// Anthropic SSE → OpenAI Responses API SSE 转换器
pub struct ResponsesSseTranslator {
    resp_id: String,
    model: String,
    text_acc: String,
    in_tok: i64,
    out_tok: i64,
    started: bool,
}

impl ResponsesSseTranslator {
    pub fn new(model: String) -> Self {
        Self {
            resp_id: format!("resp_{}", uuid::Uuid::new_v4().simple()),
            model,
            text_acc: String::new(),
            in_tok: 0,
            out_tok: 0,
            started: false,
        }
    }

    pub fn usage(&self) -> (i64, i64) {
        (self.in_tok, self.out_tok)
    }

    pub fn on_event(&mut self, event: &str, data_str: &str) -> Vec<String> {
        let Ok(data) = serde_json::from_str::<Value>(data_str) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(format!(
                "event: response.created\ndata: {}",
                json!({
                    "type": "response.created",
                    "response": {
                        "id": self.resp_id,
                        "object": "response",
                        "status": "in_progress",
                        "model": self.model
                    }
                })
            ));
        }
        match event {
            "message_start" => {
                if let Some(u) = data.get("message").and_then(|m| m.get("usage")) {
                    self.in_tok = u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                }
            }
            "content_block_delta" => {
                let delta = data.get("delta").cloned().unwrap_or(json!({}));
                if delta.get("type").and_then(Value::as_str) == Some("text_delta") {
                    if let Some(t) = delta.get("text").and_then(Value::as_str) {
                        self.text_acc.push_str(t);
                        out.push(format!(
                            "event: response.output_text.delta\ndata: {}",
                            json!({
                                "type": "response.output_text.delta",
                                "delta": t
                            })
                        ));
                    }
                }
            }
            "message_delta" => {
                if let Some(u) = data.get("usage") {
                    if let Some(i) = u.get("input_tokens").and_then(Value::as_i64) {
                        self.in_tok = i;
                    }
                    self.out_tok = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                }
            }
            "message_stop" => {
                out.push(format!(
                    "event: response.output_text.done\ndata: {}",
                    json!({
                        "type": "response.output_text.done",
                        "text": self.text_acc
                    })
                ));
                out.push(format!(
                    "event: response.completed\ndata: {}",
                    json!({
                        "type": "response.completed",
                        "response": {
                            "id": self.resp_id,
                            "object": "response",
                            "status": "completed",
                            "model": self.model,
                            "output": [{
                                "type": "message",
                                "role": "assistant",
                                "status": "completed",
                                "content": [{
                                    "type": "output_text",
                                    "text": self.text_acc,
                                    "annotations": []
                                }]
                            }],
                            "usage": {
                                "input_tokens": self.in_tok,
                                "output_tokens": self.out_tok,
                                "total_tokens": self.in_tok + self.out_tok
                            }
                        }
                    })
                ));
            }
            "error" => {
                let msg = data
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("上游错误");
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
