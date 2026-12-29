//! SFTP 双栏文件管理面板 UI。

use crate::sftp::{self, FileEntry};
use crate::ui::tab::{DirSizeState, EditingFile, FileSearch, Tab, TabKind, LOCAL_DIR_SIZE_PREFIX};
use egui::{Color32, RichText, ScrollArea, Sense, Ui};
use std::path::PathBuf;

/// 发起目录大小计算（远程）：点击大小列的「计算」触发。
fn start_dir_size(tab: &mut Tab, sftp: &crate::sftp::SftpRef, path: &str) {
    if matches!(tab.sftp.dir_sizes.get(path), Some(DirSizeState::Calculating)) {
        return; // 已在计算中
    }
    let Some(rt) = tab.async_runtime.clone() else { return };
    tab.sftp.dir_sizes.insert(path.to_string(), DirSizeState::Calculating);
    let (tx, rx) = std::sync::mpsc::channel();
    let sftp2 = sftp.clone();
    let p = path.to_string();
    rt.spawn(async move {
        let r = sftp::dir_size(&sftp2, &p).await;
        let _ = tx.send(r);
    });
    tab.sftp.pending_dir_sizes.push((path.to_string(), rx));
}

/// 发起目录大小计算（本地，后台线程遍历）。
fn start_dir_size_local(tab: &mut Tab, path: &str) {
    if matches!(tab.sftp.dir_sizes.get(path), Some(DirSizeState::Calculating)) {
        return;
    }
    tab.sftp.dir_sizes.insert(path.to_string(), DirSizeState::Calculating);
    let (tx, rx) = std::sync::mpsc::channel();
    let p = PathBuf::from(path);
    std::thread::spawn(move || {
        let r = sftp::dir_size_local(&p);
        let _ = tx.send(r);
    });
    tab.sftp.pending_dir_sizes.push((path.to_string(), rx));
}

/// 大小列单元格展示状态：(文本, 颜色, 是否可点击, 悬停提示)
fn dir_size_cell(state: Option<&DirSizeState>) -> (String, Option<Color32>, bool, &'static str) {
    match state {
        Some(DirSizeState::Calculating) => ("计算中…".into(), Some(Color32::GRAY), false, "正在递归统计…"),
        Some(DirSizeState::Done(n)) => (sftp::human_size(*n), None, true, "点击重新计算文件夹大小"),
        Some(DirSizeState::Failed) => ("计算失败".into(), Some(Color32::from_rgb(0xf1, 0x4c, 0x4c)), true, "计算失败，点击重试"),
        None => ("计算".into(), Some(Color32::from_rgb(0x3b, 0x8e, 0xea)), true, "点击计算文件夹大小"),
    }
}

