//! AI 对话窗口：SSE 流式输出、Markdown 渲染、工具调用卡片、历史会话。

use super::ai_markdown::render_markdown;
use super::tab::{Tab, TabKind};
use crate::ai::{AiConfig, AiEvent, AiStore, ChatMessage, ToolCall};
use crate::config::Settings;
use crossbeam_channel::Receiver;
use egui::{Color32, RichText};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct StreamingTool {
    pub index: usize,
    pub id: String,
    pub name: String,
}

pub struct PendingToolConfirm {
    pub name: String,
    pub arguments: String,
    pub reply: Option<tokio::sync::oneshot::Sender<bool>>,
}

pub struct AiChatState {
    pub history_initialized: bool,
    pub current_session_id: Option<String>,
    pub input: String,
    pub running: bool,
    pub rx: Option<Receiver<AiEvent>>,
    pub task: Option<tokio::task::JoinHandle<()>>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub streaming_content: String,
    pub streaming_reasoning: String,
    pub streaming_tools: Vec<StreamingTool>,
    pub pending_confirm: Option<PendingToolConfirm>,
    pub error: Option<String>,
    /// 本轮发送时消息长度（取消时回滚到该位置，保留用户消息）
    pub run_keep_len: usize,
}

impl Default for AiChatState {
    fn default() -> Self {
        Self {
            history_initialized: false,
            current_session_id: None,
            input: String::new(),
            running: false,
            rx: None,
            task: None,
            cancel: None,
            streaming_content: String::new(),
            streaming_reasoning: String::new(),
            streaming_tools: Vec::new(),
            pending_confirm: None,
            error: None,
            run_keep_len: 0,
        }
    }
}

impl AiChatState {
    pub fn cancel_running(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::SeqCst);
        }
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.rx = None;
        self.running = false;
        self.pending_confirm = None;
        self.streaming_content.clear();
        self.streaming_reasoning.clear();
        self.streaming_tools.clear();
    }
}

enum AiAction {
    OpenSettings,
    NewSession,
    Select(String),
    Delete(String),
    Send,
    Stop,
    Confirm(bool),
}

/// 处理后台 AI 事件（App::pump_tabs 每帧调用）
pub fn handle_event(
    chat: &mut AiChatState,
    store: &mut AiStore,
    ev: AiEvent,
    ai_dirty: &mut bool,
) {
    match ev {
        AiEvent::RoundStart => {
            chat.streaming_content.clear();
            chat.streaming_reasoning.clear();
            chat.streaming_tools.clear();
        }
        AiEvent::ContentDelta(s) => chat.streaming_content.push_str(&s),
        AiEvent::ReasoningDelta(s) => chat.streaming_reasoning.push_str(&s),
        AiEvent::ToolCallDelta { index, id, name } => {
            if let Some(t) = chat.streaming_tools.iter_mut().find(|t| t.index == index) {
                if !id.is_empty() {
                    t.id = id;
                }
                if !name.is_empty() {
                    t.name = name;
                }
            } else {
                chat.streaming_tools.push(StreamingTool { index, id, name });
            }
            chat.streaming_tools.sort_by_key(|t| t.index);
        }
        AiEvent::RoundMessage(msg) => {
            if let Some(sid) = chat.current_session_id.clone() {
                if let Some(sess) = store.get_mut(&sid) {
                    sess.messages.push(msg);
                    sess.updated_at = chrono::Local::now().to_rfc3339();
                    *ai_dirty = true;
                }
            }
            chat.streaming_content.clear();
            chat.streaming_reasoning.clear();
            chat.streaming_tools.clear();
        }
        AiEvent::ToolResult {
            tool_call_id,
            name,
            arguments,
            content,
            success,
        } => {
            if let Some(sid) = chat.current_session_id.clone() {
                if let Some(sess) = store.get_mut(&sid) {
                    sess.messages.push(ChatMessage::Tool {
                        tool_call_id,
                        name,
                        arguments,
                        content,
                        success,
                    });
                    sess.updated_at = chrono::Local::now().to_rfc3339();
                    *ai_dirty = true;
                }
            }
        }
        AiEvent::ConfirmTool {
            tool_call_id: _,
            name,
            arguments,
            reply,
        } => {
            chat.pending_confirm = Some(PendingToolConfirm {
                name,
                arguments,
                reply: Some(reply),
            });
        }
        AiEvent::Done => {
            chat.running = false;
            chat.rx = None;
            chat.task = None;
            chat.cancel = None;
            chat.pending_confirm = None;
            chat.streaming_content.clear();
            chat.streaming_reasoning.clear();
            chat.streaming_tools.clear();
            if let Some(sid) = chat.current_session_id.clone() {
                if let Some(sess) = store.get_mut(&sid) {
                    sess.updated_at = chrono::Local::now().to_rfc3339();
                    *ai_dirty = true;
                }
            }
        }
        AiEvent::Error(e) => {
            chat.running = false;
            chat.rx = None;
            chat.task = None;
            chat.cancel = None;
            chat.pending_confirm = None;
            chat.streaming_content.clear();
            chat.streaming_reasoning.clear();
            chat.streaming_tools.clear();
            chat.error = Some(e);
        }
    }
}

