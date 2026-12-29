//! 会话标签页：整合终端、SSH/本地 PTY、SFTP、监控。

use crate::config::ConnectionProfile;
use crate::local_pty::LocalPty;
use crate::monitor::{spawn_monitor, MonitorCollector};
use crate::session_log::SessionLog;
use crate::sftp::transfer::TransferManager;
use crate::sftp::{self, FileEntry, SftpRef};
use crate::ssh::{self, SessionEvent, SessionHandle, SessionState};
use crate::term::view::{TerminalView, ViewConfig, ViewOutput};
use crate::term::{colors, Terminal};
use crate::ui::ai_chat::AiChatState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// 标签页类型
pub enum TabKind {
    Ssh {
        profile: ConnectionProfile,
        session: Arc<SessionHandle>,
        state: SessionState,
        sftp: Option<SftpRef>,
        sftp_error: Option<String>,
        monitor: Option<Arc<tokio::sync::Mutex<MonitorCollector>>>,
        monitor_stop: Arc<AtomicBool>,
        monitor_task: Option<tokio::task::JoinHandle<()>>,
        /// 待回复的认证提示
        auth_prompt: Option<crate::ssh::AuthPrompt>,
        /// 待回复的主机密钥确认
        hostkey_prompt: Option<HostKeyPrompt>,
        /// 隧道状态
        tunnel_states: std::collections::HashMap<String, TunnelState>,
    },
    Local {
        pty: Arc<LocalPty>,
        shell_name: String,
    },
}

pub struct HostKeyPrompt {
    pub info: crate::ssh::HostKeyInfo,
    pub known: Option<crate::ssh::HostKeyInfo>,
    pub reply: Option<tokio::sync::oneshot::Sender<bool>>,
}

#[derive(Clone, Default)]
pub struct TunnelState {
    pub running: bool,
    pub error: Option<String>,
    pub actual_port: Option<u16>,
}

/// SFTP 面板状态
pub struct SftpPanel {
    pub remote_path: String,
    pub remote_entries: Vec<FileEntry>,
    pub remote_selected: Vec<usize>,
    pub remote_loading: bool,
    pub remote_error: Option<String>,
    pub local_path: String,
    pub local_entries: Vec<FileEntry>,
    pub local_selected: Vec<usize>,
    pub local_error: Option<String>,
    pub show_hidden: bool,
    /// 路径编辑
    pub editing_remote_path: Option<String>,
    pub editing_local_path: Option<String>,
    /// 排序
    pub sort_col: usize,
    pub sort_asc: bool,
    /// 远程目录树
    pub tree: RemoteTree,
    /// 是否显示本地栏（Java 版默认只显示远程树+列表）
    pub show_local: bool,
    /// 目录大小计算结果（按路径缓存；大小列的「计算」可点击触发）。
    /// 本地目录的 key 加 `local:` 前缀，避免与远程路径撞 key。
    pub dir_sizes: std::collections::HashMap<String, DirSizeState>,
    /// 待收取的目录大小异步结果：(key, 接收端)
    pub pending_dir_sizes: Vec<(String, std::sync::mpsc::Receiver<anyhow::Result<u64>>)>,
}

/// 目录大小计算状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirSizeState {
    /// 计算中
    Calculating,
    /// 计算完成（字节数）
    Done(u64),
    /// 计算失败
    Failed,
}

/// 本地目录在 dir_sizes 中的 key 前缀（与远程路径区分）
pub const LOCAL_DIR_SIZE_PREFIX: &str = "local:";

/// 远程目录树节点
pub struct TreeNode {
    pub path: String,
    pub name: String,
    pub expanded: bool,
    pub loaded: bool,
    pub loading: bool,
    pub children: Vec<TreeNode>,
    pub rx: Option<std::sync::mpsc::Receiver<anyhow::Result<Vec<FileEntry>>>>,
}

/// 远程目录树状态
pub struct RemoteTree {
    pub root: TreeNode,
    /// 树栏宽度
    pub width: f32,
}

impl Default for RemoteTree {
    fn default() -> Self {
        Self {
            root: TreeNode {
                path: "/".into(),
                name: "/".into(),
                expanded: true,
                loaded: false,
                loading: false,
                children: Vec::new(),
                rx: None,
            },
            width: 210.0,
        }
    }
}