/// 渲染 SFTP 面板（底部）。返回需要异步执行的操作。
pub fn show(ui: &mut Ui, tab: &mut Tab, confirm_delete: bool) {
    let sftp = match &tab.kind {
        TabKind::Ssh { sftp: Some(s), .. } => s.clone(),
        TabKind::Ssh { sftp_error: Some(e), .. } => {
            ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), format!("SFTP 不可用: {e}"));
            if ui.button("重试").clicked() {
                if let TabKind::Ssh { session, .. } = &tab.kind {
                    session.send(crate::ssh::SessionCmd::OpenSftp);
                }
            }
            return;
        }
        _ => {
            ui.label("SFTP 未就绪…");
            return;
        }
    };

    // 接收 home 路径
    if let Some(rx) = &tab.pending_home {
        if let Ok(home) = rx.try_recv() {
            tab.sftp.remote_path = home;
            tab.sftp_refresh_pending = true;
            tab.pending_home = None;
        }
    }

    // 工具栏
    ui.horizontal(|ui| {
        ui.label(RichText::new("▤ SFTP").strong());
        ui.separator();
        if ui.button("⟳ 刷新").clicked() {
            tab.sftp_refresh_pending = true;
            refresh_local(tab);
        }
        ui.checkbox(&mut tab.sftp.show_hidden, "隐藏文件");
        if ui.add(crate::ui::app::toggle_button("本地", tab.sftp.show_local)).on_hover_text("显示/隐藏本地文件栏").clicked() {
            tab.sftp.show_local = !tab.sftp.show_local;
            if tab.sftp.show_local {
                refresh_local(tab);
            }
        }
        ui.separator();
        if ui.button("⬆ 上传").clicked() {
            upload_selected(ui, tab, &sftp);
        }
        if ui.button("⬇ 下载").clicked() {
            download_selected(tab, &sftp);
        }
        ui.separator();
        if ui.button("＋ 新建目录").clicked() {
            mkdir_dialog(tab, &sftp);
        }
        if ui.button("✎ 重命名").clicked() {
            rename_dialog(tab, &sftp);
        }
        if ui.button("⌫ 删除").clicked() {
            delete_selected(tab, &sftp, confirm_delete);
        }
        if ui.button("⚿ 权限").clicked() {
            chmod_dialog(tab, &sftp);
        }
        ui.separator();
        if ui.button("✎ 编辑").clicked() {
            edit_selected(tab, &sftp);
        }
        // 传输队列摘要
        if let Some(tm) = &tab.transfers {
            let active = tm.active_count();
            if active > 0 {
                ui.separator();
                ui.label(RichText::new(format!("传输中: {active}")).color(Color32::from_rgb(0xe5, 0xc0, 0x7b)));
                if ui.small_button("清空已完成").clicked() {
                    tm.clear_finished();
                }
            }
        }
    });
    ui.separator();

    // Java 版式：左目录树 + 右文件列表（本地栏可选）
    let avail_h = ui.available_height();
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let tree_w = tab.sftp.tree.width.clamp(140.0, 400.0);
        ui.allocate_ui_with_layout(egui::vec2(tree_w, avail_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            tree_pane(ui, tab, &sftp);
        });
        // 树宽拖拽条
        let sep = ui.allocate_response(egui::vec2(5.0, avail_h), egui::Sense::click_and_drag());
        if sep.hovered() || sep.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let stroke = if sep.dragged() || sep.hovered() {
            egui::Stroke::new(2.0, ui.visuals().widgets.hovered.bg_fill)
        } else {
            egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
        };
        ui.painter().vline(sep.rect.center().x, sep.rect.y_range(), stroke);
        if sep.dragged() {
            let d = ui.input(|i| i.pointer.delta().x);
            tab.sftp.tree.width = (tab.sftp.tree.width + d).clamp(140.0, 400.0);
        }
        let rest_w = ui.available_width();
        if tab.sftp.show_local {
            let half = (rest_w - 6.0) / 2.0;
            ui.allocate_ui_with_layout(egui::vec2(half, avail_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                remote_pane(ui, tab, &sftp);
            });
            ui.separator();
            ui.allocate_ui_with_layout(egui::vec2(half, avail_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                local_pane(ui, tab);
            });
        } else {
            ui.allocate_ui_with_layout(egui::vec2(rest_w, avail_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                remote_pane(ui, tab, &sftp);
            });
        }
    });

    // 传输队列详情
    if let Some(tm) = &tab.transfers {
        let tasks = tm.tasks.lock().unwrap().clone();
        if !tasks.is_empty() {
            ui.separator();
            ScrollArea::vertical().max_height(100.0).show(ui, |ui| {
                for t in tasks.iter().rev().take(20) {
                    ui.horizontal(|ui| {
                        let dir = match t.direction {
                            crate::sftp::transfer::TransferDirection::Upload => "⬆",
                            crate::sftp::transfer::TransferDirection::Download => "⬇",
                        };
                        ui.label(dir);
                        ui.label(&t.name);
                        let status = t.status();
                        match status {
                            crate::sftp::transfer::TransferStatus::Running => {
                                ui.add(egui::ProgressBar::new(t.progress()).desired_width(120.0));
                                ui.label(t.speed_human());
                                if ui.small_button("取消").clicked() {
                                    tm.cancel(t.id);
                                }
                            }
                            crate::sftp::transfer::TransferStatus::Done => {
                                ui.colored_label(Color32::from_rgb(0x23, 0xd1, 0x8b), "完成");
                            }
                            crate::sftp::transfer::TransferStatus::Failed => {
                                ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), t.error().unwrap_or_else(|| "失败".into()));
                            }
                            crate::sftp::transfer::TransferStatus::Cancelled => {
                                ui.colored_label(Color32::GRAY, "已取消");
                            }
                            crate::sftp::transfer::TransferStatus::Pending => {
                                ui.label("等待");
                            }
                        }
                    });
                }
            });
        }
    }
}

