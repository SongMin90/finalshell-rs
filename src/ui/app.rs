//! 主应用：FinalShell 风格布局。

use super::ai_chat;
use super::ai_settings_window::{self, AiSettingsDraft};
use super::conn_editor::ConnEditor;
use super::sidebar::{self, SidebarAction};
use super::snippets::SnippetsPanel;
use super::tab::{Dialog, DirSizeState, Tab, TabKind};
use super::{fonts, monitor_panel, sftp_panel, settings_window, theme};
use crate::ai::AiStore;
use crate::config::{ConfigStore, ConnectionProfile, KnownHost, Vault};
use egui::{Color32, RichText};
use std::collections::HashSet;

pub struct App {
    pub store: ConfigStore,
    pub vault: Vault,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub next_tab_id: u64,
    /// 共享异步 runtime（监控/SFTP 操作）
    pub async_runtime: tokio::runtime::Runtime,
    /// UI 状态
    pub sidebar_filter: String,
    pub show_snippets: bool,
    pub snippets_panel: SnippetsPanel,
    pub conn_editor: Option<ConnEditor>,
    pub editor_connect_after: bool,
    pub settings_open: bool,
    pub settings_changed: bool,
    pub snippets_changed: bool,
    /// 关于窗口
    pub about_open: bool,
    /// 全局搜索
    pub global_search_open: bool,
    /// 退出确认
    pub quit_confirm: bool,
    /// 状态栏全局消息
    pub global_msg: String,
    /// 待删除连接确认
    pub delete_conn_confirm: Option<String>,
    /// 字体需重载
    pub fonts_dirty: bool,
    /// 当前主题（用于检测变化）
    pub current_theme: crate::config::AppTheme,
    pub current_ui_font: f32,
    /// 侧栏折叠分组（从 settings 载入，变更后回写）
    pub collapsed_groups: HashSet<String>,
    pub local_group_collapsed: bool,
    /// AI 历史会话
    pub ai_store: AiStore,
    pub ai_dirty: bool,
    /// AI 设置窗口
    pub ai_settings_open: bool,
    pub ai_settings_draft: AiSettingsDraft,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("finalshell-rs");
        std::fs::create_dir_all(&config_dir).ok();
        let store = ConfigStore::load(config_dir.clone());
        let vault = Vault::open(&config_dir).expect("初始化加密存储");
        let ai_store = AiStore::load(&store.dir);
        let ai_settings_draft = AiSettingsDraft::from_settings(&store.settings, &vault);

        // 字体
        let font_defs = fonts::load_fonts(&store.settings.mono_font_path, &store.settings.cjk_font_path);
        cc.egui_ctx.set_fonts(font_defs);
        theme::apply(&cc.egui_ctx, store.settings.theme);
        set_ui_font_size(&cc.egui_ctx, store.settings.ui_font_size);

        let async_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("async runtime");

        // 后台探测本地 shell（含 WSL），避免 UI 线程跑外部进程
        crate::local_pty::warm_up_shells();
        // 后台加载 IP 归属地库（约 27MB，懒加载一次）
        crate::monitor::ipdb::warm_up();

        let collapsed_groups: HashSet<String> = store.settings.collapsed_groups.iter().cloned().collect();
        let local_group_collapsed = store.settings.local_group_collapsed;