/// 渲染某个标签页的 AI 窗口（由 App 调用）。返回是否需要打开 AI 设置。
pub fn show(
    ctx: &egui::Context,
    tab: &mut Tab,
    store: &mut AiStore,
    settings: &Settings,
    api_key: &str,
    ai_dirty: &mut bool,
    request_settings: &mut bool,
) {
    if !tab.ai_open {
        return;
    }
    let Some(profile) = tab.profile().cloned() else {
        return;
    };
    let conn_id = profile.id.clone();
    let conn_name = profile.display_title();
    let connected = tab.ssh_state().map(|s| s.is_connected()).unwrap_or(false);

    if !tab.ai_chat.history_initialized || !session_belongs(store, &tab.ai_chat, &conn_id) {
        tab.ai_chat.history_initialized = true;
        let valid = tab
            .ai_chat
            .current_session_id
            .as_ref()
            .and_then(|id| store.get(id))
            .map(|s| s.connection_id == conn_id)
            .unwrap_or(false);
        if !valid {
            let latest = store.sessions_for(&conn_id).first().map(|s| s.id.clone());
            tab.ai_chat.current_session_id = latest;
        }
    }

    let (open, actions) = render_window(
        ctx,
        tab.id,
        &conn_id,
        &conn_name,
        connected,
        &mut tab.ai_chat,
        store,
        settings,
        tab.ai_open,
    );
    tab.ai_open = open;

    let profile_desc = format!(
        "{}（{}@{}:{}）",
        conn_name, profile.username, profile.host, profile.port
    );

    for action in actions {
        match action {
            AiAction::OpenSettings => *request_settings = true,
            AiAction::NewSession => {
                if !tab.ai_chat.running {
                    let id = store.create_session(&conn_id, &conn_name);
                    tab.ai_chat.current_session_id = Some(id);
                    tab.ai_chat.error = None;
                    tab.ai_chat.streaming_content.clear();
                    tab.ai_chat.streaming_reasoning.clear();
                    tab.ai_chat.streaming_tools.clear();
                    *ai_dirty = true;
                }
            }
            AiAction::Select(id) => {
                if !tab.ai_chat.running {
                    tab.ai_chat.current_session_id = Some(id);
                    tab.ai_chat.error = None;
                    tab.ai_chat.streaming_content.clear();
                    tab.ai_chat.streaming_reasoning.clear();
                    tab.ai_chat.streaming_tools.clear();
                }
            }
            AiAction::Delete(id) => {
                if !tab.ai_chat.running {
                    store.delete(&id);
                    if tab.ai_chat.current_session_id.as_deref() == Some(id.as_str()) {
                        tab.ai_chat.current_session_id =
                            store.sessions_for(&conn_id).first().map(|s| s.id.clone());
                    }
                    *ai_dirty = true;
                }
            }
            AiAction::Stop => {
                stop_generation(&mut tab.ai_chat, store, ai_dirty);
            }
            AiAction::Confirm(allow) => {
                if let Some(pc) = tab.ai_chat.pending_confirm.take() {
                    if let Some(reply) = pc.reply {
                        let _ = reply.send(allow);
                    }
                }
            }
            AiAction::Send => {
                start_send(
                    tab,
                    store,
                    settings,
                    api_key,
                    &conn_id,
                    &conn_name,
                    &profile_desc,
                    ai_dirty,
                );
            }
        }
    }
}

