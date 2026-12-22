use serde::{Deserialize, Serialize};

/// 认证方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthMethod {
    /// 自动：agent -> 密钥(若配置) -> 密码(若保存) -> 交互提示
    #[default]
    Auto,
    Password,
    PublicKey,
    Agent,
}

impl AuthMethod {
    pub fn label(&self) -> &'static str {
        match self {
            AuthMethod::Auto => "自动",
            AuthMethod::Password => "密码",
            AuthMethod::PublicKey => "公钥",
            AuthMethod::Agent => "Agent",
        }
    }
    pub const ALL: [AuthMethod; 4] = [
        AuthMethod::Auto,
        AuthMethod::Password,
        AuthMethod::PublicKey,
        AuthMethod::Agent,
    ];
}

/// 代理类型（连接 SSH 服务器时使用）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProxyKind {
    #[default]
    None,
    Socks5,
    HttpConnect,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password_enc: Option<String>,
}

/// 隧道类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TunnelKind {
    /// 本地转发 -L
    Local,
    /// 远程转发 -R
    Remote,
    /// 动态 SOCKS5 -D
    Dynamic,
}

impl TunnelKind {
    pub fn label(&self) -> &'static str {
        match self {
            TunnelKind::Local => "本地 (-L)",
            TunnelKind::Remote => "远程 (-R)",
            TunnelKind::Dynamic => "动态 (-D)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelSpec {
    pub id: String,
    pub kind: TunnelKind,
    pub bind_host: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
    pub enabled: bool,
}

impl Default for TunnelSpec {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            kind: TunnelKind::Local,
            bind_host: "127.0.0.1".into(),
            bind_port: 8080,
            target_host: "127.0.0.1".into(),
            target_port: 80,
            enabled: true,
        }
    }
}

/// 一个 SSH 连接配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    /// 分组路径，如 "生产环境/数据库"
    pub group: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    /// 加密后的密码（base64, enc:v1: 前缀）
    pub password_enc: Option<String>,
    pub key_path: Option<String>,
    pub key_passphrase_enc: Option<String>,
    /// 跳板机：引用另一个连接的 id
    pub jump_id: Option<String>,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub tunnels: Vec<TunnelSpec>,
    /// 连接成功后自动执行的命令（每行一条）
    #[serde(default)]
    pub startup_commands: String,
    #[serde(default = "default_keepalive")]
    pub keepalive_secs: u64,
    #[serde(default = "default_true")]
    pub auto_reconnect: bool,
    /// utf-8 / gbk
    #[serde(default = "default_charset")]
    pub charset: String,
    #[serde(default = "default_term")]
    pub term_type: String,
    pub color_scheme: Option<String>,
    pub font_size: Option<f32>,
    #[serde(default)]
    pub log_enabled: bool,
    #[serde(default = "default_true")]
    pub sftp_enabled: bool,
    #[serde(default = "default_true")]
    pub monitor_enabled: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub sort_order: i32,
}

fn default_keepalive() -> u64 {
    30
}
fn default_true() -> bool {
    true
}
fn default_charset() -> String {
    "utf-8".into()
}
fn default_term() -> String {
    "xterm-256color".into()
}

impl Default for ConnectionProfile {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: "新建连接".into(),
            group: String::new(),
            host: String::new(),
            port: 22,
            username: "root".into(),
            auth: AuthMethod::Auto,
            password_enc: None,
            key_path: None,
            key_passphrase_enc: None,
            jump_id: None,
            proxy: ProxyConfig::default(),
            tunnels: Vec::new(),
            startup_commands: String::new(),
            keepalive_secs: 30,
            auto_reconnect: true,
            charset: "utf-8".into(),
            term_type: "xterm-256color".into(),
            color_scheme: None,
            font_size: None,
            log_enabled: false,
            sftp_enabled: true,
            monitor_enabled: true,
            notes: String::new(),
            sort_order: 0,
        }
    }
}

impl ConnectionProfile {
    pub fn display_title(&self) -> String {
        if self.name.is_empty() {
            format!("{}@{}", self.username, self.host)
        } else {
            self.name.clone()
        }
    }
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// 命令片段
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub group: String,
}

impl Default for Snippet {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: "新命令".into(),
            content: String::new(),
            group: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CursorStyle {
    #[default]
    Block,
    Underline,
    Bar,
}

/// 应用主题：仅深色（保留枚举以兼容旧配置文件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppTheme {
    #[default]
    /// 旧配置里的 "Light" 也映射到深色，避免反序列化失败丢配置
    #[serde(alias = "Light")]
    Dark,
}