/// 可选中行：先占位画底色，再在同一矩形内绘制内容。
///
/// egui 的 painter 是追加式的，行内容画完后再 `rect_filled` 会盖住文字；
/// 这里预先分配整行矩形并先画背景，子 UI 的文字随后绘制，因此永远在底色之上。
fn selectable_row(
    ui: &mut Ui,
    selected: bool,
    add_contents: impl FnOnce(&mut Ui),
) -> egui::Response {
    let row_h = 19.0;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&response, selected);
        if selected || response.hovered() {
            ui.painter().rect_filled(rect, 3.0, visuals.weak_bg_fill);
        }
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(egui::vec2(3.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(rect);
        // 关掉标签可选：否则行内 Label 自带 click+drag 感应且在行矩形之上，
        // 命中测试会把悬停/点击判给文字而不是整行（表现为点不中行）
        child.style_mut().interaction.selectable_labels = false;
        add_contents(&mut child);
    }
    response
}

/// 文件类型描述（对齐 Java 版「类型」列）
fn file_kind(e: &FileEntry) -> &'static str {
    if e.is_dir {
        "文件夹"
    } else if e.is_symlink {
        "链接"
    } else {
        "文件"
    }
}

/// 目录树：懒加载子目录，点击目录切换右侧列表。
fn tree_pane(ui: &mut Ui, tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("▤ 目录").strong().small());
        if ui.small_button("⟳").on_hover_text("刷新树").clicked() {
            tab.sftp.tree.root.loaded = false;
            tab.sftp.tree.root.children.clear();
            tab.sftp.tree.root.expanded = true;
        }
    });
    ui.separator();

    // 根节点懒加载
    if !tab.sftp.tree.root.loaded && !tab.sftp.tree.root.loading {
        request_children(&mut tab.sftp.tree.root, sftp, tab.async_runtime.as_ref());
    }
    let cur_path = tab.sftp.remote_path.clone();
    let mut goto: Option<String> = None;
    egui::ScrollArea::vertical().id_salt("sftp_tree").auto_shrink([false, false]).show(ui, |ui| {
        draw_node(ui, &mut tab.sftp.tree.root, sftp, tab.async_runtime.as_ref(), &cur_path, &mut goto, 0);
    });
    if let Some(p) = goto {
        tab.sftp.remote_path = p;
        tab.sftp_refresh_pending = true;
        tab.sftp.remote_selected.clear();
    }
}

