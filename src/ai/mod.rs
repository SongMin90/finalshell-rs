//! AI 助手模块：OpenAI 兼容 SSE 对话、工具调用、历史会话。

pub mod agent;
pub mod client;
pub mod history;
pub mod types;

pub use history::AiStore;
pub use types::{AiConfig, AiEvent, ChatMessage, ToolCall};