impl Default for SftpPanel {
    fn default() -> Self {
        let local_path = dirs::home_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".into());
        Self {
            remote_path: "/".into(),
            remote_entries: Vec::new(),
            remote_selected: Vec::new(),
            remote_loading: false,
            remote_error: None,
            local_path,
            local_entries: Vec::new(),
            local_selected: Vec::new(),
            local_error: None,
            show_hidden: false,
            editing_remote_path: None,
            editing_local_path: None,
            sort_col: 0,
            sort_asc: true,
            tree: RemoteTree::default(),
            show_local: false,
            dir_sizes: std::collections::HashMap::new(),
            pending_dir_sizes: Vec::new(),
        }
    }
}

/// 一个标签页
pub struct Tab {
    pub id: u64,
    pub title: String,
    pub kind: TabKind,
    pub terminal: Terminal,
    pub view: TerminalView,
    /// AI 助手窗口是否展开
    pub ai_open: bool,
    pub ai_chat: AiChatState,
    /// 底部 SFTP 面板是否展开
    pub sftp_open: bool,
    pub sftp: SftpPanel,
    /// 右侧监控是否展开
    pub monitor_open: bool,
    /// 传输管理器（共享 runtime）
    pub transfers: Option<Arc<TransferManager>>,
    /// 日志
    pub log_enabled: bool,
    /// 配色方案名
    pub scheme_name: String,
    pub font_size: f32,
    /// 状态栏消息
    pub status_msg: String,
    pub status_time: Instant,
    /// 最后活动时间（用于标签页提示）
    pub last_activity: Instant,
    /// 是否有新输出（非活动标签）
    pub has_activity: bool,
    /// 关闭确认
    pub confirm_close: bool,
    /// 监控 runtime（与 SSH 会话共享线程的 runtime handle）
    pub async_runtime: Option<tokio::runtime::Handle>,
    /// SFTP 自动刷新请求
    pub sftp_refresh_pending: bool,
    /// 编辑远程文件
    pub editing_file: Option<EditingFile>,
    /// 待保存的密码（UI 加密后写回 profile）
    pub pending_save_password: Option<String>,
    /// 待保存的主机密钥
    pub pending_known_host: Option<(String, String, String, String)>,
    /// 待接收的远程 home 路径
    pub pending_home: Option<std::sync::mpsc::Receiver<String>>,
    /// 本地进程退出已提示
    pub local_exited_notified: bool,
    /// 当前对话框
    pub dialog: Option<Dialog>,
    /// 待接收的远程目录列表
    pub pending_remote_list: Option<std::sync::mpsc::Receiver<anyhow::Result<Vec<FileEntry>>>>,
    /// 待接收的编辑文件内容
    pub pending_edit_load: Option<std::sync::mpsc::Receiver<anyhow::Result<Vec<u8>>>>,
    /// 监控面板子标签 0=进程 1=磁盘 2=网络
    pub monitor_tab: usize,
    /// kill pid 输入
    pub kill_pid: String,
    /// 监控栏宽度（可拖拽）
    pub monitor_width: f32,
    /// SFTP 栏高度（可拖拽）
    pub sftp_height: f32,
    /// 进程排序列 0=PID 1=用户 2=CPU 3=内存 4=RSS 5=命令
    pub proc_sort_col: usize,
    pub proc_sort_asc: bool,
    /// 网络监听表排序列 0=PID 1=名称 2=监听IP 3=端口 4=IP数 5=连接数 6=上传 7=下载
    pub listen_sort_col: usize,
    pub listen_sort_asc: bool,
    /// 网络子页：0=监听 1=网卡
    pub net_sub_tab: usize,
    /// 选中的监听行 (pid, port)，选中后下方显示连接明细
    pub listen_selected: Option<(u32, u16)>,
    /// 连接明细排序列 0=位置 1=IP 2=端口 3=上传 4=下载
    pub conn_sort_col: usize,
    pub conn_sort_asc: bool,
    /// 监听表占监控列表区的比例（其余给明细）
    pub listen_split: f32,
    /// 双击查看的进程详情
    pub proc_detail: Option<ProcDetail>,
    /// 上次监控快照（try_lock 失败时复用，防闪烁）
    pub monitor_cache: Option<MonitorSnapshot>,
    /// 认证提示的输入缓冲。
    /// 必须跨帧保留 —— 之前是在 render 里 `let mut password = String::new()`，
    /// 每帧重建成空串，导致输入的文字下一帧就被清空（表现为「输不了密码」）。
    pub auth_input: String,
    /// 键盘交互认证各提示的输入缓冲
    pub auth_responses: Vec<String>,
    /// 认证提示里「保存密码」勾选状态（同样必须跨帧保留）
    pub auth_save: bool,
}

