//! AI 助手类型：会话消息、事件、模型配置。

use serde::{Deserialize, Serialize};

/// 一次工具调用（OpenAI tools 格式）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

/// 会话中的一条消息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ChatMessage {
    User {
        content: String,
    },
    Assistant {
        #[serde(default)]
        content: String,
        #[serde(default)]
        reasoning: String,
        #[serde(default)]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        name: String,
        #[serde(default)]
        arguments: String,
        content: String,
        #[serde(default = "default_true")]
        success: bool,
    },
}

fn default_true() -> bool {
    true
}

/// AI 请求配置快照（从 Settings 转换而来）
#[derive(Debug, Clone)]
pub struct AiConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    pub timeout_secs: u64,
    pub max_tool_rounds: usize,
    pub system_prompt: String,
    pub confirm_tools: bool,
    pub enable_tools: bool,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            model: "gpt-4o-mini".into(),
            temperature: 0.7,
            top_p: 1.0,
            max_tokens: 128_000,
            timeout_secs: 300,
            max_tool_rounds: 100,
            system_prompt: String::new(),
            confirm_tools: true,
            enable_tools: true,
        }
    }
}

impl AiConfig {
    pub fn from_settings(s: &crate::config::Settings, api_key: String) -> Self {
        Self {
            base_url: s.ai_base_url.clone(),
            api_key,
            model: s.ai_model.clone(),
            temperature: s.ai_temperature,
            top_p: s.ai_top_p,
            max_tokens: s.ai_max_tokens,
            timeout_secs: s.ai_timeout_secs,
            max_tool_rounds: s.ai_max_tool_rounds,
            system_prompt: s.ai_system_prompt.clone(),
            confirm_tools: s.ai_confirm_tools,
            enable_tools: s.ai_enable_tools,
        }
    }
}

/// 后台 AI 任务 → UI 的事件
pub enum AiEvent {
    /// 新一轮模型请求开始（清空上一轮流式缓冲）
    RoundStart,
    /// 正文增量
    ContentDelta(String),
    /// 思考/推理增量（reasoning_content）
    ReasoningDelta(String),
    /// 工具调用参数流（用于实时显示工具名）
    ToolCallDelta {
        index: usize,
        id: String,
        name: String,
    },
    /// 一轮模型回复完成（已包含完整正文与 tool_calls）
    RoundMessage(ChatMessage),
    /// 单个工具执行结果
    ToolResult {
        tool_call_id: String,
        name: String,
        arguments: String,
        content: String,
        success: bool,
    },
    /// 需要用户确认是否执行工具
    ConfirmTool {
        tool_call_id: String,
        name: String,
        arguments: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    /// 整个任务完成
    Done,
    /// 出错
    Error(String),
}

/// 一个 AI 历史会话
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSession {
    pub id: String,
    pub connection_id: String,
    #[serde(default)]
    pub connection_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
}