/// 全局设置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub theme: AppTheme,
    #[serde(default = "default_scheme")]
    pub color_scheme: String,
    #[serde(default = "default_font_size")]
    pub term_font_size: f32,
    #[serde(default = "default_ui_font")]
    pub ui_font_size: f32,
    #[serde(default = "default_scrollback")]
    pub scrollback: usize,
    #[serde(default)]
    pub cursor_style: CursorStyle,
    #[serde(default = "default_true")]
    pub cursor_blink: bool,
    #[serde(default)]
    pub copy_on_select: bool,
    #[serde(default = "default_true")]
    pub right_click_paste: bool,
    #[serde(default)]
    pub audible_bell: bool,
    #[serde(default = "default_keepalive")]
    pub keepalive_secs: u64,
    #[serde(default = "default_true")]
    pub auto_reconnect: bool,
    #[serde(default = "default_monitor_interval")]
    pub monitor_interval_secs: u64,
    #[serde(default = "default_monitor_history")]
    pub monitor_history: usize,
    #[serde(default)]
    pub sftp_show_hidden: bool,
    #[serde(default = "default_true")]
    pub confirm_close: bool,
    #[serde(default = "default_true")]
    pub confirm_delete: bool,
    #[serde(default)]
    pub log_enabled_default: bool,
    /// 终端字体（等宽），空 = 自动选择系统字体
    #[serde(default)]
    pub mono_font_path: String,
    /// UI 中文字体，空 = 自动
    #[serde(default)]
    pub cjk_font_path: String,
    #[serde(default = "default_true")]
    pub show_sidebar: bool,
    #[serde(default)]
    pub show_statusbar: bool,
    /// 下载默认目录，空 = 系统下载目录
    #[serde(default)]
    pub download_dir: String,
    /// 启动后自动连接的名称或 host（空 = 不自动连接）
    #[serde(default)]
    pub auto_connect: String,
    /// 侧栏折叠的分组路径（持久化，跨重启保留）
    #[serde(default)]
    pub collapsed_groups: Vec<String>,
    /// 侧栏「本地终端」是否折叠
    #[serde(default = "default_true")]
    pub local_group_collapsed: bool,
    /// 整个连接侧栏是否收起为窄条
    #[serde(default)]
    pub sidebar_collapsed: bool,

    // ── AI 助手设置（OpenAI 兼容接口）──────────────────────────────
    /// API 地址，如 https://api.openai.com/v1
    #[serde(default = "default_ai_base_url")]
    pub ai_base_url: String,
    /// AES 加密后的 API Key（enc:v1: 前缀）
    #[serde(default)]
    pub ai_api_key_enc: Option<String>,
    /// 模型名
    #[serde(default = "default_ai_model")]
    pub ai_model: String,
    /// 采样温度
    #[serde(default = "default_ai_temperature")]
    pub ai_temperature: f32,
    /// Top P
    #[serde(default = "default_ai_top_p")]
    pub ai_top_p: f32,
    /// 最大输出 tokens
    #[serde(default = "default_ai_max_tokens")]
    pub ai_max_tokens: u32,
    /// 流式读取空闲超时（秒）
    #[serde(default = "default_ai_timeout")]
    pub ai_timeout_secs: u64,
    /// 工具调用最大轮数
    #[serde(default = "default_ai_max_tool_rounds")]
    pub ai_max_tool_rounds: usize,
    /// 系统提示词
    #[serde(default = "default_ai_system_prompt")]
    pub ai_system_prompt: String,
    /// 执行工具（命令/写文件）前是否弹窗确认
    #[serde(default = "default_true")]
    pub ai_confirm_tools: bool,
    /// 是否允许模型调用工具控制服务器
    #[serde(default = "default_true")]
    pub ai_enable_tools: bool,
}

fn default_scheme() -> String {
    "FinalShell 深色".into()
}
fn default_font_size() -> f32 {
    14.0
}
fn default_ui_font() -> f32 {
    14.0
}
fn default_scrollback() -> usize {
    10000
}
fn default_monitor_interval() -> u64 {
    2
}
fn default_monitor_history() -> usize {
    120
}
fn default_ai_base_url() -> String {
    "https://api.openai.com/v1".into()
}
fn default_ai_model() -> String {
    "gpt-4o-mini".into()
}
fn default_ai_temperature() -> f32 {
    0.7
}
fn default_ai_top_p() -> f32 {
    1.0
}
fn default_ai_max_tokens() -> u32 {
    128_000
}
fn default_ai_timeout() -> u64 {
    300
}
fn default_ai_max_tool_rounds() -> usize {
    100
}
fn default_ai_system_prompt() -> String {
    "你是一名专业的 Linux 服务器运维助手，正在通过 SSH 管理用户当前连接的服务器。\n请根据用户目标主动调用工具来检查或操作服务器；操作前先确认现状，操作后验证结果，准确性优先。\n执行命令后必须根据实际输出回答，不要编造未执行过的结果；删除、重启、停服、修改配置等危险操作请先向用户说明。\n回答使用简洁的中文和 Markdown。".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: AppTheme::Dark,
            color_scheme: default_scheme(),
            term_font_size: 14.0,
            ui_font_size: 14.0,
            scrollback: 10000,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            copy_on_select: false,
            right_click_paste: true,
            audible_bell: false,
            keepalive_secs: 30,
            auto_reconnect: true,
            monitor_interval_secs: 2,
            monitor_history: 120,
            sftp_show_hidden: false,
            confirm_close: true,
            confirm_delete: true,
            log_enabled_default: false,
            mono_font_path: String::new(),
            cjk_font_path: String::new(),
            show_sidebar: true,
            show_statusbar: true,
            download_dir: String::new(),
            auto_connect: String::new(),
            collapsed_groups: Vec::new(),
            local_group_collapsed: true,
            sidebar_collapsed: false,
            ai_base_url: default_ai_base_url(),
            ai_api_key_enc: None,
            ai_model: default_ai_model(),
            ai_temperature: default_ai_temperature(),
            ai_top_p: default_ai_top_p(),
            ai_max_tokens: default_ai_max_tokens(),
            ai_timeout_secs: default_ai_timeout(),
            ai_max_tool_rounds: default_ai_max_tool_rounds(),
            ai_system_prompt: default_ai_system_prompt(),
            ai_confirm_tools: true,
            ai_enable_tools: true,
        }
    }
}

/// 已知主机密钥
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownHost {
    /// 公钥算法名
    pub key_type: String,
    /// base64 公钥 blob
    pub key_blob: String,
    /// SHA256 指纹（base64 无填充）
    pub fingerprint: String,
    pub added_at: String,
}