fn session_belongs(store: &AiStore, chat: &AiChatState, conn_id: &str) -> bool {
    chat.current_session_id
        .as_ref()
        .and_then(|id| store.get(id))
        .map(|s| s.connection_id == conn_id)
        .unwrap_or(false)
}

fn stop_generation(chat: &mut AiChatState, store: &mut AiStore, ai_dirty: &mut bool) {
    let keep_len = chat.run_keep_len;
    chat.cancel_running();
    if let Some(sid) = chat.current_session_id.clone() {
        if let Some(sess) = store.get_mut(&sid) {
            if sess.messages.len() > keep_len {
                sess.messages.truncate(keep_len);
            }
            sess.updated_at = chrono::Local::now().to_rfc3339();
            *ai_dirty = true;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_send(
    tab: &mut Tab,
    store: &mut AiStore,
    settings: &Settings,
    api_key: &str,
    conn_id: &str,
    conn_name: &str,
    profile_desc: &str,
    ai_dirty: &mut bool,
) {
    if tab.ai_chat.running {
        return;
    }
    let text = tab.ai_chat.input.trim().to_string();
    if text.is_empty() {
        return;
    }
    if settings.ai_base_url.trim().is_empty() || settings.ai_model.trim().is_empty() {
        tab.ai_chat.error = Some("请先在「AI 设置」中配置 API 地址与模型".into());
        return;
    }
    let sid = match &tab.ai_chat.current_session_id {
        Some(id)
            if store
                .get(id)
                .map(|s| s.connection_id == conn_id)
                .unwrap_or(false) =>
        {
            id.clone()
        }
        _ => {
            let id = store.create_session(conn_id, conn_name);
            tab.ai_chat.current_session_id = Some(id.clone());
            id
        }
    };

    let keep_len;
    {
        let Some(sess) = store.get_mut(&sid) else {
            return;
        };
        sess.messages.push(ChatMessage::User { content: text.clone() });
        if sess.title.trim().is_empty() || sess.title == "新会话" {
            sess.title = title_from_text(&text);
        }
        let now = chrono::Local::now().to_rfc3339();
        sess.updated_at = now;
        keep_len = sess.messages.len();
    }
    *ai_dirty = true;

    let history = store.get(&sid).map(|s| s.messages.clone()).unwrap_or_default();
    let Some(session) = tab.session().cloned() else {
        tab.ai_chat.error = Some("SSH 会话未就绪".into());
        return;
    };
    let sftp = match &tab.kind {
        TabKind::Ssh { sftp, .. } => sftp.clone(),
        _ => None,
    };
    let Some(rt) = tab.async_runtime.clone() else {
        tab.ai_chat.error = Some("异步运行时未就绪".into());
        return;
    };

    let cfg = AiConfig::from_settings(settings, api_key.to_string());
    let (tx, rx) = crossbeam_channel::unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    let tx2 = tx.clone();
    let cancel2 = cancel.clone();
    let desc = profile_desc.to_string();
    let task = rt.spawn(async move {
        crate::ai::agent::run_agent(cfg, session, sftp, desc, history, tx2, cancel2).await;
    });

    tab.ai_chat.rx = Some(rx);
    tab.ai_chat.task = Some(task);
    tab.ai_chat.cancel = Some(cancel);
    tab.ai_chat.running = true;
    tab.ai_chat.error = None;
    tab.ai_chat.input.clear();
    tab.ai_chat.streaming_content.clear();
    tab.ai_chat.streaming_reasoning.clear();
    tab.ai_chat.streaming_tools.clear();
    tab.ai_chat.pending_confirm = None;
    tab.ai_chat.run_keep_len = keep_len;
}

fn title_from_text(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut count = 0;
    for c in flat.chars() {
        if count >= 24 {
            out.push('…');
            break;
        }
        out.push(c);
        count += 1;
    }
    if out.is_empty() {
        "新会话".into()
    } else {
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn render_window(
    ctx: &egui::Context,
    tab_id: u64,
    conn_id: &str,
    conn_name: &str,
    connected: bool,
    chat: &mut AiChatState,
    store: &AiStore,
    settings: &Settings,
    open: bool,
) -> (bool, Vec<AiAction>) {
    let mut actions: Vec<AiAction> = Vec::new();
    let mut window_open = open;
    let title = format!("AI 助手 · {conn_name}");
    let sessions: Vec<(String, String, String, usize)> = store
        .sessions_for(conn_id)
        .into_iter()
        .map(|s| {
            (
                s.id.clone(),
                s.title.clone(),
                s.updated_at.clone(),
                s.messages.len(),
            )
        })
        .collect();

    // 默认居中显示，但不再使用 anchor（anchor 会锁定窗口位置）；
    // 允许用户拖动标题栏移动窗口，位置由 egui 记忆并按标签隔离。
    const DEFAULT_SIZE: egui::Vec2 = egui::vec2(820.0, 570.0);
    let default_pos = ctx.content_rect().center() - DEFAULT_SIZE / 2.0;

    egui::Window::new(title)
        .id(egui::Id::unique(("ai_window", tab_id)))
        .default_pos(default_pos)
        .open(&mut window_open)
        .collapsible(false)
        .resizable(true)
        .movable(true)
        .drag_area(egui::WindowDrag::TitleBar)
        .default_size(DEFAULT_SIZE)
        .min_width(640.0)
        .show(ctx, |ui| {
            ui.set_min_width(620.0);
            // ── 顶部工具行
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("模型: {}", settings.ai_model))
                        .small()
                        .color(Color32::from_gray(150)),
                );
                ui.separator();
                if connected {
                    ui.label(
                        RichText::new("● SSH 已连接")
                            .small()
                            .color(Color32::from_rgb(0x23, 0xd1, 0x8b)),
                    );
                } else {
                    ui.label(
                        RichText::new("● SSH 未连接（工具调用将失败）")
                            .small()
                            .color(Color32::from_rgb(0xe5, 0xc0, 0x7b)),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⚙ AI 设置").clicked() {
                        actions.push(AiAction::OpenSettings);
                    }
                    if chat.running {
                        if ui.small_button("■ 停止").clicked() {
                            actions.push(AiAction::Stop);
                        }
                    }
                    if ui
                        .add_enabled(!chat.running, egui::Button::new("＋ 新会话").small())
                        .clicked()
                    {
                        actions.push(AiAction::NewSession);
                    }
                });
            });
            ui.separator();

            let body_h = 420.0_f32;
            ui.horizontal_top(|ui| {
                // ── 左侧历史会话
                ui.allocate_ui_with_layout(
                    egui::vec2(170.0, body_h),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.label(RichText::new("历史会话").strong().small());
                        egui::ScrollArea::vertical()
                            .id_salt(("ai_history_scroll", tab_id))
                            .max_height(body_h - 24.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if sessions.is_empty() {
                                    ui.label(
                                        RichText::new("暂无历史\n发送消息后自动保存")
                                            .small()
                                            .color(Color32::from_gray(120)),
                                    );
                                }
                                for (id, title, updated, msg_count) in &sessions {
                                    let active = chat.current_session_id.as_deref() == Some(id.as_str());
                                    ui.horizontal(|ui| {
                                        let label = truncate_display(title, 11);
                                        let resp = ui
                                            .selectable_label(active, RichText::new(label).small())
                                            .on_hover_text(format!("{title}\n{msg_count} 条消息"));
                                        if resp.clicked() && !chat.running {
                                            actions.push(AiAction::Select(id.clone()));
                                        }
                                        if ui
                                            .add_enabled(
                                                !chat.running,
                                                egui::Button::new(RichText::new("✕").small()),
                                            )
                                            .on_hover_text("删除此会话")
                                            .clicked()
                                        {
                                            actions.push(AiAction::Delete(id.clone()));
                                        }
                                    });
                                    if let Some(t) = short_time(updated) {
                                        ui.label(
                                            RichText::new(t)
                                                .size(10.0)
                                                .color(Color32::from_gray(110)),
                                        );
                                    }
                                }
                            });
                    },
                );
                ui.separator();

                // ── 右侧聊天区
                let right_w = ui.available_width().max(300.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, body_h),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        let confirm_h = if chat.pending_confirm.is_some() { 86.0 } else { 0.0 };
                        let error_h = if chat.error.is_some() { 26.0 } else { 0.0 };
                        let input_h = 96.0;
                        let chat_h = (body_h - input_h - confirm_h - error_h).max(120.0);
                        let current_msgs: Option<&Vec<ChatMessage>> = chat
                            .current_session_id
                            .as_ref()
                            .and_then(|id| store.get(id))
                            .map(|s| &s.messages);
                        let scroll_salt = (
                            "ai_msgs_scroll",
                            tab_id,
                            chat.current_session_id.clone().unwrap_or_default(),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt(scroll_salt)
                            .max_height(chat_h)
                            .min_scrolled_height(chat_h)
                            .stick_to_bottom(true)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                match current_msgs {
                                    Some(msgs) if !msgs.is_empty() => {
                                        for (idx, msg) in msgs.iter().enumerate() {
                                            render_message(ui, tab_id, idx, msg, msgs, chat.running);
                                        }
                                    }
                                    _ if !chat.running => {
                                        ui.add_space(30.0);
                                        ui.vertical_centered(|ui| {
                                            ui.label(
                                                RichText::new("AI 助手已就绪").size(16.0).color(
                                                    Color32::from_rgb(0x3b, 0x8e, 0xea),
                                                ),
                                            );
                                            ui.label(
                                                RichText::new(
                                                    "输入自然语言指令，AI 可通过工具在远程服务器执行命令、读写文件。",
                                                )
                                                .small()
                                                .color(Color32::from_gray(150)),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "当前模型: {}  ·  接口: {}",
                                                    settings.ai_model, settings.ai_base_url
                                                ))
                                                .small()
                                                .color(Color32::from_gray(120)),
                                            );
                                        });
                                        ui.add_space(20.0);
                                    }
                                    _ => {}
                                }

                                // 流式输出
                                if chat.running {
                                    render_streaming(ui, chat);
                                }
                            });

                        let mut dismiss_error = false;
                        if let Some(err) = &chat.error {
                            let err_text = truncate_display(err, 160);
                            ui.horizontal(|ui| {
                                ui.colored_label(
                                    Color32::from_rgb(0xf1, 0x4c, 0x4c),
                                    RichText::new(err_text).small(),
                                );
                                if ui.small_button("✕").clicked() {
                                    dismiss_error = true;
                                }
                            });
                        }
                        if dismiss_error {
                            chat.error = None;
                        }

                        if let Some(pc) = &chat.pending_confirm {
                            let name = pc.name.clone();
                            let args = pc.arguments.clone();
                            egui::Frame::new()
                                .fill(Color32::from_rgb(0x45, 0x36, 0x1a))
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    Color32::from_rgb(0xc9, 0x8b, 0x2e),
                                ))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::same(6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("AI 请求执行工具: {name}"))
                                                .strong()
                                                .color(Color32::from_rgb(0xe5, 0xc0, 0x7b)),
                                        );
                                    });
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(truncate_display(&args, 400))
                                                .monospace()
                                                .size(12.0),
                                        )
                                        .selectable(true),
                                    );
                                    ui.horizontal(|ui| {
                                        if ui.button("✓ 允许执行").clicked() {
                                            actions.push(AiAction::Confirm(true));
                                        }
                                        if ui.button("✕ 拒绝").clicked() {
                                            actions.push(AiAction::Confirm(false));
                                        }
                                    });
                                });
                        }

                        // 输入框
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut chat.input)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .hint_text("输入指令… Enter 发送，Shift+Enter 换行"),
                        );
                        if resp.has_focus()
                            && ui.input(|i| {
                                i.key_pressed(egui::Key::Enter) && !i.modifiers.shift
                            })
                        {
                            actions.push(AiAction::Send);
                        }
                        ui.horizontal(|ui| {
                            if chat.running {
                                ui.spinner();
                                ui.label(
                                    RichText::new("AI 正在处理…")
                                        .small()
                                        .color(Color32::from_gray(160)),
                                );
                                if ui.button("■ 停止").clicked() {
                                    actions.push(AiAction::Stop);
                                }
                            } else {
                                let can_send = !chat.input.trim().is_empty();
                                if ui
                                    .add_enabled(can_send, egui::Button::new("发送"))
                                    .clicked()
                                {
                                    actions.push(AiAction::Send);
                                }
                                ui.label(
                                    RichText::new(
                                        "Enter 发送 · Shift+Enter 换行 · 支持 Markdown / SSE 流式 / 工具调用",
                                    )
                                    .small()
                                    .color(Color32::from_gray(120)),
                                );
                            }
                        });
                    },
                );
            });
        });

    (window_open, actions)
}