        Self {
            current_theme: store.settings.theme,
            current_ui_font: store.settings.ui_font_size,
            store,
            vault,
            tabs: Vec::new(),
            active_tab: 0,
            next_tab_id: 1,
            async_runtime,
            sidebar_filter: String::new(),
            show_snippets: false,
            snippets_panel: SnippetsPanel::default(),
            conn_editor: None,
            editor_connect_after: false,
            settings_open: false,
            settings_changed: false,
            snippets_changed: false,
            about_open: false,
            global_search_open: false,
            quit_confirm: false,
            global_msg: String::new(),
            delete_conn_confirm: None,
            fonts_dirty: false,
            collapsed_groups,
            local_group_collapsed,
            ai_store,
            ai_dirty: false,
            ai_settings_open: false,
            ai_settings_draft,
        }
    }

    fn open_ai_settings(&mut self) {
        self.ai_settings_draft =
            AiSettingsDraft::from_settings(&self.store.settings, &self.vault);
        self.ai_settings_open = true;
    }

    fn online_ids(&self) -> HashSet<String> {
        let mut set = HashSet::new();
        for tab in &self.tabs {
            if let TabKind::Ssh { profile, state, .. } = &tab.kind {
                if state.is_connected() {
                    set.insert(profile.id.clone());
                }
            }
        }
        set
    }

    fn open_ssh_tab(&mut self, profile: ConnectionProfile) {
        // 若已打开同连接，激活它
        for (i, tab) in self.tabs.iter().enumerate() {
            if let TabKind::Ssh { profile: p, .. } = &tab.kind {
                if p.id == profile.id {
                    self.active_tab = i;
                    return;
                }
            }
        }
        let password = self.vault.decrypt_opt(&profile.password_enc);
        let passphrase = self.vault.decrypt_opt(&profile.key_passphrase_enc);
        let known = self.store.known_hosts.get(&format!("{}:{}", profile.host, profile.port)).cloned();
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new_ssh(id, profile, password, passphrase, known, &self.store.settings, self.store.logs_dir());
        tab.async_runtime = Some(self.async_runtime.handle().clone());
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
    }

    fn open_local_tab(&mut self, shell_cmd: Option<String>, name: String) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        match Tab::new_local(id, shell_cmd.as_deref(), &name, &self.store.settings) {
            Ok(mut tab) => {
                tab.async_runtime = Some(self.async_runtime.handle().clone());
                self.tabs.push(tab);
                self.active_tab = self.tabs.len() - 1;
            }
            Err(e) => {
                self.global_msg = format!("打开本地终端失败: {e:#}");
            }
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.tabs[idx].disconnect();
            self.tabs.remove(idx);
            if idx < self.active_tab {
                self.active_tab -= 1;
            }
            if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len().saturating_sub(1);
            }
        }
    }

    fn handle_sidebar_action(&mut self, action: SidebarAction) {
        match action {
            SidebarAction::Connect(id) => {
                if let Some(c) = self.store.find(&id).cloned() {
                    self.open_ssh_tab(c);
                }
            }
            SidebarAction::Edit(id) => {
                if let Some(c) = self.store.find(&id).cloned() {
                    self.conn_editor = Some(ConnEditor::new(c, false, &self.vault));
                    self.editor_connect_after = false;
                }
            }
            SidebarAction::Delete(id) => {
                self.delete_conn_confirm = Some(id);
            }
            SidebarAction::Duplicate(id) => {
                if let Some(c) = self.store.find(&id).cloned() {
                    let mut dup = c;
                    dup.id = uuid::Uuid::new_v4().to_string();
                    dup.name = format!("{} (副本)", dup.name);
                    self.store.connections.push(dup);
                    self.store.save_connections().ok();
                }
            }
            SidebarAction::NewConn => {
                self.conn_editor = Some(ConnEditor::new(ConnectionProfile::default(), true, &self.vault));
                self.editor_connect_after = false;
            }
            SidebarAction::NewGroup(_) => {}
            SidebarAction::Import => {
                if let Some(f) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() {
                    match self.store.import_connections(&f) {
                        Ok(n) => self.global_msg = format!("导入 {n} 个连接"),
                        Err(e) => self.global_msg = format!("导入失败: {e:#}"),
                    }
                }
            }
            SidebarAction::Export => {
                if let Some(f) = rfd::FileDialog::new().add_filter("JSON", &["json"]).set_file_name("connections.json").save_file() {
                    match self.store.export_connections(&f, &[]) {
                        Ok(()) => self.global_msg = "导出成功".into(),
                        Err(e) => self.global_msg = format!("导出失败: {e:#}"),
                    }
                }
            }
            SidebarAction::OpenLocal(cmd, name) => self.open_local_tab(cmd, name),
            SidebarAction::ToggleSnippets => self.show_snippets = !self.show_snippets,
            SidebarAction::OpenSettings => self.settings_open = true,
            SidebarAction::CollapseChanged => {
                let mut v: Vec<String> = self.collapsed_groups.iter().cloned().collect();
                v.sort();
                self.store.settings.collapsed_groups = v;
                self.store.settings.local_group_collapsed = self.local_group_collapsed;
                self.settings_changed = true;
            }
            SidebarAction::ToggleSidebar => {
                self.store.settings.sidebar_collapsed = !self.store.settings.sidebar_collapsed;
                self.settings_changed = true;
            }
        }
    }

    fn pump_tabs(&mut self) {
        let active = self.active_tab;
        let settings = self.store.settings.clone();
        let ai_store = &mut self.ai_store;
        let ai_dirty = &mut self.ai_dirty;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.pump_events(i == active, &settings);

            // AI 事件
            if tab.ai_chat.rx.is_some() {
                let mut events = Vec::new();
                if let Some(rx) = &tab.ai_chat.rx {
                    while let Ok(ev) = rx.try_recv() {
                        events.push(ev);
                    }
                }
                for ev in events {
                    ai_chat::handle_event(&mut tab.ai_chat, ai_store, ev, ai_dirty);
                }
            }

            // 处理待保存密码
            if let Some(pw) = tab.pending_save_password.take() {
                if let TabKind::Ssh { profile, .. } = &mut tab.kind {
                    let enc = self.vault.encrypt(&pw);
                    profile.password_enc = Some(enc.clone());
                    if let Some(c) = self.store.find_mut(&profile.id) {
                        c.password_enc = Some(enc);
                    }
                    self.store.save_connections().ok();
                }
            }
            // 处理待保存主机密钥
            if let Some((host, key_type, key_blob, fingerprint)) = tab.pending_known_host.take() {
                self.store.known_hosts.insert(host, KnownHost {
                    key_type,
                    key_blob,
                    fingerprint,
                    added_at: chrono::Local::now().to_rfc3339(),
                });
                self.store.save_known_hosts().ok();
            }
            // 处理远程目录列表
            if let Some(rx) = &tab.pending_remote_list {
                if let Ok(result) = rx.try_recv() {
                    tab.sftp.remote_loading = false;
                    match result {
                        Ok(entries) => {
                            tab.sftp.remote_entries = entries;
                            tab.sftp.remote_error = None;
                        }
                        Err(e) => {
                            tab.sftp.remote_error = Some(format!("{e:#}"));
                        }
                    }
                    tab.pending_remote_list = None;
                    tab.sftp.remote_selected.clear();
                }
            }
            // SFTP 刷新请求
            if tab.sftp_refresh_pending {
                tab.sftp_refresh_pending = false;
                sftp_panel::refresh_remote_async(tab);
            }
            // 编辑文件加载
            if let Some(rx) = &tab.pending_edit_load {
                if let Ok(result) = rx.try_recv() {
                    if let Some(ef) = &mut tab.editing_file {
                        ef.loading = false;
                        match result {
                            Ok(bytes) => {
                                let text = String::from_utf8_lossy(&bytes).into_owned();
                                ef.content = text.clone();
                                ef.original = text;
                                // 内容经异步加载而非 TextEdit 输入，手动标记搜索需重算
                                ef.search.content_dirty = true;
                            }
                            Err(e) => {
                                tab.set_status(format!("读取文件失败: {e:#}"));
                                tab.editing_file = None;
                            }
                        }
                    }
                    tab.pending_edit_load = None;
                }
            }
            // 目录大小计算结果回收
            if !tab.sftp.pending_dir_sizes.is_empty() {
                let pend = std::mem::take(&mut tab.sftp.pending_dir_sizes);
                let mut still_pending = Vec::new();
                for (key, rx) in pend {
                    match rx.try_recv() {
                        Ok(Ok(size)) => {
                            tab.sftp.dir_sizes.insert(key, DirSizeState::Done(size));
                        }
                        Ok(Err(e)) => {
                            tab.sftp.dir_sizes.insert(key, DirSizeState::Failed);
                            tab.set_status(format!("计算文件夹大小失败: {e:#}"));
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            tab.sftp.dir_sizes.insert(key, DirSizeState::Failed);
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => still_pending.push((key, rx)),
                    }
                }
                tab.sftp.pending_dir_sizes = still_pending;
            }
        }
    }

    fn render_tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut to_close = None;
        let mut to_activate = None;
        ui.horizontal(|ui| {
            egui::ScrollArea::horizontal().id_salt("tab_bar").show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let active = i == self.active_tab;
                        let state_color = tab.ssh_state().map(theme::status_color).unwrap_or(Color32::from_rgb(0x23, 0xd1, 0x8b));
                        let dot = RichText::new("●").color(state_color).size(10.0);
                        let title = if tab.has_activity && !active {
                            RichText::new(&tab.title).strong().color(Color32::from_rgb(0xe5, 0xc0, 0x7b))
                        } else {
                            RichText::new(&tab.title)
                        };
                        let frame = egui::Frame::new()
                            .fill(if active { ui.visuals().widgets.active.bg_fill } else { ui.visuals().widgets.inactive.bg_fill })
                            .corner_radius(4.0)
                            .inner_margin(egui::Margin::symmetric(8, 4));
                        let resp = frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(dot);
                                let label_resp = ui.add(egui::Label::new(title).sense(egui::Sense::click()));
                                if label_resp.clicked() {
                                    to_activate = Some(i);
                                }
                                if ui.small_button("✕").on_hover_text("关闭").clicked() {
                                    to_close = Some(i);
                                }
                                label_resp
                            }).inner
                        });
                        resp.inner.on_hover_text(tab.ssh_state().map(|s| s.label()).unwrap_or_else(|| "本地终端".into()));
                    }
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("＋").on_hover_text("新建连接").clicked() {
                    self.conn_editor = Some(ConnEditor::new(ConnectionProfile::default(), true, &self.vault));
                }
            });
        });
        if let Some(i) = to_activate {
            self.active_tab = i;
            self.tabs[i].has_activity = false;
        }
        if let Some(i) = to_close {
            if self.store.settings.confirm_close {
                self.tabs[i].confirm_close = true;
            } else {
                self.close_tab(i);
            }
        }
    }

    fn render_central(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default_margins().show(ui, |ui| {
            if self.tabs.is_empty() {
                self.render_welcome(ui);
                return;
            }
            self.render_tab_bar(ui);
            ui.separator();

            let active = self.active_tab;
            if active >= self.tabs.len() {
                return;
            }

            // FinalShell Java 版布局：左侧监控栏 + 右侧（终端在上、SFTP 在下）
            let sftp_open = self.tabs[active].sftp_open;
            let monitor_open = self.tabs[active].monitor_open;
            let total_h = ui.available_height();
            let max_sftp_h = (total_h - 160.0).max(140.0);
            let sftp_h = if sftp_open { self.tabs[active].sftp_height.clamp(140.0, max_sftp_h) } else { 0.0 };

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                // ── 左侧监控栏（连接栏由 Panel::left 提供）
                if monitor_open {
                    let monitor_w = self.tabs[active].monitor_width.clamp(240.0, 560.0);
                    ui.allocate_ui_with_layout(egui::vec2(monitor_w, total_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        egui::ScrollArea::vertical().id_salt("monitor_scroll").auto_shrink([false, false]).show(ui, |ui| {
                            monitor_panel::show(ui, &mut self.tabs[active]);
                        });
                    });
                    // 竖分隔条：右拖变宽
                    let sep = ui.allocate_response(egui::vec2(5.0, total_h), egui::Sense::click_and_drag());
                    if sep.hovered() || sep.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                    let stroke = drag_stroke(ui, &sep);
                    ui.painter().vline(sep.rect.center().x, sep.rect.y_range(), stroke);
                    if sep.dragged() {
                        let delta = ui.input(|i| i.pointer.delta().x);
                        self.tabs[active].monitor_width = (self.tabs[active].monitor_width + delta).clamp(240.0, 560.0);
                    }
                }

                // ── 右侧：终端 + 底部 SFTP
                let right_w = ui.available_width();
                ui.allocate_ui_with_layout(egui::vec2(right_w, total_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    self.render_term_toolbar(ui, active);
                    let toolbar_h = 26.0;
                    let sep_h = if sftp_open { 5.0 } else { 0.0 };
                    let term_h = (total_h - toolbar_h - sftp_h - sep_h).max(80.0);
                    ui.allocate_ui_with_layout(egui::vec2(right_w, term_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        let settings = self.store.settings.clone();
                        let out = self.tabs[active].render_terminal(ui, &settings, true);
                        if out.bell && settings.audible_bell {
                            #[cfg(windows)]
                            {
                                std::thread::spawn(|| unsafe { windows_beep() });
                            }
                        }
                    });
                    if sftp_open {
                        // 横分隔条：上拖变高
                        let sep = ui.allocate_response(egui::vec2(right_w, sep_h), egui::Sense::click_and_drag());
                        if sep.hovered() || sep.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                        }
                        let stroke = drag_stroke(ui, &sep);
                        ui.painter().hline(sep.rect.x_range(), sep.rect.center().y, stroke);
                        if sep.dragged() {
                            let delta = ui.input(|i| i.pointer.delta().y);
                            self.tabs[active].sftp_height = (self.tabs[active].sftp_height - delta).clamp(140.0, max_sftp_h);
                        }
                        let sftp_h = self.tabs[active].sftp_height.clamp(140.0, max_sftp_h);
                        ui.allocate_ui_with_layout(egui::vec2(right_w, sftp_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            let confirm_delete = self.store.settings.confirm_delete;
                            let tab = &mut self.tabs[active];
                            sftp_panel::show(ui, tab, confirm_delete);
                        });
                    }
                });
            });

            // 处理 SFTP 对话框
            self.handle_sftp_dialogs(&ctx, active);
            // 编辑文件窗口
            self.render_file_editor(&ctx, active);
            // 认证/主机密钥提示
            self.render_auth_prompts(&ctx, active);
            // 关闭确认
            self.render_close_confirms(&ctx);
        });
    }

    fn render_term_toolbar(&mut self, ui: &mut egui::Ui, active: usize) {
        let tab = &mut self.tabs[active];
        ui.horizontal(|ui| {
            let is_ssh = tab.is_ssh();
            if is_ssh {
                let state = tab.ssh_state().cloned();
                if let Some(s) = state {
                    ui.colored_label(theme::status_color(&s), s.label());
                }
                ui.separator();
                if ui.add(toggle_button("▤ 文件", tab.sftp_open)).on_hover_text("SFTP 文件管理 (F2)").clicked() {
                    tab.sftp_open = !tab.sftp_open;
                    if tab.sftp_open {
                        sftp_panel::refresh_local(tab);
                        tab.sftp_refresh_pending = true;
                    }
                }
                if ui.add(toggle_button("▦ 监控", tab.monitor_open)).on_hover_text("服务器监控 (F3)").clicked() {
                    tab.monitor_open = !tab.monitor_open;
                }
                if ui.small_button("⎆ 重连").clicked() {
                    tab.reconnect();
                }
                if ui.small_button("⏏ 断开").clicked() {
                    tab.disconnect();
                }
                if ui
                    .add(toggle_button("AI", tab.ai_open))
                    .on_hover_text("AI 助手 (Ctrl+Shift+A)")
                    .clicked()
                {
                    tab.ai_open = !tab.ai_open;
                }
            }
            ui.separator();
            if ui.small_button("⌕").on_hover_text("搜索 (Ctrl+Shift+F)").clicked() {
                tab.view.search_open = !tab.view.search_open;
            }
            if ui.small_button("▣").on_hover_text("复制全部输出").clicked() {
                let text = tab.terminal.all_text();
                ui.ctx().copy_text(text);
            }
            if ui.small_button("⌧").on_hover_text("清屏").clicked() {
                tab.send_text("clear", true);
            }
            // 字号
            ui.separator();
            if ui.small_button("A-").clicked() {
                tab.font_size = (tab.font_size - 1.0).max(8.0);
            }
            ui.label(RichText::new(format!("{:.0}", tab.font_size)).small());
            if ui.small_button("A+").clicked() {
                tab.font_size = (tab.font_size + 1.0).min(32.0);
            }
            // 状态消息
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !tab.status_msg.is_empty() && tab.status_time.elapsed().as_secs() < 8 {
                    ui.label(RichText::new(&tab.status_msg).small().color(Color32::GRAY));
                }
            });
        });
    }

    fn render_welcome(&self, ui: &mut egui::Ui) {
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.heading(RichText::new("FinalShell RS").size(32.0).color(Color32::from_rgb(0x3b, 0x8e, 0xea)));
                ui.label(RichText::new("Rust 实现的 SSH 客户端 / SFTP 文件管理 / 服务器监控").size(14.0).color(Color32::GRAY));
                ui.add_space(20.0);
                ui.label("双击左侧连接开始，或点击 ＋ 新建连接");
                ui.label(RichText::new("快捷键: Ctrl+Shift+C 复制 / Ctrl+Shift+V 粘贴 / Ctrl+Shift+F 搜索").small().color(Color32::GRAY));
                ui.label(RichText::new("Shift+PageUp/PageDown 翻页滚动 / Ctrl+点击 打开链接").small().color(Color32::GRAY));
            });
        });
    }

    fn handle_sftp_dialogs(&mut self, ctx: &egui::Context, active: usize) {
        let tab = &mut self.tabs[active];
        let Some(dialog) = tab.dialog.take() else { return };
        let sftp = match &tab.kind {
            TabKind::Ssh { sftp: Some(s), .. } => s.clone(),
            _ => { tab.dialog = Some(dialog); return; }
        };
        match dialog {
            Dialog::Mkdir { mut name } => {
                let mut open = true;
                let mut ok = false;
                egui::Window::new("新建目录").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("名称:");
                        ui.add(egui::TextEdit::singleline(&mut name).desired_width(200.0));
                    });
                    ui.horizontal(|ui| {
                        if ui.button("创建").clicked() { ok = true; }
                        if ui.button("取消").clicked() { open = false; }
                    });
                });
                if ok && !name.trim().is_empty() {
                    let path = crate::sftp::normalize_remote(&tab.sftp.remote_path, name.trim());
                    let sftp2 = sftp.clone();
                    if let Some(rt) = &tab.async_runtime {
                        rt.spawn(async move { let _ = crate::sftp::mkdir_remote(&sftp2, &path).await; });
                    }
                    tab.sftp_refresh_pending = true;
                } else if open {
                    tab.dialog = Some(Dialog::Mkdir { name });
                }
            }
            Dialog::Rename { path, mut new_name } => {
                let mut open = true;
                let mut ok = false;
                egui::Window::new("重命名").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("新名称:");
                        ui.add(egui::TextEdit::singleline(&mut new_name).desired_width(200.0));
                    });
                    ui.horizontal(|ui| {
                        if ui.button("确定").clicked() { ok = true; }
                        if ui.button("取消").clicked() { open = false; }
                    });
                });
                if ok && !new_name.trim().is_empty() {
                    let parent = std::path::Path::new(&path).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                    let new_path = if parent.is_empty() { format!("/{}", new_name.trim()) } else { format!("{}/{}", parent, new_name.trim()) };
                    let sftp2 = sftp.clone();
                    let old = path.clone();
                    if let Some(rt) = &tab.async_runtime {
                        rt.spawn(async move { let _ = crate::sftp::rename_remote(&sftp2, &old, &new_path).await; });
                    }
                    tab.sftp_refresh_pending = true;
                } else if open {
                    tab.dialog = Some(Dialog::Rename { path, new_name });
                }
            }
            Dialog::Delete { entries } => {
                let mut open = true;
                let mut ok = false;
                egui::Window::new("确认删除").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                    ui.label(format!("确定删除以下 {} 项？此操作不可恢复！", entries.len()));
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        for e in &entries {
                            ui.label(RichText::new(&e.path).monospace().small());
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("删除").color(Color32::from_rgb(0xf1, 0x4c, 0x4c))).clicked() { ok = true; }
                        if ui.button("取消").clicked() { open = false; }
                    });
                });
                if ok {
                    sftp_panel::do_delete(tab, &sftp, entries);
                } else if open {
                    tab.dialog = Some(Dialog::Delete { entries });
                }
            }
            Dialog::Chmod { path, mut mode } => {
                let mut open = true;
                let mut ok = false;
                egui::Window::new("修改权限").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("权限 (八进制):");
                        ui.add(egui::TextEdit::singleline(&mut mode).desired_width(80.0));
                    });
                    ui.horizontal(|ui| {
                        if ui.button("应用").clicked() { ok = true; }
                        if ui.button("取消").clicked() { open = false; }
                    });
                });
                if ok {
                    if let Ok(m) = u32::from_str_radix(mode.trim(), 8) {
                        let sftp2 = sftp.clone();
                        let p = path.clone();
                        if let Some(rt) = &tab.async_runtime {
                            rt.spawn(async move { let _ = crate::sftp::chmod_remote(&sftp2, &p, m).await; });
                        }
                        tab.sftp_refresh_pending = true;
                    }
                } else if open {
                    tab.dialog = Some(Dialog::Chmod { path, mode });
                }
            }
        }
    }

    fn render_file_editor(&mut self, ctx: &egui::Context, active: usize) {
        let tab = &mut self.tabs[active];
        let Some(ef) = &mut tab.editing_file else { return };
        let mut open = true;
        let mut save = false;
        let mut close = false;
        let title = format!("编辑: {}", ef.path);
        egui::Window::new(title)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .default_size([700.0, 500.0])
            .resizable(true)
            .show(ctx, |ui| {
                if ef.loading {
                    ui.spinner();
                    ui.label("加载中…");
                    return;
                }
                let dirty = ef.content != ef.original;
                ui.horizontal(|ui| {
                    if dirty {
                        ui.colored_label(Color32::from_rgb(0xe5, 0xc0, 0x7b), "● 已修改");
                    }
                    if ui.button("⎙ 保存").clicked() {
                        save = true;
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("⌕ 搜索")
                            .on_hover_text("查找 (Ctrl+F)")
                            .clicked()
                        {
                            ef.search.open = !ef.search.open;
                            if ef.search.open {
                                ef.search.focus_input = true;
                            }
                        }
                    });
                });

                // ── 搜索栏（Ctrl+F 或工具栏按钮打开）
                if ef.search.open {
                    // 内容在搜索后又被修改（含异步加载完成）：保持当前下标重搜
                    if ef.search.content_dirty && !ef.search.query.is_empty() {
                        let prev = ef.search.current;
                        ef.rescan();
                        ef.search.current = prev.min(ef.search.matches.len().saturating_sub(1));
                    }
                    let mut go_next = false;
                    let mut go_prev = false;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("⌕").strong());
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut ef.search.query)
                                .hint_text("查找…（回车下一个 / Shift+回车上一个）")
                                .desired_width(220.0)
                                .font(egui::FontId::monospace(13.0)),
                        );
                        if ef.search.focus_input {
                            resp.request_focus();
                            ef.search.focus_input = false;
                        }
                        // query 变化：立即重搜（不跳转，避免打字时视图乱跳）
                        if resp.changed() && ef.search.query != ef.search.searched_query {
                            ef.rescan();
                        }
                        if ui
                            .small_button("▲")
                            .on_hover_text("上一个 (Shift+回车)")
                            .clicked()
                        {
                            go_prev = true;
                        }
                        if ui
                            .small_button("▼")
                            .on_hover_text("下一个 (回车)")
                            .clicked()
                        {
                            go_next = true;
                        }
                        let aa_resp = ui.checkbox(&mut ef.search.case_sensitive, "Aa")
                            .on_hover_text("区分大小写");
                        if aa_resp.changed() {
                            // 大小写模式切换：保持当前下标（越界则夹住）重搜
                            let prev = ef.search.current;
                            ef.rescan();
                            ef.search.current = prev.min(ef.search.matches.len().saturating_sub(1));
                        }
                        if ef.search.query.is_empty() {
                            // 不显示计数
                        } else if ef.search.matches.is_empty() {
                            ui.colored_label(Color32::GRAY, "无匹配");
                        } else {
                            ui.label(format!(
                                "{}/{}",
                                ef.search.current + 1,
                                ef.search.matches.len()
                            ));
                        }
                        if ui.small_button("✕").on_hover_text("关闭 (Esc)").clicked() {
                            ef.search.open = false;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            if ui.input(|i| i.modifiers.shift) {
                                go_prev = true;
                            } else {
                                go_next = true;
                            }
                        }
                    });
                    // Esc 关闭搜索栏的逻辑在 handle_global_keys（帧开始）处理
                    if go_prev || go_next {
                        if ef.search.query != ef.search.searched_query || ef.search.content_dirty {
                            ef.rescan();
                        }
                        if !ef.search.matches.is_empty() {
                            // 重搜后 current=0 即第一个匹配（已高亮），▼/▲ 从当前环形推进
                            let n = ef.search.matches.len();
                            ef.search.current = if go_next {
                                (ef.search.current + 1) % n
                            } else {
                                (ef.search.current + n - 1) % n
                            };
                            ef.search.goto_pending = true;
                        }
                    }
                }

                // ── 正文
                egui::ScrollArea::vertical().id_salt("file_editor_scroll").show(ui, |ui| {
                    let mut te_out = egui::TextEdit::multiline(&mut ef.content)
                        .font(egui::FontId::monospace(13.0))
                        .desired_width(f32::INFINITY)
                        .desired_rows(25)
                        .code_editor()
                        .show(ui);
                    // 用户编辑了正文：标记搜索需重算（搜索栏在上方，下一帧处理）
                    if te_out.response.changed() {
                        ef.search.content_dirty = true;
                    }
                    if ef.search.open && !ef.search.query.is_empty() && !ef.search.matches.is_empty() {
                        paint_search_highlights(ui, &te_out, &ef.search);
                        if ef.search.goto_pending {
                            ef.search.goto_pending = false;
                            jump_to_match(ui, &mut te_out, &ef.search);
                        }
                    }
                });
            });
        if save {
            let sftp = match &tab.kind {
                TabKind::Ssh { sftp: Some(s), .. } => s.clone(),
                _ => return,
            };
            let path = ef.path.clone();
            let content = ef.content.clone();
            ef.saving = true;
            ef.original = content.clone();
            if let Some(rt) = &tab.async_runtime {
                rt.spawn(async move {
                    let _ = crate::sftp::write_remote_file(&sftp, &path, content.as_bytes()).await;
                });
            }
            tab.set_status("已保存".into());
        }
        if close || !open {
            tab.editing_file = None;
        }
    }

    fn render_auth_prompts(&mut self, ctx: &egui::Context, active: usize) {
        let tab = &mut self.tabs[active];
        // 主机密钥确认
        if let Some(hk) = tab.hostkey_prompt() {
            let mut accept = false;
            let mut reject = false;
            let info = hk.info.clone();
            let known = hk.known.clone();
            egui::Window::new("主机密钥确认")
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .default_width(480.0)
                .show(ctx, |ui| {
                    if known.is_some() {
                        ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), "⚠ 警告：主机密钥与之前记录的不一致！可能存在中间人攻击。");
                    } else {
                        ui.label("首次连接此主机，请确认密钥指纹：");
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("算法: {}", info.key_type)).monospace());
                    ui.label(RichText::new(format!("指纹: {}", info.fingerprint)).monospace().strong());
                    if let Some(k) = &known {
                        ui.label(RichText::new(format!("旧指纹: {}", k.fingerprint)).monospace().color(Color32::GRAY));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("✓ 接受并保存").clicked() { accept = true; }
                        if ui.button("✕ 拒绝").clicked() { reject = true; }
                    });
                });
            if accept || reject {
                if let Some(reply) = hk.reply.take() {
                    let _ = reply.send(accept);
                }
                *tab.hostkey_prompt() = None;
            }
        }
        // 认证提示
        // 注意：输入缓冲必须用 tab 上的字段（跨帧保留），不能在渲染函数里新建 String，
        // 否则每帧被重置为空串，用户输入的文字下一帧就消失了（「输不了密码」）。
        if tab.auth_prompt().is_some() {
            let (kind, message, prompts) = {
                let p = tab.auth_prompt().as_ref().unwrap();
                (p.kind.clone(), p.message.clone(), p.prompts.clone())
            };
            if tab.auth_responses.len() != prompts.len() {
                tab.auth_responses = vec![String::new(); prompts.len()];
            }
            let mut ok = false;
            let mut cancel = false;
            egui::Window::new("认证")
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .default_width(400.0)
                .show(ctx, |ui| {
                    ui.label(&message);
                    ui.add_space(6.0);
                    match kind {
                        crate::ssh::AuthPromptKind::Password | crate::ssh::AuthPromptKind::KeyPassphrase => {
                            ui.horizontal(|ui| {
                                ui.label(if kind == crate::ssh::AuthPromptKind::Password { "密码:" } else { "口令:" });
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut tab.auth_input)
                                        .password(true)
                                        .desired_width(250.0),
                                );
                                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    ok = true;
                                }
                                // 只在没有其它控件持有焦点时抢焦点，避免每帧抢走
                                // 复选框的焦点（否则「保存密码」点不了/状态乱跳）
                                let any_focus = ui.memory(|m| m.focused().is_some());
                                if !any_focus {
                                    resp.request_focus();
                                }
                            });
                            ui.checkbox(&mut tab.auth_save, "保存密码");
                        }
                        crate::ssh::AuthPromptKind::KeyboardInteractive => {
                            for (i, (p, echo)) in prompts.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(p);
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut tab.auth_responses[i])
                                            .password(!echo)
                                            .desired_width(220.0),
                                    );
                                    if i == 0 {
                                        let any_focus = ui.memory(|m| m.focused().is_some());
                                        if !any_focus {
                                            resp.request_focus();
                                        }
                                    }
                                });
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("确定").clicked() { ok = true; }
                        if ui.button("取消").clicked() { cancel = true; }
                    });
                });
            // 认证提示期间关闭 IME：中文输入法激活时回车会被 IME 吞掉
            // （收不到 Key::Enter），密码框里就没法按回车提交。
            // 不能用 ViewportCommand::IMEAllowed —— egui 每帧依据
            // platform_output.ime 重新 set_ime_allowed，会把它覆盖掉，
            // 所以这里直接把本帧的 ime 需求清掉。
            ctx.output_mut(|o| o.ime = None);
            if ok {
                let resp = match kind {
                    crate::ssh::AuthPromptKind::KeyboardInteractive => {
                        crate::ssh::AuthResponse::KeyboardInteractive(tab.auth_responses.clone())
                    }
                    _ => crate::ssh::AuthResponse::Password(tab.auth_input.clone(), tab.auth_save),
                };
                if let Some(prompt) = tab.auth_prompt().as_mut() {
                    if let Some(reply) = prompt.reply.take() {
                        let _ = reply.send(resp);
                    }
                }
                *tab.auth_prompt() = None;
                tab.auth_input.clear();
                tab.auth_responses.clear();
                tab.auth_save = false;
            } else if cancel {
                if let Some(prompt) = tab.auth_prompt().as_mut() {
                    if let Some(reply) = prompt.reply.take() {
                        let _ = reply.send(crate::ssh::AuthResponse::Cancel);
                    }
                }
                *tab.auth_prompt() = None;
                tab.auth_input.clear();
                tab.auth_responses.clear();
                tab.auth_save = false;
            }
        }
    }

    fn render_close_confirms(&mut self, ctx: &egui::Context) {
        let mut to_close: Vec<usize> = Vec::new();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if !tab.confirm_close {
                continue;
            }
            let mut close = false;
            let mut cancel = false;
            let title = tab.title.clone();
            egui::Window::new("关闭标签页")
                .id(egui::Id::unique(("close_confirm", tab.id)))
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!("确定关闭「{title}」？连接将断开。"));
                    ui.horizontal(|ui| {
                        if ui.button("关闭").clicked() { close = true; }
                        if ui.button("取消").clicked() { cancel = true; }
                    });
                });
            if close {
                tab.confirm_close = false;
                to_close.push(i);
            } else if cancel {
                tab.confirm_close = false;
            }
        }
        for i in to_close.into_iter().rev() {
            self.close_tab(i);
        }
    }

    fn render_statusbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("statusbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let online = self.online_ids().len();
                ui.label(RichText::new(format!("会话: {} | 在线: {}", self.tabs.len(), online)).small());
                ui.separator();
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    if let Some(s) = tab.ssh_state() {
                        ui.colored_label(theme::status_color(s), RichText::new(s.label()).small());
                    }
                    if let TabKind::Ssh { profile, tunnel_states, .. } = &tab.kind {
                        let running = tunnel_states.values().filter(|t| t.running).count();
                        if running > 0 {
                            ui.separator();
                            ui.label(RichText::new(format!("隧道: {running}")).small());
                        }
                        ui.separator();
                        ui.label(RichText::new(format!("{}@{}:{}", profile.username, profile.host, profile.port)).small().color(Color32::GRAY));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.global_msg.is_empty() {
                        ui.label(RichText::new(&self.global_msg).small().color(Color32::from_rgb(0xe5, 0xc0, 0x7b)));
                    }
                    ui.label(RichText::new("FinalShell RS v1.0").small().color(Color32::GRAY));
                });
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // 主题/字号变化
        if self.current_theme != self.store.settings.theme {
            self.current_theme = self.store.settings.theme;
            theme::apply(&ctx, self.current_theme);
        }
        if (self.current_ui_font - self.store.settings.ui_font_size).abs() > 0.01 {
            self.current_ui_font = self.store.settings.ui_font_size;
            set_ui_font_size(&ctx, self.current_ui_font);
        }

        // 处理会话事件
        self.pump_tabs();

        // 快捷键
        self.handle_global_keys(&ctx);

        // 顶部菜单
        egui::Panel::top("menubar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("文件", |ui| {
                    if ui.button("新建连接…").clicked() {
                        self.conn_editor = Some(ConnEditor::new(ConnectionProfile::default(), true, &self.vault));
                        ui.close();
                    }
                    if ui.button("本地终端").clicked() {
                        self.open_local_tab(None, "本地终端".into());
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("导入连接…").clicked() {
                        self.handle_sidebar_action(SidebarAction::Import);
                        ui.close();
                    }
                    if ui.button("导出连接…").clicked() {
                        self.handle_sidebar_action(SidebarAction::Export);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("退出").clicked() {
                        self.quit_confirm = true;
                        ui.close();
                    }
                });
                ui.menu_button("视图", |ui| {
                    if ui.checkbox(&mut self.store.settings.show_sidebar, "侧边栏").changed() {
                        self.settings_changed = true;
                    }
                    if ui.checkbox(&mut self.store.settings.show_statusbar, "状态栏").changed() {
                        self.settings_changed = true;
                    }
                    if ui.checkbox(&mut self.show_snippets, "命令片段").changed() {}
                    ui.separator();
                    if ui.button("设置…").clicked() {
                        self.settings_open = true;
                        ui.close();
                    }
                });
                ui.menu_button("工具", |ui| {
                    if ui.button("✦ AI 设置…").clicked() {
                        self.open_ai_settings();
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("批量执行…").clicked() {
                        self.snippets_panel.batch_open = true;
                        self.show_snippets = true;
                        ui.close();
                    }
                    if ui.button("打开配置目录").clicked() {
                        let _ = open::that(&self.store.dir);
                        ui.close();
                    }
                    if ui.button("打开日志目录").clicked() {
                        std::fs::create_dir_all(self.store.logs_dir()).ok();
                        let _ = open::that(self.store.logs_dir());
                        ui.close();
                    }
                });
                ui.menu_button("帮助", |ui| {
                    if ui.button("关于").clicked() {
                        self.about_open = true;
                        ui.close();
                    }
                });
            });
        });

        // 左侧边栏
        if self.store.settings.show_sidebar {
            if self.store.settings.sidebar_collapsed {
                egui::Panel::left("sidebar_rail")
                    .exact_size(30.0)
                    .resizable(false)
                    .show(ui, |ui| {
                        if sidebar::show_rail(ui) {
                            self.store.settings.sidebar_collapsed = false;
                            self.settings_changed = true;
                        }
                    });
            } else {
            egui::Panel::left("sidebar")
                .default_size(240.0)
                .size_range(180.0..=400.0)
                .show(ui, |ui| {
                    if self.show_snippets {
                        let mut changed = false;
                        let send = super::snippets::show(ui, &mut self.snippets_panel, &mut self.store.snippets, &mut changed);
                        if changed {
                            self.snippets_changed = true;
                        }
                        if let Some(cmd) = send {
                            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                                tab.send_text(&cmd, true);
                            }
                        }
                        ui.separator();
                        if ui.button("← 返回连接列表").clicked() {
                            self.show_snippets = false;
                        }
                    } else {
                        let online = self.online_ids();
                        let action = sidebar::show(
                            ui,
                            &self.store.connections,
                            &mut self.sidebar_filter,
                            &online,
                            &mut self.collapsed_groups,
                            &mut self.local_group_collapsed,
                        );
                        if let Some(action) = action {
                            self.handle_sidebar_action(action);
                        }
                    }
                });
            }
        }

        // 状态栏
        if self.store.settings.show_statusbar {
            self.render_statusbar(ui);
        }

        // 中央
        self.render_central(ui);

        // 对话框们
        self.render_ai_windows(&ctx);
        self.render_dialogs(&ctx);

        // 保存设置
        if self.settings_changed {
            self.settings_changed = false;
            self.store.save_settings().ok();
        }
        if self.snippets_changed {
            self.snippets_changed = false;
            self.store.save_snippets().ok();
        }
        if self.ai_dirty {
            self.ai_dirty = false;
            if let Err(e) = self.ai_store.save(&self.store.dir) {
                log::warn!("保存 AI 会话失败: {e:#}");
            }
        }

        // 持续刷新（终端光标/监控）
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for tab in &mut self.tabs {
            tab.disconnect();
        }
        self.store.save_all().ok();
        self.ai_store.save(&self.store.dir).ok();
    }
}