/// 递归绘制树节点
fn draw_node(
    ui: &mut Ui,
    node: &mut crate::ui::tab::TreeNode,
    sftp: &crate::sftp::SftpRef,
    rt: Option<&tokio::runtime::Handle>,
    cur_path: &str,
    goto: &mut Option<String>,
    depth: usize,
) {
    // 接收异步子目录结果
    if let Some(rx) = &node.rx {
        if let Ok(r) = rx.try_recv() {
            node.loading = false;
            node.loaded = true;
            node.rx = None;
            if let Ok(entries) = r {
                node.children = entries.iter()
                    .filter(|e| e.is_dir && e.name != "." && e.name != "..")
                    .map(|e| crate::ui::tab::TreeNode {
                        path: e.path.clone(),
                        name: e.name.clone(),
                        expanded: false,
                        loaded: false,
                        loading: false,
                        children: Vec::new(),
                        rx: None,
                    })
                    .collect();
            }
        }
    }

    let is_cur = node.path == cur_path;
    let arrow = if node.expanded { "▾" } else { "▸" };
    let indent = depth as f32 * 12.0;
    let txt_color = if is_cur { Color32::WHITE } else { Color32::from_rgb(0x6f, 0xb3, 0xf2) };
    // 先分配整行并画底色，再在行内画文字 —— 保证高亮不覆盖文字
    let name = node.name.clone();
    let resp = selectable_row(ui, is_cur, |ui| {
        ui.add_space(indent);
        ui.add(egui::Label::new(RichText::new(format!("{arrow} {name}")).small().color(txt_color)).truncate());
    });
    if resp.clicked() {
        node.expanded = !node.expanded;
        if node.expanded && !node.loaded && !node.loading {
            request_children(node, sftp, rt);
        }
        *goto = Some(node.path.clone());
    }
    resp.on_hover_text(&node.path);

    if node.expanded {
        if node.loading {
            ui.horizontal(|ui| { ui.add_space(indent + 14.0); ui.spinner(); });
        }
        for child in &mut node.children {
            draw_node(ui, child, sftp, rt, cur_path, goto, depth + 1);
        }
    }
}

/// 发起子目录异步加载
fn request_children(node: &mut crate::ui::tab::TreeNode, sftp: &crate::sftp::SftpRef, rt: Option<&tokio::runtime::Handle>) {
    let Some(rt) = rt else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    let sftp2 = sftp.clone();
    let path = node.path.clone();
    node.loading = true;
    node.rx = Some(rx);
    rt.spawn(async move {
        let r = sftp::list_remote(&sftp2, &path, false).await;
        let _ = tx.send(r);
    });
}