fn render_streaming(ui: &mut egui::Ui, chat: &AiChatState) {
    let has_content = !chat.streaming_content.is_empty()
        || !chat.streaming_reasoning.is_empty()
        || !chat.streaming_tools.is_empty();
    if !has_content {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("正在思考…").small().color(Color32::from_gray(150)));
        });
        return;
    }
    egui::Frame::new()
        .fill(Color32::from_rgb(0x2b, 0x2b, 0x30))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("AI")
                        .small()
                        .strong()
                        .color(Color32::from_rgb(0x3b, 0x8e, 0xea)),
                );
                ui.spinner();
                ui.label(RichText::new("生成中…").small().color(Color32::from_gray(140)));
            });
            if !chat.streaming_reasoning.is_empty() {
                egui::CollapsingHeader::new(
                    RichText::new(format!("思考过程（{} 字）", chat.streaming_reasoning.chars().count()))
                        .small()
                        .color(Color32::from_gray(150)),
                )
                .id_salt("ai_stream_reason")
                .default_open(false)
                .show(ui, |ui| {
                    if ui.small_button("⧉ 复制思考过程").clicked() {
                        ui.ctx().copy_text(chat.streaming_reasoning.clone());
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(&chat.streaming_reasoning)
                                .small()
                                .italics()
                                .color(Color32::from_gray(160)),
                        )
                        .selectable(true),
                    );
                });
            }
            if !chat.streaming_content.is_empty() {
                render_markdown(ui, &chat.streaming_content);
            }
            for t in &chat.streaming_tools {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!(
                            "准备调用工具: {}",
                            if t.name.is_empty() { "…" } else { &t.name }
                        ))
                        .small()
                        .color(Color32::from_rgb(0xe5, 0xc0, 0x7b)),
                    );
                });
            }
        });
    ui.add_space(6.0);
}

