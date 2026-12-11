//! 连接编辑器对话框。

use crate::config::{AuthMethod, ConnectionProfile, ProxyKind, TunnelKind, TunnelSpec};
use egui::{Color32, RichText};

/// 编辑器状态
pub struct ConnEditor {
    pub profile: ConnectionProfile,
    pub password_plain: String,
    pub passphrase_plain: String,
    pub proxy_password_plain: String,
    pub is_new: bool,
    pub advanced_open: bool,
    pub tunnels_open: bool,
    pub error: Option<String>,
}

impl ConnEditor {
    pub fn new(profile: ConnectionProfile, is_new: bool, vault: &crate::config::Vault) -> Self {
        let password_plain = vault.decrypt_opt(&profile.password_enc).unwrap_or_default();
        let passphrase_plain = vault.decrypt_opt(&profile.key_passphrase_enc).unwrap_or_default();
        let proxy_password_plain = vault.decrypt_opt(&profile.proxy.password_enc).unwrap_or_default();
        Self {
            profile,
            password_plain,
            passphrase_plain,
            proxy_password_plain,
            is_new,
            advanced_open: false,
            tunnels_open: false,
            error: None,
        }
    }

    /// 渲染。返回 Some(true)=保存, Some(false)=取消, None=继续编辑
    pub fn show(&mut self, ctx: &egui::Context, groups: &[String]) -> Option<bool> {
        let mut result = None;
        let mut open = true;
        egui::Window::new(if self.is_new { "新建连接" } else { "编辑连接" })
            .open(&mut open)
            .resizable(true)
            .default_width(520.0)
            .collapsible(false)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(500.0).show(ui, |ui| {
                    egui::Grid::new("conn_basic").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("名称:");
                        ui.add(egui::TextEdit::singleline(&mut self.profile.name).desired_width(300.0).hint_text("连接名称"));
                        ui.end_row();

                        ui.label("分组:");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.profile.group).desired_width(200.0).hint_text("如: 生产环境/数据库"));
                            egui::ComboBox::from_id_salt("group_select")
                                .selected_text("选择")
                                .width(60.0)
                                .show_ui(ui, |ui| {
                                    for g in groups {
                                        if ui.selectable_label(false, g).clicked() {
                                            self.profile.group = g.clone();
                                        }
                                    }
                                });
                        });
                        ui.end_row();

                        ui.label("主机:");
                        ui.add(egui::TextEdit::singleline(&mut self.profile.host).desired_width(300.0).hint_text("IP 或域名"));
                        ui.end_row();

                        ui.label("端口:");
                        ui.add(egui::DragValue::new(&mut self.profile.port).range(1..=65535));
                        ui.end_row();

                        ui.label("用户名:");
                        ui.add(egui::TextEdit::singleline(&mut self.profile.username).desired_width(200.0));
                        ui.end_row();

                        ui.label("认证方式:");
                        egui::ComboBox::from_id_salt("auth_method")
                            .selected_text(self.profile.auth.label())
                            .show_ui(ui, |ui| {
                                for m in AuthMethod::ALL {
                                    ui.selectable_value(&mut self.profile.auth, m, m.label());
                                }
                            });
                        ui.end_row();
                    });

                    ui.separator();

                    // 密码
                    if matches!(self.profile.auth, AuthMethod::Auto | AuthMethod::Password) {
                        ui.horizontal(|ui| {
                            ui.label("密码:");
                            ui.add(egui::TextEdit::singleline(&mut self.password_plain).password(true).desired_width(250.0).hint_text("留空则连接时提示"));
                        });
                    }

                    // 公钥
                    if matches!(self.profile.auth, AuthMethod::Auto | AuthMethod::PublicKey) {
                        ui.horizontal(|ui| {
                            ui.label("私钥文件:");
                            let mut path = self.profile.key_path.clone().unwrap_or_default();
                            ui.add(egui::TextEdit::singleline(&mut path).desired_width(250.0).hint_text("~/.ssh/id_rsa"));
                            self.profile.key_path = if path.is_empty() { None } else { Some(path) };
                            if ui.button("浏览…").clicked() {
                                if let Some(f) = rfd::FileDialog::new().pick_file() {
                                    self.profile.key_path = Some(f.to_string_lossy().into_owned());
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("密钥口令:");
                            ui.add(egui::TextEdit::singleline(&mut self.passphrase_plain).password(true).desired_width(250.0).hint_text("无口令留空"));
                        });
                    }

                    ui.separator();

                    // 高级
                    egui::CollapsingHeader::new("高级选项")
                        .default_open(self.advanced_open)
                        .show(ui, |ui| {
                            self.advanced_open = true;
                            egui::Grid::new("conn_adv").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                                ui.label("字符编码:");
                                egui::ComboBox::from_id_salt("charset")
                                    .selected_text(&self.profile.charset)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut self.profile.charset, "utf-8".into(), "UTF-8");
                                        ui.selectable_value(&mut self.profile.charset, "gbk".into(), "GBK");
                                    });
                                ui.end_row();

                                ui.label("终端类型:");
                                egui::ComboBox::from_id_salt("term_type")
                                    .selected_text(&self.profile.term_type)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut self.profile.term_type, "xterm-256color".into(), "xterm-256color");
                                        ui.selectable_value(&mut self.profile.term_type, "xterm".into(), "xterm");
                                        ui.selectable_value(&mut self.profile.term_type, "vt100".into(), "vt100");
                                        ui.selectable_value(&mut self.profile.term_type, "linux".into(), "linux");
                                    });
                                ui.end_row();

                                ui.label("保活间隔(秒):");
                                ui.add(egui::DragValue::new(&mut self.profile.keepalive_secs).range(0..=3600));
                                ui.end_row();

                                ui.label("配色方案:");
                                let current = self.profile.color_scheme.clone().unwrap_or_else(|| "默认".into());
                                egui::ComboBox::from_id_salt("scheme")
                                    .selected_text(current)
                                    .show_ui(ui, |ui| {
                                        if ui.selectable_label(self.profile.color_scheme.is_none(), "默认").clicked() {
                                            self.profile.color_scheme = None;
                                        }
                                        for s in crate::term::colors::all() {
                                            if ui.selectable_label(self.profile.color_scheme.as_deref() == Some(s.name), s.name).clicked() {
                                                self.profile.color_scheme = Some(s.name.to_string());
                                            }
                                        }
                                    });
                                ui.end_row();

                                ui.label("字号:");
                                let mut fs = self.profile.font_size.unwrap_or(0.0);
                                ui.add(egui::DragValue::new(&mut fs).range(0.0..=40.0).speed(0.5));
                                self.profile.font_size = if fs > 0.0 { Some(fs) } else { None };
                                ui.end_row();
                            });

                            ui.checkbox(&mut self.profile.auto_reconnect, "断线自动重连");
                            ui.checkbox(&mut self.profile.sftp_enabled, "连接后自动打开 SFTP");
                            ui.checkbox(&mut self.profile.monitor_enabled, "连接后自动启动监控");
                            ui.checkbox(&mut self.profile.log_enabled, "记录会话日志");

                            ui.label("连接后自动执行（每行一条）:");
                            ui.add(egui::TextEdit::multiline(&mut self.profile.startup_commands).desired_rows(3).desired_width(400.0).font(egui::FontId::monospace(13.0)));

                            ui.label("备注:");
                            ui.add(egui::TextEdit::multiline(&mut self.profile.notes).desired_rows(2).desired_width(400.0));

                            // 代理
                            ui.separator();
                            ui.label(RichText::new("代理").strong());
                            egui::ComboBox::from_id_salt("proxy_kind")
                                .selected_text(match self.profile.proxy.kind {
                                    ProxyKind::None => "无代理",
                                    ProxyKind::Socks5 => "SOCKS5",
                                    ProxyKind::HttpConnect => "HTTP CONNECT",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.profile.proxy.kind, ProxyKind::None, "无代理");
                                    ui.selectable_value(&mut self.profile.proxy.kind, ProxyKind::Socks5, "SOCKS5");
                                    ui.selectable_value(&mut self.profile.proxy.kind, ProxyKind::HttpConnect, "HTTP CONNECT");
                                });
                            if self.profile.proxy.kind != ProxyKind::None {
                                ui.horizontal(|ui| {
                                    ui.label("代理主机:");
                                    ui.add(egui::TextEdit::singleline(&mut self.profile.proxy.host).desired_width(150.0));
                                    ui.label("端口:");
                                    ui.add(egui::DragValue::new(&mut self.profile.proxy.port).range(1..=65535));
                                });
                                ui.horizontal(|ui| {
                                    ui.label("用户名:");
                                    ui.add(egui::TextEdit::singleline(&mut self.profile.proxy.username).desired_width(120.0));
                                    ui.label("密码:");
                                    ui.add(egui::TextEdit::singleline(&mut self.proxy_password_plain).password(true).desired_width(120.0));
                                });
                            }
                        });

                    // 隧道
                    egui::CollapsingHeader::new(format!("端口转发 ({})", self.profile.tunnels.len()))
                        .default_open(self.tunnels_open)
                        .show(ui, |ui| {
                            self.tunnels_open = true;
                            let mut to_remove = None;
                            for (i, t) in self.profile.tunnels.iter_mut().enumerate() {
                                ui.horizontal(|ui| {
                                    egui::ComboBox::from_id_salt(format!("tunnel_kind_{i}"))
                                        .selected_text(t.kind.label())
                                        .width(90.0)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut t.kind, TunnelKind::Local, "本地 (-L)");
                                            ui.selectable_value(&mut t.kind, TunnelKind::Remote, "远程 (-R)");
                                            ui.selectable_value(&mut t.kind, TunnelKind::Dynamic, "动态 (-D)");
                                        });
                                    ui.add(egui::TextEdit::singleline(&mut t.bind_host).desired_width(90.0));
                                    ui.add(egui::DragValue::new(&mut t.bind_port).range(0..=65535));
                                    if t.kind != TunnelKind::Dynamic {
                                        ui.label("→");
                                        ui.add(egui::TextEdit::singleline(&mut t.target_host).desired_width(90.0));
                                        ui.add(egui::DragValue::new(&mut t.target_port).range(1..=65535));
                                    }
                                    ui.checkbox(&mut t.enabled, "启用");
                                    if ui.small_button("✕").clicked() {
                                        to_remove = Some(i);
                                    }
                                });
                            }
                            if let Some(i) = to_remove {
                                self.profile.tunnels.remove(i);
                            }
                            if ui.button("＋ 添加转发").clicked() {
                                self.profile.tunnels.push(TunnelSpec::default());
                            }
                        });
                });

                if let Some(e) = &self.error {
                    ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), e);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("⎙ 保存").clicked() {
                        if self.profile.host.trim().is_empty() {
                            self.error = Some("主机不能为空".into());
                        } else if self.profile.username.trim().is_empty() {
                            self.error = Some("用户名不能为空".into());
                        } else {
                            result = Some(true);
                        }
                    }
                    if ui.button("取消").clicked() {
                        result = Some(false);
                    }
                    if !self.is_new && ui.button("⎆ 保存并连接").clicked() {
                        if self.profile.host.trim().is_empty() {
                            self.error = Some("主机不能为空".into());
                        } else {
                            result = Some(true);
                            // 标记需要连接（由调用方处理）
                        }
                    }
                });
            });
        if !open {
            return Some(false);
        }
        result
    }

    /// 应用加密字段
    pub fn apply_secrets(&mut self, vault: &crate::config::Vault) {
        self.profile.password_enc = if self.password_plain.is_empty() {
            None
        } else {
            Some(vault.encrypt(&self.password_plain))
        };
        self.profile.key_passphrase_enc = if self.passphrase_plain.is_empty() {
            None
        } else {
            Some(vault.encrypt(&self.passphrase_plain))
        };
        self.profile.proxy.password_enc = if self.proxy_password_plain.is_empty() {
            None
        } else {
            Some(vault.encrypt(&self.proxy_password_plain))
        };
    }
}