fn remote_pane(ui: &mut Ui, tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("远程").strong().color(Color32::from_rgb(0x3b, 0x8e, 0xea)));
        if tab.sftp.editing_remote_path.is_some() {
            let mut edit = tab.sftp.editing_remote_path.clone().unwrap();
            let resp = ui.add(egui::TextEdit::singleline(&mut edit).desired_width(250.0));
            let confirm = (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.small_button("✓").clicked();
            if confirm {
                tab.sftp.remote_path = edit;
                tab.sftp.editing_remote_path = None;
                tab.sftp_refresh_pending = true;
            } else {
                tab.sftp.editing_remote_path = Some(edit);
            }
        } else {
            let path_label = ui.add(egui::Label::new(RichText::new(&tab.sftp.remote_path).monospace()).sense(Sense::click()));
            if path_label.clicked() {
                tab.sftp.editing_remote_path = Some(tab.sftp.remote_path.clone());
            }
            path_label.on_hover_text("点击编辑路径");
        }
        if ui.small_button("⌂").on_hover_text("主目录").clicked() {
            let sftp2 = sftp.clone();
            if let Some(rt) = &tab.async_runtime {
                let (tx, rx) = std::sync::mpsc::channel();
                rt.spawn(async move {
                    let home = sftp::remote_home(&sftp2).await;
                    let _ = tx.send(home);
                });
                tab.pending_home = Some(rx);
            }
        }
        if ui.small_button("⬆").on_hover_text("上级目录").clicked() {
            tab.sftp.remote_path = sftp::normalize_remote(&tab.sftp.remote_path, "..");
            tab.sftp_refresh_pending = true;
        }
    });

    if tab.sftp.remote_loading {
        ui.spinner();
        ui.label("加载中…");
        return;
    }
    if let Some(e) = &tab.sftp.remote_error {
        ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), e);
    }

    // 表头（可点击排序）：名称 / 大小 / 类型 / 修改时间 / 权限 / 用户组
    let cols: [(&str, f32); 6] = [("名称", 210.0), ("大小", 78.0), ("类型", 62.0), ("修改时间", 126.0), ("权限", 92.0), ("用户/用户组", 100.0)];
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, (name, w)) in cols.iter().enumerate() {
            let arrow = if tab.sftp.sort_col == i { if tab.sftp.sort_asc { " ▲" } else { " ▼" } } else { "" };
            let label = egui::Label::new(RichText::new(format!("{name}{arrow}")).strong().small()).sense(Sense::click());
            if ui.add_sized([*w, 18.0], label).clicked() {
                if tab.sftp.sort_col == i {
                    tab.sftp.sort_asc = !tab.sftp.sort_asc;
                } else {
                    tab.sftp.sort_col = i;
                    tab.sftp.sort_asc = true;
                }
            }
        }
    });
    ui.separator();

    // 排序后的索引（保持与 remote_selected 的原索引对应）
    let mut order: Vec<usize> = (0..tab.sftp.remote_entries.len()).collect();
    {
        let e = &tab.sftp.remote_entries;
        let col = tab.sftp.sort_col;
        let asc = tab.sftp.sort_asc;
        order.sort_by(|&a, &b| {
            // 目录始终排前
            let d = e[b].is_dir.cmp(&e[a].is_dir);
            if d != std::cmp::Ordering::Equal {
                return d;
            }
            let ord = match col {
                1 => e[a].size.cmp(&e[b].size),
                2 => file_kind(&e[a]).cmp(file_kind(&e[b])),
                3 => e[a].mtime.cmp(&e[b].mtime),
                4 => e[a].permissions.cmp(&e[b].permissions),
                5 => e[a].user.cmp(&e[b].user),
                _ => e[a].name.to_lowercase().cmp(&e[b].name.to_lowercase()),
            };
            if asc { ord } else { ord.reverse() }
        });
    }
    let entries = tab.sftp.remote_entries.clone();
    let selected = tab.sftp.remote_selected.clone();
    ScrollArea::vertical().id_salt("remote_files").show(ui, |ui| {
        // ".." 项
        let up_resp = ui.add(egui::Label::new(RichText::new("▤ ..").monospace()).sense(Sense::click()));
        if up_resp.double_clicked() {
            tab.sftp.remote_path = sftp::normalize_remote(&tab.sftp.remote_path, "..");
            tab.sftp_refresh_pending = true;
        }
        for &i in &order {
            let entry = &entries[i];
            let is_sel = selected.contains(&i);
            let icon = if entry.is_dir { "▤" } else if entry.is_symlink { "⊙" } else { "▫" };
            let text = format!("{icon} {}", entry.name);
            let mut rt = RichText::new(text).monospace();
            if entry.is_dir {
                rt = rt.color(Color32::from_rgb(0x3b, 0x8e, 0xea));
            }
            let owner = match (&entry.user, &entry.group) {
                (Some(u), Some(g)) if !u.is_empty() && !g.is_empty() => format!("{u}/{g}"),
                (Some(u), _) if !u.is_empty() => u.clone(),
                _ => format!("{}:{}", entry.uid.unwrap_or(0), entry.gid.unwrap_or(0)),
            };
            let kind = file_kind(entry);
            let mtime = entry.mtime_string();
            let perm = entry.perm_string();
            // 大小列：目录显示「计算」入口（点击后递归统计），文件显示实际大小
            let (size_h, size_color, size_clickable, size_hover) = if entry.is_dir {
                dir_size_cell(tab.sftp.dir_sizes.get(&entry.path))
            } else {
                (entry.size_human(), None, false, "")
            };
            let mut size_rt = RichText::new(size_h).monospace().small();
            if let Some(c) = size_color {
                size_rt = size_rt.color(c);
            }
            let size_clickable = size_clickable && entry.is_dir;
            let entry_path = entry.path.clone();
            let mut size_clicked = false;
            let mut size_double_clicked = false;
            let resp = selectable_row(ui, is_sel, |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_sized([210.0, 18.0], egui::Label::new(rt).truncate());
                if size_clickable {
                    let r = ui.add_sized(
                        [78.0, 18.0],
                        egui::Label::new(size_rt).sense(Sense::click()),
                    );
                    if r.clicked() {
                        size_clicked = true;
                    }
                    if r.double_clicked() {
                        size_double_clicked = true;
                    }
                    r.on_hover_text(size_hover);
                } else {
                    ui.add_sized([78.0, 18.0], egui::Label::new(size_rt));
                }
                ui.add_sized([62.0, 18.0], egui::Label::new(RichText::new(kind).small()));
                ui.add_sized([126.0, 18.0], egui::Label::new(RichText::new(mtime).monospace().small()));
                ui.add_sized([92.0, 18.0], egui::Label::new(RichText::new(perm).monospace().small()));
                ui.add_sized([100.0, 18.0], egui::Label::new(RichText::new(owner).small().color(Color32::GRAY)));
            });
            if size_double_clicked {
                // 双击大小列：只（重新）计算，不进入目录
                if entry.is_dir {
                    start_dir_size(tab, sftp, &entry_path);
                }
            } else {
                if resp.clicked() {
                    if ui.input(|i| i.modifiers.ctrl) {
                        if is_sel {
                            tab.sftp.remote_selected.retain(|&x| x != i);
                        } else {
                            tab.sftp.remote_selected.push(i);
                        }
                    } else if ui.input(|i| i.modifiers.shift) {
                        if let Some(&last) = tab.sftp.remote_selected.last() {
                            let (a, b) = (last.min(i), last.max(i));
                            tab.sftp.remote_selected = (a..=b).collect();
                        } else {
                            tab.sftp.remote_selected = vec![i];
                        }
                    } else {
                        tab.sftp.remote_selected = vec![i];
                    }
                }
                if resp.double_clicked() {
                    if entry.is_dir {
                        tab.sftp.remote_path = entry.path.clone();
                        tab.sftp_refresh_pending = true;
                        tab.sftp.remote_selected.clear();
                    } else {
                        // 双击文件 → 编辑
                        start_edit(tab, sftp, entry);
                    }
                }
            }
            if size_clicked && !size_double_clicked && entry.is_dir {
                start_dir_size(tab, sftp, &entry_path);
            }
            resp.on_hover_text(&entry.path);
        }
    });
}

