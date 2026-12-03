// protocol/openai_chat.rs - OpenAI Chat Completions ↔ Anthropic Messages 协议转换
//
// 请求转换：system/developer→顶层 system；tool 消息→user 内 tool_result（保留图片）；
// assistant.tool_calls→tool_use 块；image_url（data URI/http）→ image 块；
// reasoning_effort→thinking adaptive + output_config.effort（并省略不兼容的 temperature）。
// 响应转换：text→content、thinking→reasoning_content、tool_use→tool_calls。
// 流式转换：Anthropic SSE 事件 → OpenAI chunk（含 initial input / finish_reason / usage / [DONE]）。
use serde::Deserialize;
use serde_json::{json, Value};

use crate::protocol::anthropic::{
    normalize_input_schema, normalize_tool_call_id, parse_tool_input_object, push_or_merge_msg,
    sanitize_anthropic_messages,
};

const DEFAULT_MAX_TOKENS: u64 = 32768;

// ---------- 请求结构 ----------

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

#[derive(Debug, Clone, Deserialize)]
pub struct OaiMessage {
    pub role: String,
    #[serde(default)]
    pub content: Option<Value>,
    pub tool_calls: Option<Vec<OaiToolCall>>,
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OaiToolCall {
    #[serde(default)]
    pub id: String,
    pub function: OaiFunctionRef,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OaiFunctionRef {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_arguments")]
    pub arguments: String,
}

fn deserialize_arguments<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(deserializer)?;
    Ok(match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s,
        Some(other) => other.to_string(),
    })
}

