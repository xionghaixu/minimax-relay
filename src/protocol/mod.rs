// protocol/mod.rs - 协议转换层（纯内存双向转换，零网络 IO，易于独立测试）
//
// - sse.rs              : 字节级 UTF-8 安全 SSE 帧切分器
// - anthropic.rs        : Anthropic 工具/消息规范化、usage 提取
// - openai_chat.rs      : OpenAI Chat Completions ↔ Anthropic Messages（流式 + 非流式）
// - openai_responses.rs : OpenAI Responses API ↔ Anthropic Messages（流式 + 非流式 + 64 轮历史缓存）
pub mod anthropic;
pub mod openai_chat;
pub mod openai_responses;
pub mod sse;