fn local_pane(ui: &mut Ui, tab: &mut Tab) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("本地").strong().color(Color32::from_rgb(0x23, 0xd1, 0x8b)));
        if tab.sftp.editing_local_path.is_some() {
            let mut edit = tab.sftp.editing_local_path.clone().unwrap();
            let resp = ui.add(egui::TextEdit::singleline(&mut edit).desired_width(250.0));
            let confirm = (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.small_button("✓").clicked();
            if confirm {
                tab.sftp.local_path = edit;
                tab.sftp.editing_local_path = None;
                refresh_local(tab);
            } else {
                tab.sftp.editing_local_path = Some(edit);
            }
        } else {
            let path_label = ui.add(egui::Label::new(RichText::new(&tab.sftp.local_path).monospace()).sense(Sense::click()));
            if path_label.clicked() {
                tab.sftp.editing_local_path = Some(tab.sftp.local_path.clone());
            }
        }
        if ui.small_button("⌂").on_hover_text("主目录").clicked() {
            tab.sftp.local_path = dirs::home_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into());
            refresh_local(tab);
        }
        if ui.small_button("⬆").on_hover_text("上级目录").clicked() {
            let p = PathBuf::from(&tab.sftp.local_path);
            if let Some(parent) = p.parent() {
                tab.sftp.local_path = parent.to_string_lossy().into_owned();
                refresh_local(tab);
            }
        }
        if ui.small_button("▤").on_hover_text("浏览…").clicked() {
            if let Some(dir) = rfd::FileDialog::new().set_directory(&tab.sftp.local_path).pick_folder() {
                tab.sftp.local_path = dir.to_string_lossy().into_owned();
                refresh_local(tab);
            }
        }
    });

    if let Some(e) = &tab.sftp.local_error {
        ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), e);
    }

    ui.horizontal(|ui| {
        ui.add_sized([200.0, 18.0], egui::Label::new(RichText::new("名称").strong()));
        ui.add_sized([80.0, 18.0], egui::Label::new(RichText::new("大小").strong()));
        ui.add_sized([120.0, 18.0], egui::Label::new(RichText::new("修改时间").strong()));
    });
    ui.separator();

    let entries = tab.sftp.local_entries.clone();
    let selected = tab.sftp.local_selected.clone();
    ScrollArea::vertical().id_salt("local_files").show(ui, |ui| {
        for (i, entry) in entries.iter().enumerate() {
            let is_sel = selected.contains(&i);
            let icon = if entry.is_dir { "▤" } else { "▫" };
            let text = format!("{icon} {}", entry.name);
            let mut rt = RichText::new(text).monospace();
            if entry.is_dir {
                rt = rt.color(Color32::from_rgb(0x23, 0xd1, 0x8b));
            }
            let mtime = entry.mtime_string();
            // 大小列：目录同样提供「计算」入口（本地 key 加前缀避免与远程撞 key）
            let local_key = format!("{LOCAL_DIR_SIZE_PREFIX}{}", entry.path);
            let (size_h, size_color, size_clickable, size_hover) = if entry.is_dir {
                dir_size_cell(tab.sftp.dir_sizes.get(&local_key))
            } else {
                (entry.size_human(), None, false, "")
            };
            let mut size_rt = RichText::new(size_h).monospace().small();
            if let Some(c) = size_color {
                size_rt = size_rt.color(c);
            }
            let entry_path = entry.path.clone();
            let mut size_clicked = false;
            let mut size_double_clicked = false;
            let resp = selectable_row(ui, is_sel, |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_sized([200.0, 18.0], egui::Label::new(rt).truncate());
                if entry.is_dir && size_clickable {
                    let r = ui.add_sized(
                        [80.0, 18.0],
                        egui::Label::new(size_rt).sense(Sense::click()),
                    );
                    if r.clicked() {
                        size_clicked = true;
                    }
                    if r.double_clicked() {
                        size_double_clicked = true;
                    }
                    r.on_hover_text(size_hover);
                } else {
                    ui.add_sized([80.0, 18.0], egui::Label::new(size_rt));
                }
                ui.add_sized([120.0, 18.0], egui::Label::new(RichText::new(mtime).monospace().small()));
            });
            if resp.clicked() {
                if ui.input(|i| i.modifiers.ctrl) {
                    if is_sel { tab.sftp.local_selected.retain(|&x| x != i); } else { tab.sftp.local_selected.push(i); }
                } else {
                    tab.sftp.local_selected = vec![i];
                }
            }
            if resp.double_clicked() && entry.is_dir && !size_double_clicked {
                tab.sftp.local_path = entry.path.clone();
                refresh_local(tab);
                tab.sftp.local_selected.clear();
            }
            if (size_clicked || size_double_clicked) && entry.is_dir {
                start_dir_size_local(tab, &entry_path);
            }
            resp.on_hover_text(&entry.path);
        }
    });
}

