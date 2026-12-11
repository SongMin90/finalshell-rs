//! 左侧连接树 + 命令片段侧栏。
//!
//! 分组支持多级路径（"生产/数据库"），逐级折叠；折叠状态写入 Settings 持久化。

use crate::config::ConnectionProfile;
use egui::{Color32, RichText, Sense, Ui};
use std::collections::{BTreeMap, HashSet};

/// 未分组连接的虚拟分组键（不会与真实分组路径冲突）
const UNGROUPED: &str = "\u{0}未分组";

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
    /// 折叠状态变化（需要保存设置）
    CollapseChanged,
    /// 收起/展开整个侧栏
    ToggleSidebar,
}

/// 分组树节点（按路径分段构建）
#[derive(Default)]
struct GroupNode {
    /// 直接挂在本层的连接
    conns: Vec<ConnectionProfile>,
    children: BTreeMap<String, GroupNode>,
}

impl GroupNode {
    fn insert(&mut self, segs: &[&str], conn: ConnectionProfile) {
        match segs.split_first() {
            None => self.conns.push(conn),
            Some((head, rest)) => {
                self.children.entry(head.to_string()).or_default().insert(rest, conn);
            }
        }
    }

    /// 本层 + 子树连接总数
    fn total(&self) -> usize {
        self.conns.len() + self.children.values().map(|c| c.total()).sum::<usize>()
    }

    fn sort_conns(&mut self) {
        self.conns.sort_by(|a, b| {
            a.sort_order.cmp(&b.sort_order).then(a.display_title().cmp(&b.display_title()))
        });
        for c in self.children.values_mut() {
            c.sort_conns();
        }
    }
}

/// 收集所有分组路径（含中间层）
fn all_paths(node: &GroupNode, prefix: &str, out: &mut Vec<String>) {
    for (name, child) in &node.children {
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        out.push(path.clone());
        all_paths(child, &path, out);
    }
}