fn render_message(
    ui: &mut egui::Ui,
    tab_id: u64,
    idx: usize,
    msg: &ChatMessage,
    all: &[ChatMessage],
    running: bool,
) {
    match msg {
        ChatMessage::User { content } => {
            egui::Frame::new()
                .fill(Color32::from_rgb(0x1d, 0x33, 0x48))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("你")
                                .small()
                                .strong()
                                .color(Color32::from_rgb(0x7f, 0xb8, 0xe8)),
                        );
                        if ui
                            .small_button("⧉ 复制")
                            .on_hover_text("复制这条消息")
                            .clicked()
                        {
                            ui.ctx().copy_text(content.clone());
                        }
                    });
                    ui.add(egui::Label::new(content.as_str()).selectable(true));
                });
            ui.add_space(6.0);
        }
        ChatMessage::Assistant {
            content,
            reasoning,
            tool_calls,
        } => {
            egui::Frame::new()
                .fill(Color32::from_rgb(0x2b, 0x2b, 0x30))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("AI")
                                .small()
                                .strong()
                                .color(Color32::from_rgb(0x3b, 0x8e, 0xea)),
                        );
                        if !content.trim().is_empty()
                            && ui
                                .small_button("⧉ 复制")
                                .on_hover_text("复制这条消息")
                                .clicked()
                        {
                            ui.ctx().copy_text(content.clone());
                        }
                    });
                    if !reasoning.trim().is_empty() {
                        egui::CollapsingHeader::new(
                            RichText::new(format!(
                                "思考过程（{} 字）",
                                reasoning.chars().count()
                            ))
                            .small()
                            .color(Color32::from_gray(150)),
                        )
                        .id_salt(("ai_reason", tab_id, idx))
                        .default_open(false)
                        .show(ui, |ui| {
                            if ui
                                .small_button("⧉ 复制思考过程")
                                .on_hover_text("复制思考过程")
                                .clicked()
                            {
                                ui.ctx().copy_text(reasoning.clone());
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(reasoning)
                                        .small()
                                        .italics()
                                        .color(Color32::from_gray(160)),
                                )
                                .selectable(true),
                            );
                        });
                    }
                    if !content.trim().is_empty() {
                        render_markdown(ui, content);
                    }
                    for (ci, tc) in tool_calls.iter().enumerate() {
                        let result = find_tool_result(all, &tc.id);
                        render_tool_call(ui, tab_id, idx, ci, tc, result, running);
                    }
                });
            ui.add_space(6.0);
        }
        ChatMessage::Tool { .. } => {
            // 工具结果挂在上方 assistant 的 tool_call 卡片里显示
        }
    }
}