pub fn refresh_local(tab: &mut Tab) {
    match sftp::list_local(&PathBuf::from(&tab.sftp.local_path), tab.sftp.show_hidden) {
        Ok(entries) => {
            tab.sftp.local_entries = entries;
            tab.sftp.local_error = None;
        }
        Err(e) => {
            tab.sftp.local_error = Some(format!("{e:#}"));
            tab.sftp.local_entries.clear();
        }
    }
    tab.sftp.local_selected.clear();
}

/// 异步刷新远程目录
pub fn refresh_remote_async(tab: &mut Tab) {
    let sftp = match &tab.kind {
        TabKind::Ssh { sftp: Some(s), .. } => s.clone(),
        _ => return,
    };
    let Some(rt) = &tab.async_runtime else { return };
    let path = tab.sftp.remote_path.clone();
    let show_hidden = tab.sftp.show_hidden;
    tab.sftp.remote_loading = true;
    let (tx, rx) = std::sync::mpsc::channel();
    rt.spawn(async move {
        let result = sftp::list_remote(&sftp, &path, show_hidden).await;
        let _ = tx.send(result);
    });
    tab.pending_remote_list = Some(rx);
}

fn upload_selected(ui: &mut Ui, tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    let files = rfd::FileDialog::new().set_directory(&tab.sftp.local_path).pick_files();
    let Some(files) = files else { return };
    let Some(tm) = &tab.transfers else { return };
    let remote_dir = tab.sftp.remote_path.clone();
    for f in files {
        let name = f.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let remote_path = sftp::normalize_remote(&remote_dir, &name);
        let total = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        tm.upload(sftp.clone(), f, remote_path, total);
    }
    let _ = ui;
}