/// 进程详情（双击进程后异步采集）
pub struct ProcDetail {
    pub pid: u32,
    pub command: String,
    pub user: String,
    pub loading: bool,
    pub text: String,
    pub error: Option<String>,
    pub rx: Option<std::sync::mpsc::Receiver<anyhow::Result<String>>>,
}

/// 监控面板渲染快照
#[derive(Clone, Default)]
pub struct MonitorSnapshot {
    pub samples: Vec<crate::monitor::MonitorSample>,
    pub processes: Vec<crate::monitor::ProcessInfo>,
    pub disks: Vec<crate::monitor::DiskInfo>,
    pub interfaces: Vec<crate::monitor::NetInterface>,
    pub listeners: Vec<crate::monitor::net_listen::ListenEntry>,
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub cpu_model: String,
    pub cores: usize,
    pub temps: Vec<crate::monitor::TempSensor>,
    pub error: Option<String>,
}

/// SFTP 操作对话框
pub enum Dialog {
    Mkdir { name: String },
    Rename { path: String, new_name: String },
    Delete { entries: Vec<FileEntry> },
    Chmod { path: String, mode: String },
}

pub struct EditingFile {
    pub path: String,
    pub content: String,
    pub original: String,
    pub loading: bool,
    pub saving: bool,
    /// Ctrl+F 搜索状态
    pub search: FileSearch,
}

/// 文件编辑器 Ctrl+F 搜索状态
#[derive(Clone, Default)]
pub struct FileSearch {
    /// 搜索栏是否显示
    pub open: bool,
    pub query: String,
    /// 是否区分大小写
    pub case_sensitive: bool,
    /// 所有匹配：(起始字符索引, 结束字符索引)，升序不重叠
    pub matches: Vec<(usize, usize)>,
    /// 当前匹配下标
    pub current: usize,
    /// 上次搜索使用的 query（与当前 query 不同则需重搜）
    pub searched_query: String,
    /// 内容自上次搜索后有改动
    pub content_dirty: bool,
    /// 本帧需要给搜索输入框焦点（搜索栏刚打开时置位）
    pub focus_input: bool,
    /// 本帧需要跳转到当前匹配（搜索动作置位，TextEdit 渲染后消费）
    pub goto_pending: bool,
}

impl EditingFile {
    /// 按当前 query/内容重新搜索（current 归零）
    pub fn rescan(&mut self) {
        let q = self.search.query.clone();
        let cs = self.search.case_sensitive;
        self.search.matches = find_matches(&self.content, &q, cs);
        self.search.searched_query = q;
        self.search.current = 0;
        self.search.content_dirty = false;
    }
}