fn find_tool_result<'a>(messages: &'a [ChatMessage], call_id: &str) -> Option<(&'a str, bool)> {
    messages.iter().find_map(|m| match m {
        ChatMessage::Tool {
            tool_call_id,
            content,
            success,
            ..
        } if tool_call_id == call_id => Some((content.as_str(), *success)),
        _ => None,
    })
}

fn render_tool_call(
    ui: &mut egui::Ui,
    tab_id: u64,
    msg_idx: usize,
    call_idx: usize,
    tc: &ToolCall,
    result: Option<(&str, bool)>,
    running: bool,
) {
    let status = match result {
        Some((_, true)) => "✓",
        Some((_, false)) => "✕",
        None => "…",
    };
    let header = format!("{status} 🔧 {}  {}", tc.name, summarize_args(&tc.name, &tc.arguments));
    let header_color = match result {
        Some((_, true)) => Color32::from_rgb(0x23, 0xd1, 0x8b),
        Some((_, false)) => Color32::from_rgb(0xf1, 0x4c, 0x4c),
        None => Color32::from_rgb(0xe5, 0xc0, 0x7b),
    };
    egui::CollapsingHeader::new(RichText::new(header).small().color(header_color))
        .id_salt(("ai_tool", tab_id, msg_idx, call_idx))
        .default_open(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("参数").small().color(Color32::from_gray(130)));
                if ui.small_button("⧉ 复制").clicked() {
                    ui.ctx().copy_text(format_tool_args(&tc.name, &tc.arguments));
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(format_tool_args(&tc.name, &tc.arguments))
                        .monospace()
                        .size(12.0),
                )
                .selectable(true),
            );
            match result {
                Some((content, ok)) => {
                    ui.horizontal(|ui| {
                        let (label, color) = if ok {
                            ("✓ 执行成功", Color32::from_rgb(0x23, 0xd1, 0x8b))
                        } else {
                            ("✕ 执行失败 / 非零退出", Color32::from_rgb(0xf1, 0x4c, 0x4c))
                        };
                        ui.label(RichText::new(label).small().color(color));
                        if ui.small_button("⧉ 复制结果").clicked() {
                            ui.ctx().copy_text(content.to_string());
                        }
                    });
                    egui::Frame::new()
                        .fill(Color32::from_rgb(0x1b, 0x1b, 0x1f))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt(("ai_tool_out", tab_id, msg_idx, call_idx))
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(truncate_display(content, 12_000))
                                                .monospace()
                                                .size(12.0),
                                        )
                                        .selectable(true),
                                    );
                                });
                        });
                }
                None => {
                    ui.horizontal(|ui| {
                        if running {
                            ui.spinner();
                            ui.label(
                                RichText::new("等待执行…")
                                    .small()
                                    .color(Color32::from_gray(140)),
                            );
                        } else {
                            ui.label(
                                RichText::new("未执行（已中止）")
                                    .small()
                                    .color(Color32::from_gray(140)),
                            );
                        }
                    });
                }
            }
        });
    ui.add_space(2.0);
}

