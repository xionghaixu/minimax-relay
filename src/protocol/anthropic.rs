// protocol/anthropic.rs - Anthropic 协议公共规范化工具（tool_call_id / schema / messages / usage）
use serde_json::{json, Value};

/// 与 MiniMax Code 桌面端 normalizeToolCallId 对齐：
/// - 剥离 Responses API 合成的 "fc_" 前缀（保证 fc_call_xxx 与 call_xxx 对齐）
/// - 仅保留 [a-zA-Z0-9_-]，截断至 64 字符
pub fn normalize_tool_call_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("fc_")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(trimmed);
    let cleaned: String = stripped
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        format!("call_{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
    } else {
        cleaned
    }
}

/// 保证 tool_use.input 永远为 JSON Object（Anthropic 协议硬性要求）
pub fn parse_tool_input_object(raw: &str) -> Value {
    let t = raw.trim();
    if t.is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(Value::Null) => json!({}),
        Ok(other) => json!({ "_value": other }),
        Err(_) => json!({ "_raw": raw }),
    }
}

/// 保证 tools[].input_schema 符合 Anthropic 规范（必须为含 type: "object" 的对象）
pub fn normalize_input_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut m = map.clone();
            if !m.contains_key("type") {
                m.insert("type".to_string(), json!("object"));
            }
            if m.get("type").and_then(Value::as_str) == Some("object")
                && !m.contains_key("properties")
            {
                m.insert("properties".to_string(), json!({}));
            }
            Value::Object(m)
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

pub fn push_or_merge_msg(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    let same_role = messages
        .last()
        .and_then(|last| last.get("role"))
        .and_then(Value::as_str)
        == Some(role);
    if same_role {
        if let Some(arr) = messages
            .last_mut()
            .and_then(|last| last.get_mut("content"))
            .and_then(Value::as_array_mut)
        {
            arr.append(&mut blocks);
            return;
        }
    }
    messages.push(json!({ "role": role, "content": blocks }));
}

/// 修复并规范化 Anthropic messages 序列：
/// 1. 规范化所有 tool_use.id 与 tool_result.tool_use_id，确保 tool_use.input 为 JSON Object
/// 2. 确保 assistant 内 thinking → text → tool_use；user 内 tool_result 排在 text 之前
/// 3. 移除无对应前置 tool_use 的孤立 tool_result（对齐桌面端 removeOrphanToolResults）
/// 4. 对中途打断/未闭合的 assistant tool_use 自动补齐占位 tool_result，防止上游 400 卡死会话
pub fn sanitize_anthropic_messages(messages: &mut Vec<Value>) {
    for msg in messages.iter_mut() {
        let is_assistant = msg.get("role").and_then(Value::as_str) == Some("assistant");
        let is_user = msg.get("role").and_then(Value::as_str) == Some("user");
        let Some(arr) = msg.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        if is_assistant {
            for b in arr.iter_mut() {
                if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let id = b
                        .get("id")
                        .and_then(Value::as_str)
                        .map(normalize_tool_call_id)
                        .unwrap_or_else(|| normalize_tool_call_id(""));
                    b["id"] = json!(id);
                    if !b.get("input").is_some_and(Value::is_object) {
                        let fixed = match b.get("input") {
                            Some(Value::String(s)) => parse_tool_input_object(s),
                            Some(Value::Null) | None => json!({}),
                            Some(other) => json!({ "_value": other }),
                        };
                        b["input"] = fixed;
                    }
                }
            }
            arr.sort_by_key(|b| match b.get("type").and_then(Value::as_str) {
                Some("thinking") => 0,
                Some("text") => 1,
                Some("tool_use") => 2,
                _ => 1,
            });
        } else if is_user {
            for b in arr.iter_mut() {
                if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let id = b
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(normalize_tool_call_id)
                        .unwrap_or_else(|| normalize_tool_call_id(""));
                    b["tool_use_id"] = json!(id);
                }
            }
            arr.sort_by_key(|b| match b.get("type").and_then(Value::as_str) {
                Some("tool_result") => 0,
                _ => 1,
            });
        }
    }

    // 首条消息必须为 user
    if messages
        .first()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        == Some("assistant")
    {
        messages.insert(
            0,
            json!({
                "role": "user",
                "content": [{ "type": "text", "text": "Continue." }]
            }),
        );
    }

    // 配对校验：清理孤立 tool_result 并补齐被打断的未闭合 tool_use
    let mut prev_tool_ids: Vec<String> = Vec::new();
    for msg in messages.iter_mut() {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "user" {
            if let Some(arr) = msg.get_mut("content").and_then(Value::as_array_mut) {
                let mut satisfied = std::collections::HashSet::new();
                arr.retain(|b| {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let id = b
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if prev_tool_ids.contains(&id) && satisfied.insert(id) {
                            return true;
                        }
                        return false;
                    }
                    true
                });
                let mut missing = Vec::new();
                for expected_id in &prev_tool_ids {
                    if !satisfied.contains(expected_id) {
                        missing.push(json!({
                            "type": "tool_result",
                            "tool_use_id": expected_id,
                            "content": [{ "type": "text", "text": "[tool execution skipped or interrupted]" }]
                        }));
                    }
                }
                if !missing.is_empty() {
                    missing.append(arr);
                    *arr = missing;
                }
                if arr.is_empty() {
                    arr.push(json!({ "type": "text", "text": "..." }));
                }
            }
            prev_tool_ids.clear();
        } else if role == "assistant" {
            prev_tool_ids.clear();
            if let Some(arr) = msg.get("content").and_then(Value::as_array) {
                for b in arr {
                    if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                        if let Some(id) = b.get("id").and_then(Value::as_str) {
                            prev_tool_ids.push(id.to_string());
                        }
                    }
                }
            }
        }
    }

    if !prev_tool_ids.is_empty() {
        let results: Vec<Value> = prev_tool_ids
            .into_iter()
            .map(|id| {
                json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": [{ "type": "text", "text": "[tool execution skipped or interrupted]" }]
                })
            })
            .collect();
        messages.push(json!({ "role": "user", "content": results }));
    }
}

pub fn extract_anthropic_usage(up: &Value) -> (i64, i64) {
    let in_tok = up
        .get("usage")
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let out_tok = up
        .get("usage")
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    (in_tok, out_tok)
}