/// 在 `content` 中查找 `query` 的全部匹配，返回 (起始字符索引, 结束字符索引) 列表。
///
/// - `case_sensitive` 为 false 时忽略大小写；
/// - 不重叠匹配（命中后跳过整个匹配）；
/// - 最多返回 20000 个；
/// - 索引是**字符**索引（egui 的 CCursor 按字符计），不是字节索引。
pub fn find_matches(content: &str, query: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    const MAX_MATCHES: usize = 20_000;
    if query.is_empty() || content.is_empty() {
        return Vec::new();
    }
    let (haystack, needle) = if case_sensitive {
        (std::borrow::Cow::Borrowed(content), std::borrow::Cow::Borrowed(query))
    } else {
        (std::borrow::Cow::Owned(content.to_lowercase()), std::borrow::Cow::Owned(query.to_lowercase()))
    };
    if haystack.len() != content.len() {
        // 小写化改变了字节长度（罕见 Unicode，如 'İ'）：退回逐字符比较，保证索引正确
        return find_matches_charwise(content, query, case_sensitive, MAX_MATCHES);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > hb.len() {
        return Vec::new();
    }
    // 字节级扫描（UTF-8 下合法 needle 只会命中字符边界，见函数注释）
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + nb.len() <= hb.len() && spans.len() < MAX_MATCHES {
        if &hb[i..i + nb.len()] == nb {
            spans.push((i, i + nb.len()));
            i += nb.len();
        } else {
            i += 1;
        }
    }
    // 字节偏移 → 字符索引（一次遍历）
    let mut result: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    let mut si = 0;
    let mut ci = 0;
    let mut cur: Option<(usize, usize)> = None; // (起始字符索引, 结束字节)
    for (b, _) in content.char_indices() {
        if let Some((sc, end_byte)) = cur {
            if b >= end_byte {
                result.push((sc, ci));
                cur = None;
            }
        }
        if cur.is_none() && si < spans.len() && spans[si].0 == b {
            cur = Some((ci, spans[si].1));
            si += 1;
        }
        ci += 1;
    }
    if let Some((sc, _)) = cur {
        result.push((sc, ci));
    }
    result
}

/// 逐字符比较的兜底实现（大小写折叠按单字符近似，索引保持准确）
fn find_matches_charwise(content: &str, query: &str, case_sensitive: bool, max: usize) -> Vec<(usize, usize)> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let qchars: Vec<char> = if case_sensitive {
        query.chars().collect()
    } else {
        query.chars().map(fold).collect()
    };
    if qchars.is_empty() {
        return Vec::new();
    }
    let cchars: Vec<char> = if case_sensitive {
        content.chars().collect()
    } else {
        content.chars().map(fold).collect()
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i + qchars.len() <= cchars.len() && out.len() < max {
        if cchars[i..i + qchars.len()] == qchars[..] {
            out.push((i, i + qchars.len()));
            i += qchars.len();
        } else {
            i += 1;
        }
    }
    out
}

impl Tab {
    pub fn new_ssh(
        id: u64,
        profile: ConnectionProfile,
        password: Option<String>,
        key_passphrase: Option<String>,
        known: Option<crate::config::KnownHost>,
        settings: &crate::config::Settings,
        log_dir: std::path::PathBuf,
    ) -> Self {
        let session = Arc::new(ssh::spawn_session(profile.clone(), password, key_passphrase, known));
        let scheme_name = profile.color_scheme.clone().unwrap_or_else(|| settings.color_scheme.clone());
        let font_size = profile.font_size.unwrap_or(settings.term_font_size);
        let charset = profile.charset.clone();
        let mut terminal = Terminal::new(80, 24, settings.scrollback, &charset);
        if profile.log_enabled || settings.log_enabled_default {
            let log = SessionLog::new(log_dir, &profile.display_title());
            terminal.log = Some(Arc::new(std::sync::Mutex::new(log)));
        }
        let title = profile.display_title();
        Self {
            id,
            title,
            kind: TabKind::Ssh {
                profile,
                session,
                state: SessionState::Connecting,
                sftp: None,
                sftp_error: None,
                monitor: None,
                monitor_stop: Arc::new(AtomicBool::new(false)),
                monitor_task: None,
                auth_prompt: None,
                hostkey_prompt: None,
                tunnel_states: std::collections::HashMap::new(),
            },
            terminal,
            view: TerminalView::default(),
            ai_open: false,
            ai_chat: AiChatState::default(),
            sftp_open: false,
            sftp: SftpPanel { show_hidden: settings.sftp_show_hidden, ..Default::default() },
            monitor_open: false,
            transfers: None,
            log_enabled: settings.log_enabled_default,
            scheme_name,
            font_size,
            status_msg: String::new(),
            status_time: Instant::now(),
            last_activity: Instant::now(),
            has_activity: false,
            confirm_close: false,
            async_runtime: None,
            sftp_refresh_pending: false,
            editing_file: None,
            pending_save_password: None,
            pending_known_host: None,
            pending_home: None,
            local_exited_notified: false,
            dialog: None,
            pending_remote_list: None,
            pending_edit_load: None,
            monitor_tab: 0,
            kill_pid: String::new(),
            monitor_width: 380.0,
            sftp_height: 260.0,
            proc_sort_col: 2,
            proc_sort_asc: false,
            listen_sort_col: 3,
            listen_sort_asc: true,
            net_sub_tab: 0,
            listen_selected: None,
            conn_sort_col: 2,
            conn_sort_asc: true,
            listen_split: 0.55,
            proc_detail: None,
            monitor_cache: None,
            auth_input: String::new(),
            auth_responses: Vec::new(),
            auth_save: false,
        }
    }

    pub fn new_local(id: u64, shell_cmd: Option<&str>, shell_name: &str, settings: &crate::config::Settings) -> anyhow::Result<Self> {
        let pty = Arc::new(LocalPty::spawn(shell_cmd, 80, 24, None)?);
        let mut terminal = Terminal::new(80, 24, settings.scrollback, "utf-8");
        terminal.term.is_focused = true;
        Ok(Self {
            id,
            title: shell_name.to_string(),
            kind: TabKind::Local { pty, shell_name: shell_name.to_string() },
            terminal,
            view: TerminalView::default(),
            ai_open: false,
            ai_chat: AiChatState::default(),
            sftp_open: false,
            sftp: SftpPanel::default(),
            monitor_open: false,
            transfers: None,
            log_enabled: false,
            scheme_name: settings.color_scheme.clone(),
            font_size: settings.term_font_size,
            status_msg: String::new(),
            status_time: Instant::now(),
            last_activity: Instant::now(),
            has_activity: false,
            confirm_close: false,
            async_runtime: None,
            sftp_refresh_pending: false,
            editing_file: None,
            pending_save_password: None,
            pending_known_host: None,
            pending_home: None,
            local_exited_notified: false,
            dialog: None,
            pending_remote_list: None,
            pending_edit_load: None,
            monitor_tab: 0,
            kill_pid: String::new(),
            monitor_width: 380.0,
            sftp_height: 260.0,
            proc_sort_col: 2,
            proc_sort_asc: false,
            listen_sort_col: 3,
            listen_sort_asc: true,
            net_sub_tab: 0,
            listen_selected: None,
            conn_sort_col: 2,
            conn_sort_asc: true,
            listen_split: 0.55,
            proc_detail: None,
            monitor_cache: None,
            auth_input: String::new(),
            auth_responses: Vec::new(),
            auth_save: false,
        })
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self.kind, TabKind::Ssh { .. })
    }

    pub fn ssh_state(&self) -> Option<&SessionState> {
        match &self.kind {
            TabKind::Ssh { state, .. } => Some(state),
            _ => None,
        }
    }

    pub fn session(&self) -> Option<&Arc<SessionHandle>> {
        match &self.kind {
            TabKind::Ssh { session, .. } => Some(session),
            _ => None,
        }
    }

    pub fn profile(&self) -> Option<&ConnectionProfile> {
        match &self.kind {
            TabKind::Ssh { profile, .. } => Some(profile),
            _ => None,
        }
    }

    pub fn hostkey_prompt(&mut self) -> &mut Option<HostKeyPrompt> {
        match &mut self.kind {
            TabKind::Ssh { hostkey_prompt, .. } => hostkey_prompt,
            _ => unreachable!("hostkey_prompt on non-ssh tab"),
        }
    }

    pub fn auth_prompt(&mut self) -> &mut Option<crate::ssh::AuthPrompt> {
        match &mut self.kind {
            TabKind::Ssh { auth_prompt, .. } => auth_prompt,
            _ => unreachable!("auth_prompt on non-ssh tab"),
        }
    }

    /// 处理会话事件（每帧调用）
    pub fn pump_events(&mut self, active: bool, settings: &crate::config::Settings) {
        // 先取出会话句柄与待处理事件，避免与 self 其他字段的可变借用冲突
        let session = match &self.kind {
            TabKind::Ssh { session, .. } => session.clone(),
            TabKind::Local { pty, .. } => {
                let pty = pty.clone();
                while let Ok(data) = pty.output_rx.try_recv() {
                    self.terminal.feed(&data);
                    self.last_activity = Instant::now();
                    if !active {
                        self.has_activity = true;
                    }
                }
                if pty.is_exited() && !self.local_exited_notified {
                    self.local_exited_notified = true;
                    self.terminal.feed(b"\r\n\x1b[90m[\xe8\xbf\x9b\xe7\xa8\x8b\xe5\xb7\xb2\xe9\x80\x80\xe5\x87\xba]\x1b[0m\r\n");
                }
                return;
            }
        };
        let mut events = Vec::new();
        while let Ok(ev) = session.event_rx.try_recv() {
            events.push(ev);
        }
        for ev in events {
            match ev {
                SessionEvent::State(s) => {
                    // 认证失败等已经给出了明确原因；随后释放句柄触发的
                    // Disconnected("连接错误: Disconnected") 不该把它覆盖掉
                    let keep_failed = matches!(&s, SessionState::Disconnected(_))
                        && matches!(self.ssh_state(), Some(SessionState::Failed(_)));
                    if keep_failed {
                        continue;
                    }
                    let connected = s.is_connected();
                    let label = s.label();
                    if let TabKind::Ssh { state, .. } = &mut self.kind {
                        *state = s;
                    }
                    self.set_status(label);
                    // 连接成功后启动监控
                    if connected {
                        let monitor_enabled = self.profile().map(|p| p.monitor_enabled).unwrap_or(false);
                        if monitor_enabled {
                            if let TabKind::Ssh { monitor, monitor_stop, monitor_task, .. } = &mut self.kind {
                                if monitor.is_none() {
                                    let collector = Arc::new(tokio::sync::Mutex::new(MonitorCollector::new(settings.monitor_history)));
                                    *monitor = Some(collector.clone());
                                    if let Some(rt) = &self.async_runtime {
                                        let stop = monitor_stop.clone();
                                        let sess = session.clone();
                                        let interval = settings.monitor_interval_secs;
                                        let task = spawn_monitor(rt, sess, collector, interval, stop);
                                        *monitor_task = Some(task);
                                    }
                                }
                            }
                        }
                    }
                }
                SessionEvent::Output(data) => {
                    self.terminal.feed(&data);
                    self.last_activity = Instant::now();
                    if !active {
                        self.has_activity = true;
                    }
                }
                SessionEvent::Title(t) => {
                    self.terminal.title = Some(t);
                }
                SessionEvent::SftpReady(s) => {
                    if let TabKind::Ssh { sftp, sftp_error, .. } = &mut self.kind {
                        *sftp = Some(s.clone());
                        *sftp_error = None;
                    }
                    self.sftp_refresh_pending = true;
                    // 初始化传输管理器
                    if self.transfers.is_none() {
                        if let Some(rt) = &self.async_runtime {
                            self.transfers = Some(Arc::new(TransferManager::new(rt.clone())));
                        }
                    }
                    // 初始化远程路径
                    if let Some(rt) = &self.async_runtime {
                        let sftp2 = s.clone();
                        let (tx, rx) = std::sync::mpsc::channel();
                        rt.spawn(async move {
                            let home = sftp::remote_home(&sftp2).await;
                            let _ = tx.send(home);
                        });
                        self.pending_home = Some(rx);
                    }
                }
                SessionEvent::SftpError(e) => {
                    if let TabKind::Ssh { sftp_error, .. } = &mut self.kind {
                        *sftp_error = Some(e);
                    }
                }
                SessionEvent::HostKeyVerify { info, known, reply } => {
                    *self.hostkey_prompt() = Some(HostKeyPrompt { info, known, reply: Some(reply) });
                }
                SessionEvent::HostKeyAccepted { host, key_type, key_blob, fingerprint } => {
                    self.pending_known_host = Some((host, key_type, key_blob, fingerprint));
                }
                SessionEvent::AuthPrompt(p) => {
                    *self.auth_prompt() = Some(p);
                    // 新提示（例如密码输错后重试）要清掉上一次的输入
                    self.auth_input.clear();
                    self.auth_responses.clear();
                    self.auth_save = false;
                }
                SessionEvent::TunnelState { id, running, error, actual_port } => {
                    if let TabKind::Ssh { tunnel_states, .. } = &mut self.kind {
                        tunnel_states.insert(id, TunnelState { running, error, actual_port });
                    }
                }
                SessionEvent::Log(msg) => {
                    self.set_status(msg);
                }
                SessionEvent::SavePassword(p) => {
                    self.pending_save_password = Some(p);
                }
                SessionEvent::ExecResult { .. } => {}
                SessionEvent::Closed => {
                    if let TabKind::Ssh { state, .. } = &mut self.kind {
                        *state = SessionState::Disconnected("会话结束".into());
                    }
                }
            }
        }
    }

    pub fn set_status(&mut self, msg: String) {
        self.status_msg = msg;
        self.status_time = Instant::now();
    }

    /// 渲染终端区域，返回输出
    pub fn render_terminal(&mut self, ui: &mut egui::Ui, settings: &crate::config::Settings, active: bool) -> ViewOutput {
        let scheme = colors::by_name(&self.scheme_name);
        let cfg = ViewConfig {
            font_size: self.font_size,
            scheme,
            cursor_blink: settings.cursor_blink,
            cursor_style: settings.cursor_style,
            copy_on_select: settings.copy_on_select,
            right_click_paste: settings.right_click_paste,
        };
        let out = self.view.show(ui, &mut self.terminal, &cfg, active);

        // 写入 PTY
        if !out.write.is_empty() {
            match &self.kind {
                TabKind::Ssh { session, .. } => {
                    session.send(crate::ssh::SessionCmd::Input(out.write.clone()));
                }
                TabKind::Local { pty, .. } => {
                    pty.write(&out.write);
                }
            }
        }
        // resize
        if let Some((cols, rows)) = out.resize {
            match &self.kind {
                TabKind::Ssh { session, .. } => {
                    session.send(crate::ssh::SessionCmd::Resize { cols: cols as u32, rows: rows as u32 });
                }
                TabKind::Local { pty, .. } => {
                    pty.resize(cols as u16, rows as u16);
                }
            }
        }
        if let Some(url) = &out.open_url {
            let _ = open::that(url);
        }
        out
    }

    /// 发送输入文本（命令片段等）
    pub fn send_text(&mut self, text: &str, with_enter: bool) {
        let mut data = text.as_bytes().to_vec();
        if with_enter {
            data.push(b'\r');
        }
        match &self.kind {
            TabKind::Ssh { session, .. } => session.send(crate::ssh::SessionCmd::Input(data)),
            TabKind::Local { pty, .. } => pty.write(&data),
        }
    }

    pub fn disconnect(&mut self) {
        self.ai_chat.cancel_running();
        match &mut self.kind {
            TabKind::Ssh { session, monitor_stop, monitor_task, .. } => {
                monitor_stop.store(true, Ordering::SeqCst);
                if let Some(t) = monitor_task.take() {
                    t.abort();
                }
                session.send(crate::ssh::SessionCmd::Disconnect);
            }
            TabKind::Local { pty, .. } => pty.kill(),
        }
    }

    pub fn reconnect(&mut self) {
        if let TabKind::Ssh { session, state, monitor_stop, monitor_task, monitor, .. } = &mut self.kind {
            monitor_stop.store(true, Ordering::SeqCst);
            if let Some(t) = monitor_task.take() {
                t.abort();
            }
            *monitor = None;
            monitor_stop.store(false, Ordering::SeqCst);
            *state = SessionState::Connecting;
            session.send(crate::ssh::SessionCmd::Reconnect);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_matches_basic_case_insensitive() {
        let m = find_matches("Hello World hello", "hello", false);
        // 字符索引：H=0..5（Hello），第 12 位 hello
        assert_eq!(m, vec![(0, 5), (12, 17)]);
    }

    #[test]
    fn find_matches_case_sensitive() {
        let m = find_matches("Hello World hello", "hello", true);
        assert_eq!(m, vec![(12, 17)]);
    }

    #[test]
    fn find_matches_empty_query() {
        assert!(find_matches("abc", "", false).is_empty());
        assert!(find_matches("", "abc", false).is_empty());
    }

    #[test]
    fn find_matches_no_match() {
        assert!(find_matches("abc", "xyz", false).is_empty());
        assert!(find_matches("ab", "abc", false).is_empty());
    }

    #[test]
    fn find_matches_non_overlapping() {
        // "aaa" 中找 "aa"：不重叠 → 只有 (0,2)
        let m = find_matches("aaa", "aa", false);
        assert_eq!(m, vec![(0, 2)]);
    }

    #[test]
    fn find_matches_utf8_char_indices() {
        // 中文/emoji：返回的必须是字符索引而非字节索引
        let content = "中文abc🎉中文";
        let m = find_matches(content, "中文", false);
        // "中文" 出现在字符索引 0 和 6（中=0,文=1,a=2,b=3,c=4,🎉=5,中=6,文=7）
        assert_eq!(m, vec![(0, 2), (6, 8)]);
    }

    #[test]
    fn find_matches_at_end() {
        let m = find_matches("abcabc", "abc", false);
        assert_eq!(m, vec![(0, 3), (3, 6)]);
    }

    #[test]
    fn rescan_updates_matches_and_resets_current() {
        let mut ef = EditingFile {
            path: "/tmp/x.txt".into(),
            content: "foo foo".into(),
            original: "foo foo".into(),
            loading: false,
            saving: false,
            search: FileSearch::default(),
        };
        ef.search.query = "foo".into();
        ef.rescan();
        assert_eq!(ef.search.matches.len(), 2);
        assert_eq!(ef.search.current, 0);
        assert!(!ef.search.content_dirty);
        assert_eq!(ef.search.searched_query, "foo");
    }
}