impl App {
    fn handle_global_keys(&mut self, ctx: &egui::Context) {
        // 标签文本选区存在时，Ctrl+Shift+C（终端里习惯的复制键）也触发复制：
        // egui-winit 只把 Ctrl+C 转成 Event::Copy，Ctrl+Shift+C 仍是普通 Key 事件。
        let label_selection_active = ctx
            .plugin_opt::<egui::text_selection::LabelSelectionState>()
            .map(|p| p.lock().has_selection())
            .unwrap_or(false);
        if label_selection_active {
            let copy_shift_c = ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::C,
                )
            });
            if copy_shift_c {
                ctx.input_mut(|i| i.events.push(egui::Event::Copy));
            }
        }

        // Ctrl+F：文件编辑器内搜索（仅当编辑器窗口打开时消费，避免吞掉其他控件的按键）
        let editor_open = self
            .tabs
            .get(self.active_tab)
            .map(|t| t.editing_file.is_some())
            .unwrap_or(false);
        if editor_open {
            let mut toggle_search = false;
            ctx.input_mut(|i| {
                if i.consume_key(egui::Modifiers::CTRL, egui::Key::F) {
                    toggle_search = true;
                }
            });
            if toggle_search {
                if let Some(ef) = self.tabs[self.active_tab].editing_file.as_mut() {
                    ef.search.open = !ef.search.open;
                    if ef.search.open {
                        ef.search.focus_input = true;
                    }
                }
            }
            // Esc 关闭搜索栏：必须在帧开始处理 —— egui 默认会因 Esc 清空控件焦点，
            // 随后终端视图抢回键盘焦点并吞掉本帧所有按下按键，
            // 等到编辑器窗口渲染时就再也收不到 Esc 了。
            let search_open = self
                .tabs
                .get(self.active_tab)
                .and_then(|t| t.editing_file.as_ref())
                .map(|ef| ef.search.open)
                .unwrap_or(false);
            if search_open {
                let esc =
                    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                if esc {
                    if let Some(ef) = self.tabs[self.active_tab].editing_file.as_mut() {
                        ef.search.open = false;
                    }
                }
            }
        }

        // Ctrl+T 新建连接, Ctrl+W 关闭标签, Ctrl+Tab 切换
        let mut new_conn = false;
        let mut close_tab = false;
        let mut next_tab = false;
        let mut toggle_sftp = false;
        let mut toggle_monitor = false;
        let mut toggle_ai = false;
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::T) {
                new_conn = true;
            }
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::W) {
                close_tab = true;
            }
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab) {
                next_tab = true;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::F2) {
                toggle_sftp = true;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::F3) {
                toggle_monitor = true;
            }
            if i.consume_key(
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                egui::Key::A,
            ) {
                toggle_ai = true;
            }
        });
        if toggle_ai {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                if tab.is_ssh() {
                    tab.ai_open = !tab.ai_open;
                }
            }
        }
        if toggle_sftp {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.sftp_open = !tab.sftp_open;
                if tab.sftp_open {
                    sftp_panel::refresh_local(tab);
                    tab.sftp_refresh_pending = true;
                }
            }
        }
        if toggle_monitor {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.monitor_open = !tab.monitor_open;
            }
        }
        if new_conn {
            self.conn_editor = Some(ConnEditor::new(ConnectionProfile::default(), true, &self.vault));
        }
        if close_tab && !self.tabs.is_empty() {
            if self.store.settings.confirm_close {
                self.tabs[self.active_tab].confirm_close = true;
            } else {
                self.close_tab(self.active_tab);
            }
        }
        if next_tab && !self.tabs.is_empty() {
            self.active_tab = (self.active_tab + 1) % self.tabs.len();
            self.tabs[self.active_tab].has_activity = false;
        }
    }

    fn render_ai_windows(&mut self, ctx: &egui::Context) {
        let active = self.active_tab;
        let settings = self.store.settings.clone();
        let api_key = self
            .vault
            .decrypt_opt(&self.store.settings.ai_api_key_enc)
            .unwrap_or_default();
        let mut dirty = self.ai_dirty;
        let mut request_settings = false;
        {
            let Some(tab) = self.tabs.get_mut(active) else {
                return;
            };
            if tab.ai_open {
                ai_chat::show(
                    ctx,
                    tab,
                    &mut self.ai_store,
                    &settings,
                    &api_key,
                    &mut dirty,
                    &mut request_settings,
                );
            }
        }
        self.ai_dirty = dirty;
        if request_settings {
            self.open_ai_settings();
        }
    }

    fn render_dialogs(&mut self, ctx: &egui::Context) {
        // AI 设置
        if self.ai_settings_open {
            let mut open = true;
            let saved = ai_settings_window::show(ctx, &mut self.ai_settings_draft, &mut open);
            if saved {
                self.ai_settings_draft
                    .apply(&mut self.store.settings, &self.vault);
                self.settings_changed = true;
                self.ai_settings_open = false;
            } else if !open {
                self.ai_settings_open = false;
            }
        }

        // 进程详情窗口：对所有标签页渲染，避免切标签/关监控栏后弹窗消失
        for tab in &mut self.tabs {
            monitor_panel::show_proc_detail(ctx, tab);
        }

        // 连接编辑器
        if let Some(editor) = &mut self.conn_editor {
            let groups = self.store.groups();
            let result = editor.show(ctx, &groups);
            match result {
                Some(true) => {
                    editor.apply_secrets(&self.vault);
                    let profile = editor.profile.clone();
                    let is_new = editor.is_new;
                    if is_new {
                        self.store.connections.push(profile.clone());
                    } else if let Some(c) = self.store.find_mut(&profile.id) {
                        *c = profile.clone();
                    }
                    self.store.save_connections().ok();
                    self.conn_editor = None;
                    if self.editor_connect_after {
                        self.open_ssh_tab(profile);
                    }
                }
                Some(false) => {
                    self.conn_editor = None;
                }
                None => {}
            }
        }

        // 设置
        if self.settings_open {
            let mut changed = false;
            settings_window::show(ctx, &mut self.store.settings, &mut self.settings_open, &mut changed);
            if changed {
                self.settings_changed = true;
            }
        }

        // 片段编辑
        let mut snip_changed = false;
        super::snippets::edit_dialog(ctx, &mut self.snippets_panel, &mut self.store.snippets, &mut snip_changed);
        if snip_changed {
            self.snippets_changed = true;
        }

        // 批量执行
        let conns = self.store.connections.clone();
        if let Some((targets, cmd)) = super::snippets::batch_dialog(ctx, &mut self.snippets_panel, &conns) {
            let mut count = 0;
            for tab in &mut self.tabs {
                if let TabKind::Ssh { profile, state, .. } = &tab.kind {
                    if targets.contains(&profile.id) && state.is_connected() {
                        tab.send_text(&cmd, true);
                        count += 1;
                    }
                }
            }
            self.global_msg = format!("已在 {count} 个会话执行命令");
            self.snippets_panel.batch_open = false;
        }

        // 删除连接确认
        if let Some(id) = &self.delete_conn_confirm {
            let id = id.clone();
            let name = self.store.find(&id).map(|c| c.display_title()).unwrap_or_default();
            let mut ok = false;
            let mut cancel = false;
            egui::Window::new("删除连接").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                ui.label(format!("确定删除连接「{name}」？"));
                ui.horizontal(|ui| {
                    if ui.button("删除").clicked() { ok = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if ok {
                self.store.connections.retain(|c| c.id != id);
                self.store.save_connections().ok();
                self.delete_conn_confirm = None;
            } else if cancel {
                self.delete_conn_confirm = None;
            }
        }

        // 关于
        if self.about_open {
            let mut open = true;
            egui::Window::new("关于").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).collapsible(false).show(ctx, |ui| {
                ui.heading("FinalShell RS");
                ui.label("版本 1.0.0");
                ui.label("Rust 实现的 SSH 客户端 / SFTP 文件管理 / 服务器监控");
                ui.add_space(6.0);
                ui.label("技术栈: egui + russh + alacritty_terminal + tokio");
                ui.label("功能: SSH 终端、SFTP 双栏传输、服务器监控、端口转发、本地终端、命令片段、批量执行");
                ui.add_space(6.0);
                ui.label(RichText::new("无登录、无云同步，纯本地工具。").small().color(Color32::GRAY));
            });
            if !open {
                self.about_open = false;
            }
        }

        // 退出确认
        if self.quit_confirm {
            let mut ok = false;
            let mut cancel = false;
            egui::Window::new("退出").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).collapsible(false).show(ctx, |ui| {
                ui.label(format!("当前有 {} 个会话，确定退出？", self.tabs.len()));
                ui.horizontal(|ui| {
                    if ui.button("退出").clicked() { ok = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if ok {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if cancel {
                self.quit_confirm = false;
            }
        }
    }
}

/// 开关式小按钮：开启态用强调色填充，直观反映面板状态。
pub fn toggle_button(text: &str, on: bool) -> egui::Button<'static> {
    let btn = egui::Button::new(egui::RichText::new(text.to_owned()).small()).small();
    if on {
        btn.fill(egui::Color32::from_rgb(0x1f, 0x6f, 0xb5))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3b, 0x8e, 0xea)))
    } else {
        btn
    }
}

/// 在编辑器正文上绘制搜索匹配高亮（半透明覆盖层，不依赖 TextEdit 焦点）。
fn paint_search_highlights(
    ui: &egui::Ui,
    te_out: &egui::widgets::text_edit::TextEditOutput,
    search: &super::tab::FileSearch,
) {
    let font_id = egui::FontId::monospace(13.0);
    let row_height = ui.fonts_mut(|f| f.row_height(&font_id));
    let galley = &te_out.galley;
    // galley 内部坐标 → 屏幕坐标的平移量（与 TextEdit 内部 scroll_to_rect 的算法一致）
    let offset = te_out.galley_pos.to_vec2() - egui::vec2(galley.rect.left(), 0.0);
    let cur_idx = search.current.min(search.matches.len() - 1);
    // 高亮数量上限：避免超多匹配时绘制过慢
    let draw_cap = search.matches.len().min(1000);
    for (mi, &(sc, ec)) in search.matches.iter().enumerate().take(draw_cap) {
        let rect = match_rect(galley, sc, ec, row_height, offset);
        let Some(rect) = rect else { continue };
        let is_cur = mi == cur_idx;
        let fill = if is_cur {
            Color32::from_rgba_unmultiplied(0xe5, 0xc0, 0x7b, 110)
        } else {
            Color32::from_rgba_unmultiplied(0x3b, 0x8e, 0xea, 55)
        };
        ui.painter().rect_filled(rect, 2.0, fill);
        if is_cur {
            ui.painter().rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0, Color32::from_rgb(0xe5, 0xc0, 0x7b)),
                egui::StrokeKind::Inside,
            );
        }
    }
}