pub fn show(
    ui: &mut Ui,
    connections: &[ConnectionProfile],
    filter: &mut String,
    online_ids: &HashSet<String>,
    collapsed: &mut HashSet<String>,
    local_collapsed: &mut bool,
) -> Option<SidebarAction> {
    let mut action = None;

    ui.horizontal(|ui| {
        ui.label(RichText::new("▣ 连接").strong().size(14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("◀").on_hover_text("收起侧栏").clicked() {
                action = Some(SidebarAction::ToggleSidebar);
            }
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
    let filter_lc = filter.trim().to_lowercase();
    // 回车连接首个匹配项
    if filter_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !filter_lc.is_empty() {
        if let Some(c) = connections.iter().find(|c| matches_filter(c, &filter_lc)) {
            action = Some(SidebarAction::Connect(c.id.clone()));
        }
    }

    // 构建分组树（搜索时只保留匹配项）
    let mut root = GroupNode::default();
    for c in connections {
        if !filter_lc.is_empty() && !matches_filter(c, &filter_lc) {
            continue;
        }
        let segs: Vec<&str> = c.group.split('/').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        root.insert(&segs, c.clone());
    }
    root.sort_conns();

    // 全部展开 / 全部折叠
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut paths = Vec::new();
        all_paths(&root, "", &mut paths);
        if !root.conns.is_empty() {
            paths.push(UNGROUPED.to_string());
        }
        if ui.small_button("⊞ 展开").on_hover_text("展开全部分组").clicked() {
            collapsed.clear();
            *local_collapsed = false;
            action = Some(SidebarAction::CollapseChanged);
        }
        if ui.small_button("⊟ 折叠").on_hover_text("折叠全部分组").clicked() {
            *collapsed = paths.into_iter().collect();
            *local_collapsed = true;
            action = Some(SidebarAction::CollapseChanged);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let shown: usize = root.total();
            ui.label(RichText::new(format!("{shown}/{}", connections.len())).small().color(Color32::GRAY));
        });
    });
    ui.separator();

    // 搜索时强制展开，便于看到命中项
    let searching = !filter_lc.is_empty();

    egui::ScrollArea::vertical().id_salt("conn_tree").auto_shrink([false, false]).show(ui, |ui| {
        // 本地终端
        let local_open = searching || !*local_collapsed;
        let head = ui.horizontal(|ui| {
            let arrow = if local_open { "▾" } else { "▸" };
            ui.add(egui::Label::new(RichText::new(format!("{arrow} ▣ 本地终端")).size(13.0)).sense(Sense::click()))
        }).inner;
        if head.clicked() && !searching {
            *local_collapsed = !*local_collapsed;
            action = Some(SidebarAction::CollapseChanged);
        }
        if local_open {
            for (name, cmd) in crate::local_pty::available_shells() {
                let r = ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.add(egui::Label::new(RichText::new(format!("▫ {name}")).size(13.0)).sense(Sense::click()))
                }).inner;
                if r.clicked() || r.double_clicked() {
                    action = Some(SidebarAction::OpenLocal(Some(cmd.to_string()), name.to_string()));
                }
            }
        }

        // 未分组连接：也放进可折叠的「未分组」节点，保证「折叠」能收起全部
        if !root.conns.is_empty() {
            let open = searching || !collapsed.contains(UNGROUPED);
            let online_cnt = root.conns.iter().filter(|c| online_ids.contains(&c.id)).count();
            let head = ui.horizontal(|ui| {
                let arrow = if open { "▾" } else { "▸" };
                let r = ui.add(egui::Label::new(
                    RichText::new(format!("{arrow} ▤ 未分组")).size(13.0)
                        .color(if online_cnt > 0 { Color32::from_rgb(0x9c, 0xdc, 0xfe) } else { Color32::from_rgb(0xc8, 0xc8, 0xc8) }),
                ).sense(Sense::click()));
                ui.label(RichText::new(format!("{online_cnt}/{}", root.conns.len())).small().color(Color32::GRAY));
                r
            }).inner;
            if head.clicked() && !searching {
                if open {
                    collapsed.insert(UNGROUPED.to_string());
                } else {
                    collapsed.remove(UNGROUPED);
                }
                action = Some(SidebarAction::CollapseChanged);
            }
            if open {
                for c in &root.conns {
                    if let Some(a) = conn_row(ui, c, online_ids, 1) {
                        action = Some(a);
                    }
                }
            }
        }

        // 分组递归
        for (name, child) in &root.children {
            if let Some(a) = draw_group(ui, name, child, name, online_ids, collapsed, searching, 0) {
                action = Some(a);
            }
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
    action
}

fn matches_filter(c: &ConnectionProfile, fl: &str) -> bool {
    c.name.to_lowercase().contains(fl)
        || c.host.to_lowercase().contains(fl)
        || c.group.to_lowercase().contains(fl)
        || c.username.to_lowercase().contains(fl)
}

/// 递归绘制分组。返回动作。
fn draw_group(
    ui: &mut Ui,
    name: &str,
    node: &GroupNode,
    path: &str,
    online_ids: &HashSet<String>,
    collapsed: &mut HashSet<String>,
    searching: bool,
    depth: usize,
) -> Option<SidebarAction> {
    let mut action = None;
    let open = searching || !collapsed.contains(path);
    let indent = depth as f32 * 12.0;
    let online_cnt = count_online(node, online_ids);
    let total = node.total();

    let resp = ui.horizontal(|ui| {
        ui.add_space(indent);
        let arrow = if open { "▾" } else { "▸" };
        let text = RichText::new(format!("{arrow} ▤ {name}")).size(13.0)
            .color(if online_cnt > 0 { Color32::from_rgb(0x9c, 0xdc, 0xfe) } else { Color32::from_rgb(0xc8, 0xc8, 0xc8) });
        let r = ui.add(egui::Label::new(text).sense(Sense::click()));
        ui.label(RichText::new(format!("{online_cnt}/{total}")).small().color(Color32::GRAY));
        r
    }).inner;
    let _ = resp.clone().on_hover_text(format!("{path}\n共 {total} 个连接，在线 {online_cnt}\n点击折叠/展开"));
    if resp.clicked() && !searching {
        if open {
            collapsed.insert(path.to_string());
        } else {
            collapsed.remove(path);
        }
        action = Some(SidebarAction::CollapseChanged);
    }
    // 右键：仅展开/折叠本组
    resp.context_menu(|ui| {
        if ui.button("展开此分组").clicked() {
            collapsed.remove(path);
            let mut sub = Vec::new();
            all_paths(node, path, &mut sub);
            for p in sub {
                collapsed.remove(&p);
            }
            action = Some(SidebarAction::CollapseChanged);
            ui.close();
        }
        if ui.button("折叠此分组").clicked() {
            collapsed.insert(path.to_string());
            action = Some(SidebarAction::CollapseChanged);
            ui.close();
        }
    });

    if open {
        for c in &node.conns {
            if let Some(a) = conn_row(ui, c, online_ids, depth + 1) {
                action = Some(a);
            }
        }
        for (cname, child) in &node.children {
            let cpath = format!("{path}/{cname}");
            if let Some(a) = draw_group(ui, cname, child, &cpath, online_ids, collapsed, searching, depth + 1) {
                action = Some(a);
            }
        }
    }
    action
}

fn count_online(node: &GroupNode, online: &HashSet<String>) -> usize {
    node.conns.iter().filter(|c| online.contains(&c.id)).count()
        + node.children.values().map(|c| count_online(c, online)).sum::<usize>()
}

/// 单个连接行
fn conn_row(ui: &mut Ui, c: &ConnectionProfile, online_ids: &HashSet<String>, depth: usize) -> Option<SidebarAction> {
    let mut action = None;
    let online = online_ids.contains(&c.id);
    let indent = depth as f32 * 12.0 + 14.0;
    let resp = ui.horizontal(|ui| {
        ui.add_space(indent);
        let dot = RichText::new(if online { "●" } else { "○" }).size(10.0)
            .color(if online { Color32::from_rgb(0x23, 0xd1, 0x8b) } else { Color32::from_rgb(0x6a, 0x6a, 0x6a) });
        ui.label(dot);
        let title = RichText::new(c.display_title()).size(13.0);
        ui.add(egui::Label::new(title).sense(Sense::click()).truncate())
    }).inner;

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
    action
}

/// 侧栏收起时的窄条：只留一个展开按钮
pub fn show_rail(ui: &mut Ui) -> bool {
    let mut expand = false;
    ui.vertical_centered(|ui| {
        ui.add_space(4.0);
        if ui.button("▶").on_hover_text("展开连接列表").clicked() {
            expand = true;
        }
        ui.add_space(6.0);
        ui.label(RichText::new("连").small().color(Color32::GRAY));
        ui.label(RichText::new("接").small().color(Color32::GRAY));
    });
    expand
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(name: &str, group: &str) -> ConnectionProfile {
        ConnectionProfile { name: name.into(), group: group.into(), ..Default::default() }
    }

    #[test]
    fn test_group_tree_nested() {
        let mut root = GroupNode::default();
        root.insert(&["生产", "数据库"], conn("db1", "生产/数据库"));
        root.insert(&["生产"], conn("web1", "生产"));
        root.insert(&[], conn("solo", ""));
        assert_eq!(root.total(), 3);
        assert_eq!(root.conns.len(), 1);
        let prod = root.children.get("生产").unwrap();
        assert_eq!(prod.total(), 2);
        assert_eq!(prod.children.get("数据库").unwrap().total(), 1);
        let mut paths = Vec::new();
        all_paths(&root, "", &mut paths);
        assert_eq!(paths, vec!["生产".to_string(), "生产/数据库".to_string()]);
    }

    #[test]
    fn test_filter_matches_group_and_user() {
        let c = ConnectionProfile { name: "web".into(), group: "公务用车".into(), host: "1.2.3.4".into(), username: "admin".into(), ..Default::default() };
        assert!(matches_filter(&c, "公务"));
        assert!(matches_filter(&c, "admin"));
        assert!(matches_filter(&c, "1.2.3"));
        assert!(!matches_filter(&c, "zzz"));
    }
}