#[derive(Debug, Deserialize)]
pub struct OaiTool {
    pub function: Option<OaiFunctionDef>,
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

fn image_block(url: &str) -> Result<Value, String> {
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest
            .split_once(",")
            .ok_or_else(|| "data URI 格式非法".to_string())?;
        let media_type = meta.split(";").next().unwrap_or("image/png").to_string();
        Ok(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": data }
        }))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Ok(json!({ "type": "image", "source": { "type": "url", "url": url } }))
    } else {
        Err(format!(
            "不支持的 image_url: {}",
            crate::config::truncate_str(url, 60)
        ))
    }
}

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
                let blocks =
                    content_to_blocks(&m.content).map_err(|e| format!("消息 #{i}: {e}"))?;
                push_or_merge_msg(&mut messages, "user", blocks);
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
                        let args = parse_tool_input_object(&tc.function.arguments);
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": normalize_tool_call_id(&tc.id),
                            "name": tc.function.name,
                            "input": args
                        }));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                push_or_merge_msg(&mut messages, "assistant", blocks);
            }
            "tool" => {
                let id = normalize_tool_call_id(m.tool_call_id.as_deref().unwrap_or("unknown"));
                let content_blocks = match &m.content {
                    Some(Value::Array(_)) => content_to_blocks(&m.content).unwrap_or_else(|_| {
                        vec![json!({ "type": "text", "text": content_as_text(&m.content).unwrap_or_default() })]
                    }),
                    _ => {
                        vec![json!({ "type": "text", "text": content_as_text(&m.content).unwrap_or_default() })]
                    }
                };
                let tr = json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": content_blocks
                });
                push_or_merge_msg(&mut messages, "user", vec![tr]);
            }
            other => return Err(format!("不支持的消息角色: {other}")),
        }
    }

    if messages.is_empty() {
        if !system_parts.is_empty() {
            messages.push(json!({
                "role": "user",
                "content": [{ "type": "text", "text": "Please proceed according to the instructions." }]
            }));
        } else {
            return Err("messages 不能为空".to_string());
        }
    }

    sanitize_anthropic_messages(&mut messages);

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

    // reasoning_effort → thinking adaptive + output_config.effort（与 MiniMax Code v3.1.22 对齐）
    let mut thinking_enabled = false;
    if let Some(effort) = &oai.reasoning_effort {
        let eff = effort.trim().to_ascii_lowercase();
        if !eff.is_empty() && !matches!(eff.as_str(), "none" | "minimal" | "off") {
            thinking_enabled = true;
            body["thinking"] = json!({ "type": "adaptive" });
            if matches!(eff.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                body["output_config"] = json!({ "effort": eff });
            }
        }
    }
    // Anthropic 协议中 extended thinking 与 temperature 不兼容
    if let Some(t) = oai.temperature {
        if !thinking_enabled {
            body["temperature"] = json!(t);
        }
    }
    if let Some(p) = oai.top_p {
        body["top_p"] = json!(p);
    }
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
    if let Some(tools) = &oai.tools {
        let choice_none = oai
            .tool_choice
            .as_ref()
            .map(|c| c == "none")
            .unwrap_or(false);
        let arr: Vec<Value> = tools
            .iter()
            .filter_map(|t| t.function.as_ref())
            .map(|f| {
                json!({
                    "name": f.name,
                    "description": f.description,
                    "input_schema": normalize_input_schema(&f.parameters)
                })
            })
            .collect();
        if !choice_none && !arr.is_empty() {
            body["tools"] = json!(arr);
            match &oai.tool_choice {
                Some(Value::String(s)) => match s.as_str() {
                    "required" => body["tool_choice"] = json!({ "type": "any" }),
                    _ => {}
                },
                Some(Value::Object(o)) => {
                    if o.get("type").and_then(Value::as_str) == Some("function") {
                        if let Some(name) = o
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .or_else(|| o.get("name").and_then(Value::as_str))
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

fn finish_reason(sr: Option<&str>) -> &'static str {
    match sr {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        Some("refusal") => "content_filter",
        _ => "stop",
    }
}

pub fn convert_response(up: &Value, request_model: &str) -> Value {
    let mut content_text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<Value> = vec![];

    for block in up
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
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
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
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

#[derive(Debug)]
pub struct Sse2OpenAi {
    id: String,
    created: i64,
    model: String,
    saw_role: bool,
    block_kinds: std::collections::HashMap<i64, BlockKind>,
    block_tool_idx: std::collections::HashMap<i64, usize>,
    tool_initial_args: std::collections::HashMap<i64, String>,
    tool_saw_delta: std::collections::HashMap<i64, bool>,
    tool_count: usize,
    finish: Option<&'static str>,
    in_tok: i64,
    out_tok: i64,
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
            tool_initial_args: Default::default(),
            tool_saw_delta: Default::default(),
            tool_count: 0,
            finish: None,
            in_tok: 0,
            out_tok: 0,
            usage_out: None,
        }
    }

    pub fn usage(&self) -> (i64, i64) {
        (self.in_tok, self.out_tok)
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

    pub fn feed(&mut self, event: &str, data: &Value) -> Vec<String> {
        let mut out = vec![];
        match event {
            "message_start" => {
                if let Some(i) = data
                    .get("message")
                    .and_then(|m| m.get("usage"))
                    .and_then(|u| u.get("input_tokens"))
                    .and_then(Value::as_i64)
                {
                    self.in_tok = i;
                }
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
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .map(normalize_tool_call_id)
                            .unwrap_or_else(|| normalize_tool_call_id(""));
                        if let Some(init_args) = block
                            .get("input")
                            .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                            .map(|v| v.to_string())
                        {
                            self.tool_initial_args.insert(idx, init_args);
                        }
                        self.tool_saw_delta.insert(idx, false);
                        out.push(format!(
                            "data: {}",
                            self.chunk(
                                json!({ "tool_calls": [{
                                    "index": ti,
                                    "id": id,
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
                            if !t.is_empty() {
                                out.push(format!(
                                    "data: {}",
                                    self.chunk(json!({ "content": t }), None)
                                ));
                            }
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                            if !t.is_empty() {
                                out.push(format!(
                                    "data: {}",
                                    self.chunk(json!({ "reasoning_content": t }), None)
                                ));
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(ti) = self.block_tool_idx.get(&idx) {
                            if let Some(p) = delta.get("partial_json").and_then(Value::as_str) {
                                if !p.is_empty() {
                                    self.tool_saw_delta.insert(idx, true);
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
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = data.get("index").and_then(Value::as_i64).unwrap_or(0);
                let saw = self.tool_saw_delta.remove(&idx).unwrap_or(false);
                if let Some(init_args) = self.tool_initial_args.remove(&idx) {
                    if !saw {
                        if let Some(ti) = self.block_tool_idx.get(&idx) {
                            out.push(format!(
                                "data: {}",
                                self.chunk(
                                    json!({ "tool_calls": [{
                                        "index": ti,
                                        "function": { "arguments": init_args }
                                    }]}),
                                    None
                                )
                            ));
                        }
                    }
                }
            }
            "message_delta" => {
                if let Some(sr) = data.get("delta").and_then(|d| d.get("stop_reason")) {
                    self.finish = Some(finish_reason(
                        sr.as_str().or(Some("stop")).filter(|s| *s != "null"),
                    ));
                }
                if let Some(u) = data.get("usage") {
                    let input = u
                        .get("input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(self.in_tok);
                    self.in_tok = input;
                    let output = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.out_tok = output;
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
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("上游错误");
                out.push(format!("data: {}", error_body(msg, "upstream_error")));
                out.push("data: [DONE]".to_string());
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{convert_request, OaiRequest, Sse2OpenAi};
    use crate::protocol::anthropic::normalize_tool_call_id;
    use serde_json::{json, Value};

    #[test]
    fn chat_completions_sse_preserves_input_tokens_and_tool_calls() {
        let mut s = Sse2OpenAi::new("MiniMax-M3.1-Flash");
        s.feed(
            "message_start",
            &json!({"message":{"usage":{"input_tokens":42}}}),
        );
        s.feed("content_block_start", &json!({"index":0,"content_block":{"type":"tool_use","id":"fc_call.bad/id","name":"bash","input":{}}}));
        s.feed(
            "content_block_delta",
            &json!({"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1}"}}),
        );
        s.feed(
            "message_delta",
            &json!({"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}),
        );
        let stop = s.feed("message_stop", &json!({}));
        let last: Value = serde_json::from_str(stop[0].strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(last["usage"]["prompt_tokens"], 42);
        assert_eq!(last["usage"]["completion_tokens"], 7);
        assert_eq!(s.usage(), (42, 7));
        assert_eq!(normalize_tool_call_id("fc_call.bad/id"), "call_bad_id");
    }

    #[test]
    fn chat_request_accepts_object_arguments_and_repairs_broken_tool_chain() {
        let req: OaiRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "messages": [
                { "role": "user", "content": "start" },
                { "role": "tool", "tool_call_id": "orphan_1", "content": "stale" },
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_ok",
                        "type": "function",
                        "function": { "name": "bash", "arguments": { "cmd": "ls" } }
                    }]
                },
                { "role": "user", "content": "user interrupted without tool_result" }
            ]
        }))
        .unwrap();
        let body = convert_request(&req).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"][0]["input"]["cmd"], "ls");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "call_ok");
    }

    #[test]
    fn thinking_effort_omits_temperature_and_sets_output_config() {
        let req: OaiRequest = serde_json::from_value(json!({
            "model": "MiniMax-M3.1-Flash",
            "temperature": 0.7,
            "reasoning_effort": "high",
            "tools": [
                { "type": "web_search" },
                { "type": "function", "function": { "name": "bash", "parameters": { "type": "object" } } }
            ],
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .unwrap();
        let body = convert_request(&req).unwrap();
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn sse2openai_emits_initial_tool_input_and_refusal_finish_reason() {
        let mut s = Sse2OpenAi::new("MiniMax-M3.1-Flash");
        s.feed(
            "message_start",
            &json!({"message":{"usage":{"input_tokens":5}}}),
        );
        s.feed("content_block_start", &json!({"index":0,"content_block":{"type":"tool_use","id":"call_1","name":"ping","input":{"host":"127.0.0.1"}}}));
        let stop_blk = s.feed("content_block_stop", &json!({"index":0}));
        assert!(stop_blk.iter().any(|c| c.contains("127.0.0.1")));
        s.feed(
            "message_delta",
            &json!({"delta":{"stop_reason":"refusal"},"usage":{"output_tokens":2}}),
        );
        let end = s.feed("message_stop", &json!({}));
        let last: Value = serde_json::from_str(end[0].strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "content_filter");
    }
}
