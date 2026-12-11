//! 左侧连接树 + 命令片段侧栏。

use crate::config::ConnectionProfile;
use egui::{RichText, Ui};

/// 侧边栏动作
pub enum SidebarAction {
    Connect(String),
    Edit(String),
    Delete(String),
    Duplicate(String),
    NewConn,
    NewGroup(String),
    Import,
    Export,
    OpenLocal(Option<String>, String),
    ToggleSnippets,
    OpenSettings,
}

pub fn show(
    ui: &mut Ui,
    connections: &[ConnectionProfile],
    filter: &mut String,
    show_snippets: bool,
    online_ids: &std::collections::HashSet<String>,
) -> Option<SidebarAction> {
    let mut action = None;

    ui.horizontal(|ui| {
        ui.label(RichText::new("▣ 连接").strong().size(14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("＋").on_hover_text("新建连接").clicked() {
                action = Some(SidebarAction::NewConn);
            }
            if ui.small_button("⚙").on_hover_text("设置").clicked() {
                action = Some(SidebarAction::OpenSettings);
            }
            if ui.small_button("⚡").on_hover_text("命令片段").clicked() {
                action = Some(SidebarAction::ToggleSnippets);
            }
        });
    });

    let filter_resp = ui.add(
        egui::TextEdit::singleline(filter)
            .hint_text("搜索连接…（回车连接首个匹配）")
            .desired_width(ui.available_width()),
    );
    // 回车连接首个匹配项（键盘快捷路径）
    if filter_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !filter.trim().is_empty() {
        let fl = filter.to_lowercase();
        if let Some(c) = connections.iter().find(|c| {
            c.name.to_lowercase().contains(&fl) || c.host.to_lowercase().contains(&fl)
        }) {
            action = Some(SidebarAction::Connect(c.id.clone()));
        }
    }
    ui.separator();

    let filter_lc = filter.to_lowercase();
    let mut groups: Vec<String> = connections.iter().map(|c| c.group.clone()).collect();
    groups.sort();
    groups.dedup();

    egui::ScrollArea::vertical().id_salt("conn_tree").show(ui, |ui| {
        // 本地终端入口
        egui::CollapsingHeader::new(RichText::new("▣ 本地终端").size(13.0))
            .default_open(false)
            .show(ui, |ui| {
                for (name, cmd) in crate::local_pty::available_shells() {
                    if ui.add(egui::Label::new(RichText::new(name).size(13.0)).sense(egui::Sense::click())).clicked() {
                        action = Some(SidebarAction::OpenLocal(Some(cmd.to_string()), name.to_string()));
                    }
                }
            });

        for group in &groups {
            let items: Vec<&ConnectionProfile> = connections.iter()
                .filter(|c| &c.group == group && (filter_lc.is_empty() || c.name.to_lowercase().contains(&filter_lc) || c.host.to_lowercase().contains(&filter_lc)))
                .collect();
            if items.is_empty() {
                continue;
            }
            let header = if group.is_empty() { "未分组".to_string() } else { group.clone() };
            egui::CollapsingHeader::new(RichText::new(format!("▤ {header}")).size(13.0))
                .default_open(true)
                .show(ui, |ui| {
                    for c in items {
                        let online = online_ids.contains(&c.id);
                        let dot = if online { "●" } else { "○" };
                        let label = format!("{dot} {}", c.display_title());
                        let resp = ui.add(
                            egui::Label::new(RichText::new(label).size(13.0))
                                .sense(egui::Sense::click())
                        );
                        if resp.double_clicked() {
                            action = Some(SidebarAction::Connect(c.id.clone()));
                        }
                        if resp.clicked() && ui.input(|i| i.modifiers.ctrl) {
                            action = Some(SidebarAction::Connect(c.id.clone()));
                        }
                        resp.context_menu(|ui| {
                            if ui.button("⎆ 连接").clicked() {
                                action = Some(SidebarAction::Connect(c.id.clone()));
                                ui.close();
                            }
                            if ui.button("✎ 编辑").clicked() {
                                action = Some(SidebarAction::Edit(c.id.clone()));
                                ui.close();
                            }
                            if ui.button("⧉ 复制").clicked() {
                                action = Some(SidebarAction::Duplicate(c.id.clone()));
                                ui.close();
                            }
                            if ui.button("⌫ 删除").clicked() {
                                action = Some(SidebarAction::Delete(c.id.clone()));
                                ui.close();
                            }
                        });
                        let _ = resp.on_hover_text(format!("{}@{}:{}\n双击连接", c.username, c.host, c.port));
                    }
                });
        }
    });

    ui.separator();
    ui.horizontal(|ui| {
        if ui.small_button("导入").clicked() {
            action = Some(SidebarAction::Import);
        }
        if ui.small_button("导出").clicked() {
            action = Some(SidebarAction::Export);
        }
    });

    let _ = show_snippets;
    action
}