fn parse_args(arguments: &str) -> Option<serde_json::Value> {
    serde_json::from_str(arguments).ok()
}

fn summarize_args(name: &str, arguments: &str) -> String {
    let v = parse_args(arguments);
    let single_line = |s: &str| -> String {
        let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
        truncate_display(&flat, 64)
    };
    match name {
        "ssh_exec" => v
            .as_ref()
            .and_then(|v| v.get("command"))
            .and_then(|c| c.as_str())
            .map(|c| format!("$ {}", single_line(c)))
            .unwrap_or_else(|| single_line(arguments)),
        "read_remote_file" => v
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(|c| c.as_str())
            .map(|p| format!("读取 {p}"))
            .unwrap_or_else(|| single_line(arguments)),
        "write_remote_file" => v
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(|c| c.as_str())
            .map(|p| format!("写入 {p}"))
            .unwrap_or_else(|| single_line(arguments)),
        "list_remote_dir" => v
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(|c| c.as_str())
            .map(|p| format!("列出 {p}"))
            .unwrap_or_else(|| "列出目录".into()),
        _ => single_line(arguments),
    }
}

fn format_tool_args(name: &str, arguments: &str) -> String {
    if name == "ssh_exec" {
        if let Some(v) = parse_args(arguments) {
            if let Some(cmd) = v.get("command").and_then(|c| c.as_str()) {
                let mut s = format!("$ {cmd}");
                if let Some(t) = v.get("timeout_secs").and_then(|t| t.as_u64()) {
                    s.push_str(&format!("\n(timeout {t}s)"));
                }
                return truncate_display(&s, 2000);
            }
        }
    }
    if let Some(v) = parse_args(arguments) {
        if name == "write_remote_file" {
            if let Some(content) = v.get("content").and_then(|c| c.as_str()) {
                let preview = truncate_display(content, 1200);
                let path = v.get("path").and_then(|p| p.as_str()).unwrap_or("");
                return format!("path: {path}\ncontent:\n{preview}");
            }
        }
        if let Ok(pretty) = serde_json::to_string_pretty(&v) {
            return truncate_display(&pretty, 2000);
        }
    }
    truncate_display(arguments, 2000)
}

fn truncate_display(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for c in s.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

fn short_time(rfc3339: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
}
