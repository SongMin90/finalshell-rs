//! SSH 会话共享类型：UI ↔ 会话任务的消息协议。

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, oneshot};

/// 主机密钥信息（用于 TOFU 确认）
#[derive(Debug, Clone)]
pub struct HostKeyInfo {
    pub key_type: String,
    pub key_blob_b64: String,
    pub fingerprint: String,
}

/// 会话状态
#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    Connecting,
    Authenticating,
    Connected,
    Reconnecting,
    Disconnected(String),
    Failed(String),
}

impl SessionState {
    pub fn is_connected(&self) -> bool {
        matches!(self, SessionState::Connected)
    }
    pub fn label(&self) -> String {
        match self {
            SessionState::Connecting => "连接中…".into(),
            SessionState::Authenticating => "认证中…".into(),
            SessionState::Connected => "已连接".into(),
            SessionState::Reconnecting => "重连中…".into(),
            SessionState::Disconnected(r) => format!("已断开: {r}"),
            SessionState::Failed(e) => format!("失败: {e}"),
        }
    }
}

/// UI → 会话任务 的命令
pub enum SessionCmd {
    /// 终端输入
    Input(Vec<u8>),
    /// 终端尺寸变化
    Resize { cols: u32, rows: u32 },
    /// 执行命令（独立 exec 通道），结果通过 SessionEvent::ExecResult 返回
    Exec { id: u64, command: String, timeout_secs: u64 },
    /// 打开 SFTP 子系统
    OpenSftp,
    /// 启动隧道
    StartTunnel(crate::config::TunnelSpec),
    /// 停止隧道
    StopTunnel(String),
    /// 主动断开
    Disconnect,
    /// 重连
    Reconnect,
    /// 回复主机密钥确认
    HostKeyReply(bool),
    /// 回复密码/口令提示
    AuthReply { password: String, save: bool },
    /// 回复 keyboard-interactive
    KeyboardInteractiveReply(Vec<String>),
    /// 取消认证提示
    AuthCancel,
}

/// 认证提示请求
#[derive(Debug)]
pub struct AuthPrompt {
    pub kind: AuthPromptKind,
    pub message: String,
    /// keyboard-interactive 的多个 prompt
    pub prompts: Vec<(String, bool)>,
    pub reply: Option<oneshot::Sender<AuthResponse>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuthPromptKind {
    Password,
    KeyPassphrase,
    KeyboardInteractive,
}

#[derive(Debug, Clone)]
pub enum AuthResponse {
    Password(String, bool),
    KeyboardInteractive(Vec<String>),
    Cancel,
}

/// 会话任务 → UI 的事件
pub enum SessionEvent {
    State(SessionState),
    /// 终端输出（原始字节）
    Output(Vec<u8>),
    /// 终端标题
    Title(String),
    /// exec 结果
    ExecResult { id: u64, stdout: String, stderr: String, exit_code: Option<u32> },
    /// SFTP 就绪
    SftpReady(Arc<russh_sftp::client::SftpSession>),
    SftpError(String),
    /// 主机密钥确认请求
    HostKeyVerify { info: HostKeyInfo, known: Option<HostKeyInfo>, reply: oneshot::Sender<bool> },
    /// 主机密钥已接受（UI 保存到 known_hosts）
    HostKeyAccepted { host: String, key_type: String, key_blob: String, fingerprint: String },
    /// 认证提示
    AuthPrompt(AuthPrompt),
    /// 隧道状态
    TunnelState { id: String, running: bool, error: Option<String>, actual_port: Option<u16> },
    /// 日志消息（显示在终端或状态栏）
    Log(String),
    /// 保存密码请求（UI 侧加密存储）
    SavePassword(String),
    /// 会话彻底结束
    Closed,
}

/// 共享的会话控制句柄
pub struct SessionHandle {
    pub cmd_tx: crossbeam_channel::Sender<SessionCmd>,
    pub event_rx: crossbeam_channel::Receiver<SessionEvent>,
    /// 用于 exec 的同步等待（监控等内部调用）
    pub exec_waiters: Arc<Mutex<HashMap<u64, oneshot::Sender<ExecOutcome>>>>,
    pub next_exec_id: Arc<std::sync::atomic::AtomicU64>,
}

#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<u32>,
}

impl SessionHandle {
    pub fn send(&self, cmd: SessionCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// 异步执行命令并等待结果（供监控/SFTP 辅助使用）。
    pub async fn exec_async(&self, command: &str, timeout_secs: u64) -> anyhow::Result<ExecOutcome> {
        let id = self.next_exec_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.exec_waiters.lock().await.insert(id, tx);
        self.send(SessionCmd::Exec { id, command: command.to_string(), timeout_secs });
        match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs + 5), rx).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => anyhow::bail!("exec 通道关闭"),
            Err(_) => {
                self.exec_waiters.lock().await.remove(&id);
                anyhow::bail!("exec 超时")
            }
        }
    }
}