/// 跳转到当前匹配：选中该段文本（便于 Ctrl+C）并把视图滚到匹配处居中。
fn jump_to_match(
    ui: &egui::Ui,
    te_out: &mut egui::widgets::text_edit::TextEditOutput,
    search: &super::tab::FileSearch,
) {
    use egui::text::CCursor;

    let Some(&(sc, ec)) = search.matches.get(search.current.min(search.matches.len() - 1)) else {
        return;
    };
    let font_id = egui::FontId::monospace(13.0);
    let row_height = ui.fonts_mut(|f| f.row_height(&font_id));
    let galley = &te_out.galley;
    let offset = te_out.galley_pos.to_vec2() - egui::vec2(galley.rect.left(), 0.0);

    // 选中匹配段（下一帧 TextEdit 加载该状态；有焦点时会绘制原生选区）
    let range = egui::text::CCursorRange::two(CCursor::new(sc), CCursor::new(ec));
    te_out.state.cursor.set_char_range(Some(range));
    te_out.state.clone().store(ui.ctx(), te_out.response.id);

    if let Some(rect) = match_rect(galley, sc, ec, row_height, offset) {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
    }
}

/// 计算某个匹配段（字符索引 sc..ec）在屏幕坐标系中的高亮矩形。
/// 跨行匹配时只高亮首行剩余部分。
fn match_rect(
    galley: &egui::Galley,
    sc: usize,
    ec: usize,
    row_height: f32,
    offset: egui::Vec2,
) -> Option<egui::Rect> {
    use egui::text::CCursor;
    use egui::text_selection::text_cursor_state::cursor_rect;

    let r1 = cursor_rect(galley, &CCursor::new(sc), row_height);
    let r2 = cursor_rect(galley, &CCursor::new(ec), row_height);
    let same_row = (r2.min.y - r1.min.y).abs() < 0.5;
    let x_max = if same_row {
        r2.min.x
    } else {
        // 跨行匹配：高亮首行从匹配处到行尾
        let y_mid = (r1.min.y + r1.max.y) / 2.0;
        galley
            .rows
            .iter()
            .find(|row| row.min_y() <= y_mid && y_mid <= row.max_y())
            .map(|row| row.rect().right())
            .unwrap_or(r1.max.x + row_height * 3.0)
    };
    if x_max <= r1.min.x {
        return None;
    }
    Some(egui::Rect::from_min_max(
        egui::pos2(r1.min.x, r1.min.y) + offset,
        egui::pos2(x_max, r1.max.y) + offset,
    ))
}

/// 拖拽分隔条描边：拖拽/悬停时高亮。
pub(crate) fn drag_stroke(ui: &egui::Ui, resp: &egui::Response) -> egui::Stroke {
    if resp.dragged() {
        egui::Stroke::new(2.0, ui.visuals().selection.bg_fill)
    } else if resp.hovered() {
        egui::Stroke::new(2.0, ui.visuals().widgets.hovered.bg_fill)
    } else {
        egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
    }
}

fn set_ui_font_size(ctx: &egui::Context, size: f32) {
    let mut style = ctx.style_of(egui::Theme::Dark).as_ref().clone();
    for (_ts, font_id) in style.text_styles.iter_mut() {
        font_id.size = size;
    }
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

#[cfg(windows)]
unsafe fn windows_beep() {
    // MessageBeep(MB_OK)
    #[link(name = "user32")]
    extern "system" {
        fn MessageBeep(uType: u32) -> i32;
    }
    MessageBeep(0);
}
