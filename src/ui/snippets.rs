//! 命令片段面板 + 批量执行。

use crate::config::Snippet;
use egui::{Color32, RichText, Ui};

pub struct SnippetsPanel {
    pub editing: Option<Snippet>,
    pub is_new: bool,
    pub filter: String,
    /// 批量执行目标（连接 id 列表）
    pub batch_targets: Vec<String>,
    pub batch_command: String,
    pub batch_open: bool,
}

impl Default for SnippetsPanel {
    fn default() -> Self {
        Self {
            editing: None,
            is_new: false,
            filter: String::new(),
            batch_targets: Vec::new(),
            batch_command: String::new(),
            batch_open: false,
        }
    }
}

/// 渲染片段列表。返回 (发送到当前会话的片段, 是否请求批量执行)
pub fn show(
    ui: &mut Ui,
    panel: &mut SnippetsPanel,
    snippets: &mut Vec<Snippet>,
    changed: &mut bool,
) -> Option<String> {
    let mut send = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new("⚡ 命令片段").strong());
        if ui.small_button("＋").on_hover_text("新建片段").clicked() {
            panel.editing = Some(Snippet::default());
            panel.is_new = true;
        }
    });
    ui.add(egui::TextEdit::singleline(&mut panel.filter).hint_text("过滤…").desired_width(180.0));
    ui.separator();

    let filter = panel.filter.to_lowercase();
    let mut groups: Vec<String> = snippets.iter().map(|s| s.group.clone()).collect();
    groups.sort();
    groups.dedup();

    egui::ScrollArea::vertical().id_salt("snippets_list").show(ui, |ui| {
        for group in &groups {
            let items: Vec<usize> = snippets.iter().enumerate()
                .filter(|(_, s)| &s.group == group && (filter.is_empty() || s.name.to_lowercase().contains(&filter) || s.content.to_lowercase().contains(&filter)))
                .map(|(i, _)| i)
                .collect();
            if items.is_empty() {
                continue;
            }
            let header = if group.is_empty() { "未分组".to_string() } else { group.clone() };
            egui::CollapsingHeader::new(header).default_open(true).show(ui, |ui| {
                for i in items {
                    let s = &snippets[i];
                    let resp = ui.add(
                        egui::Label::new(RichText::new(&s.name).size(13.0))
                            .sense(egui::Sense::click())
                    );
                    if resp.clicked() {
                        send = Some(s.content.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button("发送到当前终端").clicked() {
                            send = Some(snippets[i].content.clone());
                            ui.close();
                        }
                        if ui.button("编辑").clicked() {
                            panel.editing = Some(snippets[i].clone());
                            panel.is_new = false;
                            ui.close();
                        }
                        if ui.button("删除").clicked() {
                            snippets.remove(i);
                            *changed = true;
                            ui.close();
                        }
                    });
                    let hover = snippets.get(i).map(|s| s.content.clone()).unwrap_or_default();
                    let _ = resp.on_hover_text(RichText::new(hover).monospace().small());
                }
            });
        }
    });

    ui.separator();
    if ui.button("⚡ 批量执行…").clicked() {
        panel.batch_open = true;
    }

    send
}

/// 片段编辑对话框
pub fn edit_dialog(ctx: &egui::Context, panel: &mut SnippetsPanel, snippets: &mut Vec<Snippet>, changed: &mut bool) {
    let Some(editing) = &mut panel.editing else { return };
    let mut open = true;
    let mut save = false;
    let mut cancel = false;
    egui::Window::new(if panel.is_new { "新建命令片段" } else { "编辑命令片段" })
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(420.0)
        .show(ctx, |ui| {
            egui::Grid::new("snippet_edit").num_columns(2).show(ui, |ui| {
                ui.label("名称:");
                ui.add(egui::TextEdit::singleline(&mut editing.name).desired_width(280.0));
                ui.end_row();
                ui.label("分组:");
                ui.add(egui::TextEdit::singleline(&mut editing.group).desired_width(280.0));
                ui.end_row();
            });
            ui.label("命令内容:");
            ui.add(
                egui::TextEdit::multiline(&mut editing.content)
                    .desired_rows(6)
                    .desired_width(400.0)
                    .font(egui::FontId::monospace(13.0))
                    .code_editor(),
            );
            ui.horizontal(|ui| {
                if ui.button("保存").clicked() {
                    save = true;
                }
                if ui.button("取消").clicked() {
                    cancel = true;
                }
            });
        });
    if save {
        if panel.is_new {
            snippets.push(editing.clone());
        } else if let Some(pos) = snippets.iter().position(|s| s.id == editing.id) {
            snippets[pos] = editing.clone();
        }
        *changed = true;
        panel.editing = None;
    }
    if cancel || !open {
        panel.editing = None;
    }
}

/// 批量执行对话框。返回需要执行的 (连接id列表, 命令)
pub fn batch_dialog(
    ctx: &egui::Context,
    panel: &mut SnippetsPanel,
    connections: &[crate::config::ConnectionProfile],
) -> Option<(Vec<String>, String)> {
    if !panel.batch_open {
        return None;
    }
    let mut result = None;
    let mut open = true;
    egui::Window::new("批量执行命令")
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut open)
        .collapsible(false)
        .default_width(450.0)
        .show(ctx, |ui| {
            ui.label("选择目标连接（在已连接的会话上执行）:");
            egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                for c in connections {
                    let mut checked = panel.batch_targets.contains(&c.id);
                    if ui.checkbox(&mut checked, format!("{} ({}@{})", c.display_title(), c.username, c.host)).changed() {
                        if checked {
                            panel.batch_targets.push(c.id.clone());
                        } else {
                            panel.batch_targets.retain(|x| x != &c.id);
                        }
                    }
                }
            });
            ui.separator();
            ui.label("命令:");
            ui.add(
                egui::TextEdit::multiline(&mut panel.batch_command)
                    .desired_rows(4)
                    .desired_width(420.0)
                    .font(egui::FontId::monospace(13.0)),
            );
            ui.horizontal(|ui| {
                if ui.button("▶ 执行").clicked() {
                    if !panel.batch_targets.is_empty() && !panel.batch_command.trim().is_empty() {
                        result = Some((panel.batch_targets.clone(), panel.batch_command.clone()));
                    }
                }
                if ui.button("关闭").clicked() {
                    panel.batch_open = false;
                }
            });
            ui.label(RichText::new("提示: 命令通过各会话的终端发送并回车执行。").small().color(Color32::GRAY));
        });
    if !open {
        panel.batch_open = false;
    }
    result
}