fn download_selected(tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    let Some(tm) = &tab.transfers else { return };
    let entries = tab.sftp.remote_entries.clone();
    let selected = tab.sftp.remote_selected.clone();
    let local_dir = PathBuf::from(&tab.sftp.local_path);
    for i in selected {
        if let Some(e) = entries.get(i) {
            if e.is_dir {
                continue; // 目录下载暂不支持递归（可后续扩展）
            }
            let local_path = local_dir.join(&e.name);
            tm.download(sftp.clone(), e.path.clone(), local_path, e.size);
        }
    }
}

fn mkdir_dialog(tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    tab.dialog = Some(crate::ui::tab::Dialog::Mkdir { name: String::new() });
    let _ = sftp;
}

fn rename_dialog(tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    let Some(&i) = tab.sftp.remote_selected.first() else { return };
    let Some(e) = tab.sftp.remote_entries.get(i) else { return };
    tab.dialog = Some(crate::ui::tab::Dialog::Rename { path: e.path.clone(), new_name: e.name.clone() });
    let _ = sftp;
}

fn delete_selected(tab: &mut Tab, sftp: &crate::sftp::SftpRef, confirm: bool) {
    let selected = tab.sftp.remote_selected.clone();
    if selected.is_empty() {
        return;
    }
    let entries: Vec<FileEntry> = selected.iter().filter_map(|&i| tab.sftp.remote_entries.get(i).cloned()).collect();
    if confirm {
        tab.dialog = Some(crate::ui::tab::Dialog::Delete { entries });
    } else {
        do_delete(tab, sftp, entries);
    }
}

pub fn do_delete(tab: &mut Tab, sftp: &crate::sftp::SftpRef, entries: Vec<FileEntry>) {
    let Some(rt) = &tab.async_runtime else { return };
    let sftp = sftp.clone();
    rt.spawn(async move {
        for e in entries {
            let _ = sftp::remove_remote(&sftp, &e.path, e.is_dir).await;
        }
    });
    tab.sftp_refresh_pending = true;
    tab.sftp.remote_selected.clear();
}

fn chmod_dialog(tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    let Some(&i) = tab.sftp.remote_selected.first() else { return };
    let Some(e) = tab.sftp.remote_entries.get(i) else { return };
    let mode = e.permissions.map(|p| p & 0o777).unwrap_or(0o644);
    tab.dialog = Some(crate::ui::tab::Dialog::Chmod { path: e.path.clone(), mode: format!("{:o}", mode) });
    let _ = sftp;
}

fn edit_selected(tab: &mut Tab, sftp: &crate::sftp::SftpRef) {
    let Some(&i) = tab.sftp.remote_selected.first() else { return };
    let Some(e) = tab.sftp.remote_entries.get(i).cloned() else { return };
    if e.is_dir {
        return;
    }
    start_edit(tab, sftp, &e);
}

fn start_edit(tab: &mut Tab, sftp: &crate::sftp::SftpRef, entry: &FileEntry) {
    let Some(rt) = &tab.async_runtime else { return };
    let path = entry.path.clone();
    let sftp = sftp.clone();
    tab.editing_file = Some(EditingFile {
        path: path.clone(),
        content: String::new(),
        original: String::new(),
        loading: true,
        saving: false,
        search: FileSearch::default(),
    });
    let (tx, rx) = std::sync::mpsc::channel();
    rt.spawn(async move {
        let result = sftp::read_remote_file(&sftp, &path, 2 * 1024 * 1024).await;
        let _ = tx.send(result);
    });
    tab.pending_edit_load = Some(rx);
}
