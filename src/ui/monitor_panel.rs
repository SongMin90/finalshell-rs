//! 服务器监控面板（左侧栏）：概览 + 曲线 + 进程/磁盘/网络。
//!
//! 渲染不持锁：try_lock 拿不到时复用上次快照，避免面板闪烁。

use crate::ui::tab::{MonitorSnapshot, ProcDetail, Tab, TabKind};
use egui::{Color32, RichText, Sense, Ui};
use egui_plot::{Line, Plot, PlotPoints};

pub fn show(ui: &mut Ui, tab: &mut Tab) {
    let collector = match &tab.kind {
        TabKind::Ssh { monitor: Some(m), .. } => m.clone(),
        _ => {
            ui.label("监控未启动（连接成功后自动开始）");
            return;
        }
    };

    // 非阻塞取快照；失败则沿用缓存（防闪烁）
    if let Ok(c) = collector.try_lock() {
        tab.monitor_cache = Some(MonitorSnapshot {
            samples: c.history.samples.iter().cloned().collect(),
            processes: c.history.processes.clone(),
            disks: c.history.disks.clone(),
            interfaces: c.history.interfaces.clone(),
            listeners: c.history.listeners.clone(),
            hostname: c.history.hostname.clone(),
            os: c.history.os.clone(),
            kernel: c.history.kernel.clone(),
            cpu_model: c.history.cpu_model.clone(),
            cores: c.history.cpu_cores_count,
            temps: c.history.temps.clone(),
            error: c.history.last_error.clone(),
        });
    }
    let Some(snap) = tab.monitor_cache.clone() else {
        ui.horizontal(|ui| { ui.spinner(); ui.label("采集数据中…"); });
        return;
    };

    if let Some(e) = &snap.error {
        ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), format!("采集错误: {e}"));
    }

    // ── 系统信息
    let conn_host = tab.profile().map(|p| p.host.clone()).unwrap_or_default();
    if !snap.hostname.is_empty() || !conn_host.is_empty() {
        ui.horizontal_wrapped(|ui| {
            if !snap.hostname.is_empty() {
                ui.label(RichText::new(&snap.hostname).strong());
            }
            if !conn_host.is_empty() {
                ui.label(
                    RichText::new(&conn_host)
                        .monospace()
                        .small()
                        .color(Color32::from_rgb(0x3b, 0x8e, 0xea)),
                );
                if ui.small_button("复制").on_hover_text("复制 IP 地址").clicked() {
                    ui.ctx().copy_text(conn_host.clone());
                    tab.set_status(format!("已复制 IP: {conn_host}"));
                }
            }
        });
        if !snap.os.is_empty() {
            ui.label(RichText::new(&snap.os).small().color(Color32::GRAY));
        }
    }
    if !snap.kernel.is_empty() {
        ui.label(RichText::new(format!("内核 {}", snap.kernel)).small().color(Color32::GRAY));
    }
    if !snap.cpu_model.is_empty() {
        ui.label(RichText::new(format!("{} ({} 核)", snap.cpu_model, snap.cores)).small().color(Color32::GRAY));
    }
    show_temperatures(ui, &snap.temps);
    ui.separator();

    let latest = snap.samples.last().cloned().unwrap_or_default();

    // ── 概览：按栏宽自适应列数，避免窄栏挤压
    let avail = ui.available_width();
    let per_row = if avail >= 380.0 { 4 } else if avail >= 260.0 { 3 } else { 2 };
    // Windows 没有 load average 概念（Win2008 也没有 ProcessorQueueLength 计数器），
    // 显示 0.00 会误导，改成「—」。
    let is_windows = snap.os.contains("Windows");
    let cards: [(&str, String, Color32); 8] = [
        ("CPU", format!("{:.1}%", latest.cpu), pct_color(latest.cpu)),
        ("内存", format!("{:.1}%", latest.mem), pct_color(latest.mem)),
        ("负载", if is_windows { "—".to_string() } else { format!("{:.2}", latest.load1) }, Color32::from_rgb(0x3b, 0x8e, 0xea)),
        ("进程", format!("{}", latest.proc_count), Color32::from_rgb(0x3b, 0x8e, 0xea)),
        ("↓下行", human_rate(latest.net_rx), Color32::from_rgb(0x23, 0xd1, 0x8b)),
        ("↑上行", human_rate(latest.net_tx), Color32::from_rgb(0xe5, 0xc0, 0x7b)),
        ("盘读", human_rate(latest.disk_read), Color32::from_rgb(0x3b, 0x8e, 0xea)),
        ("盘写", human_rate(latest.disk_write), Color32::from_rgb(0xc6, 0x78, 0xdd)),
    ];
    let card_w = ((avail - 6.0 * (per_row as f32 - 1.0)) / per_row as f32).max(64.0);
    for chunk in cards.chunks(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (label, value, color) in chunk {
                stat_card(ui, label, value, *color, card_w);
            }
        });
        ui.add_space(2.0);
    }
    if latest.mem_total > 0 {
        ui.label(RichText::new(format!(
            "内存 {} / {}",
            crate::sftp::human_size(latest.mem_used),
            crate::sftp::human_size(latest.mem_total),
        )).small().color(Color32::GRAY));
        let tcp_txt = format!("TCP {}  ·  运行 {}", latest.tcp_count, human_uptime(latest.uptime));
        ui.label(RichText::new(tcp_txt).small().color(Color32::GRAY));
    }
    ui.separator();

    // ── 曲线
    let plot_h = 76.0;
    if snap.samples.len() >= 2 {
        let t0 = snap.samples[0].time;
        let cpu_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.cpu]).collect();
        let mem_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.mem]).collect();
        ui.label(RichText::new("CPU / 内存 %").small().color(Color32::GRAY));
        Plot::new("cpu_mem_plot")
            .height(plot_h)
            .allow_zoom(false).allow_drag(false).allow_scroll(false)
            .show_axes([false, true])
            .include_y(0.0).include_y(100.0)
            .show(ui, |p| {
                p.line(Line::new("CPU %", cpu_pts).color(Color32::from_rgb(0x3b, 0x8e, 0xea)).width(1.5));
                p.line(Line::new("内存 %", mem_pts).color(Color32::from_rgb(0x23, 0xd1, 0x8b)).width(1.5));
            });

        let rx_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.net_rx / 1024.0]).collect();
        let tx_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.net_tx / 1024.0]).collect();
        ui.label(RichText::new("网络 KB/s（绿↓ 黄↑）").small().color(Color32::GRAY));
        Plot::new("net_plot")
            .height(plot_h)
            .allow_zoom(false).allow_drag(false).allow_scroll(false)
            .show_axes([false, true])
            .include_y(0.0)
            .show(ui, |p| {
                p.line(Line::new("下行 KB/s", rx_pts).color(Color32::from_rgb(0x23, 0xd1, 0x8b)).width(1.5));
                p.line(Line::new("上行 KB/s", tx_pts).color(Color32::from_rgb(0xe5, 0xc0, 0x7b)).width(1.5));
            });
    } else {
        ui.label("等待采样数据…");
    }

    ui.separator();

    // ── 子标签
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, name) in ["进程", "磁盘", "网络"].iter().enumerate() {
            let r = ui.selectable_value(&mut tab.monitor_tab, i, *name);
            // 监听表 8 列，从窄栏切到「网络」时把监控栏加宽，否则名称列被挤成「ht…」
            // 只在切页时加宽一次，用户仍可手动拖窄
            if i == 2 && r.clicked() && tab.monitor_width < NET_MIN_WIDTH {
                tab.monitor_width = NET_MIN_WIDTH;
            }
        }
    });
    ui.add_space(2.0);

    // 各子页按实际剩余高度分配（只扣一次，避免多重扣减把可视区压没）
    let avail_h = ui.available_height();
    match tab.monitor_tab {
        0 => show_processes(ui, tab, &snap, (avail_h - 34.0).max(140.0)),
        1 => show_disks(ui, &snap, (avail_h - 8.0).max(120.0)),
        _ => show_network(ui, tab, &snap, (avail_h - 8.0).max(160.0)),
    }

}

/// 进程列表：表头点击排序、行双击看详情
fn show_processes(ui: &mut Ui, tab: &mut Tab, snap: &MonitorSnapshot, list_h: f32) {
    let mut procs = snap.processes.clone();
    let col = tab.proc_sort_col;
    let asc = tab.proc_sort_asc;
    procs.sort_by(|a, b| {
        let ord = match col {
            0 => a.pid.cmp(&b.pid),
            1 => a.user.cmp(&b.user),
            2 => a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal),
            3 => a.mem.partial_cmp(&b.mem).unwrap_or(std::cmp::Ordering::Equal),
            4 => a.rss.cmp(&b.rss),
            _ => a.command.cmp(&b.command),
        };
        if asc { ord } else { ord.reverse() }
    });

    ui.label(RichText::new("点表头排序 · 双击看详情").small().color(Color32::GRAY));
    let mut open_detail: Option<(u32, String, String)> = None;

    // 列宽按栏宽自适应：图标 + 名称固定，命令行占剩余
    let avail = ui.available_width();
    let w_pid = 46.0;
    let w_user = 54.0;
    let w_cpu = 44.0;
    let w_mem = 44.0;
    let w_rss = 58.0;
    let w_cmd = (avail - w_pid - w_user - w_cpu - w_mem - w_rss - 30.0).max(90.0);

    egui::ScrollArea::both().id_salt("proc_scroll").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        // 关掉标签可选：否则行内 Label 自带 click+drag 感应且位于行矩形之上，
        // 命中测试会把双击判给文字选择而不是进程行（表现为双击没反应）
        ui.style_mut().interaction.selectable_labels = false;
        egui::Grid::new("proc_grid").num_columns(6).striped(true).spacing([6.0, 2.0]).show(ui, |ui| {
            let heads = [("PID", w_pid), ("用户", w_user), ("CPU%", w_cpu), ("内存%", w_mem), ("RSS", w_rss), ("命令", w_cmd)];
            for (i, (h, w)) in heads.iter().enumerate() {
                let arrow = if tab.proc_sort_col == i { if asc { " ▲" } else { " ▼" } } else { "" };
                let lbl = egui::Label::new(RichText::new(format!("{h}{arrow}")).strong().small()).sense(Sense::click());
                if ui.add_sized([*w, 18.0], lbl).clicked() {
                    if tab.proc_sort_col == i {
                        tab.proc_sort_asc = !tab.proc_sort_asc;
                    } else {
                        tab.proc_sort_col = i;
                        tab.proc_sort_asc = matches!(i, 1 | 5);
                    }
                }
            }
            ui.end_row();

            for p in procs.iter() {
                ui.add_sized([w_pid, 18.0], egui::Label::new(RichText::new(format!("{}", p.pid)).monospace().small()));
                ui.add_sized([w_user, 18.0], egui::Label::new(RichText::new(&p.user).small()).truncate());
                ui.add_sized([w_cpu, 18.0], egui::Label::new(RichText::new(format!("{:.1}", p.cpu)).monospace().small().color(pct_color(p.cpu))));
                ui.add_sized([w_mem, 18.0], egui::Label::new(RichText::new(format!("{:.1}", p.mem)).monospace().small()));
                ui.add_sized([w_rss, 18.0], egui::Label::new(RichText::new(crate::sftp::human_size(p.rss)).monospace().small()));
                // 图标 + 可执行名 + 完整命令（tooltip）
                let name = if p.name.is_empty() { crate::monitor::exe_name(&p.command) } else { p.name.clone() };
                let resp = ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    crate::ui::proc_icon::show(ui, &name);
                    // 用 add_sized 把点击区扩到整个命令列，而不是只限文字宽度：
                    // 否则点在名称旁边一点就没反应（双击很难命中）
                    ui.add_sized(
                        [w_cmd - 20.0, 18.0],
                        egui::Label::new(RichText::new(truncate(&name, 24)).small())
                            .sense(Sense::click())
                            .truncate(),
                    )
                }).inner;
                let resp = resp.on_hover_text(format!("{}\n{}\n双击查看详情", name, p.command));
                if resp.double_clicked() {
                    open_detail = Some((p.pid, p.command.clone(), p.user.clone()));
                }
                ui.end_row();
            }
        });
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("结束 PID:").small());
        ui.add(egui::TextEdit::singleline(&mut tab.kill_pid).desired_width(64.0));
        if ui.small_button("kill -9").clicked() {
            if let Ok(pid) = tab.kill_pid.trim().parse::<u32>() {
                if let TabKind::Ssh { session, .. } = &tab.kind {
                    let sess = session.clone();
                    if let Some(rt) = &tab.async_runtime {
                        rt.spawn(async move {
                            let _ = sess.exec_async(&format!("kill -9 {pid}"), 5).await;
                        });
                    }
                }
                tab.kill_pid.clear();
            }
        }
    });

    if let Some((pid, command, user)) = open_detail {
        let os_hint = snap.os.clone();
        let rx = if let (TabKind::Ssh { session, .. }, Some(rt)) = (&tab.kind, &tab.async_runtime) {
            let (tx, rx) = std::sync::mpsc::channel();
            let sess = session.clone();
            rt.spawn(async move {
                let r = crate::monitor::collect_process_detail(&sess, pid, &os_hint).await;
                let _ = tx.send(r);
            });
            Some(rx)
        } else {
            None
        };
        tab.proc_detail = Some(ProcDetail {
            pid, command, user, loading: rx.is_some(), text: String::new(), error: None, rx,
        });
    }
}

fn show_disks(ui: &mut Ui, snap: &MonitorSnapshot, list_h: f32) {
    egui::ScrollArea::both().id_salt("disk_scroll").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("disk_grid").num_columns(5).striped(true).spacing([8.0, 2.0]).show(ui, |ui| {
            for h in ["文件系统", "挂载点", "容量", "已用", "使用率"] {
                ui.label(RichText::new(h).strong().small());
            }
            ui.end_row();
            for d in &snap.disks {
                ui.label(RichText::new(truncate(&d.filesystem, 20)).monospace().small());
                ui.label(RichText::new(&d.mount).monospace().small());
                ui.label(RichText::new(crate::sftp::human_size(d.total)).monospace().small());
                ui.label(RichText::new(crate::sftp::human_size(d.used)).monospace().small());
                ui.add(egui::ProgressBar::new(d.percent as f32 / 100.0).desired_width(64.0).text(format!("{:.0}%", d.percent)));
                ui.end_row();
            }
        });
    });
}

/// 网络页：监听表（默认）+ 网卡明细
fn show_network(ui: &mut Ui, tab: &mut Tab, snap: &MonitorSnapshot, list_h: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if ui.selectable_value(&mut tab.net_sub_tab, 0, "监听").changed() {
            // 从「网卡」切回「监听」时同样保证栏宽足够
            if tab.monitor_width < NET_MIN_WIDTH {
                tab.monitor_width = NET_MIN_WIDTH;
            }
        }
        ui.selectable_value(&mut tab.net_sub_tab, 1, "网卡");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(format!("{} 个监听", snap.listeners.len())).small().color(Color32::GRAY));
        });
    });
    ui.add_space(2.0);
    if tab.net_sub_tab == 0 {
        show_listeners(ui, tab, snap, list_h);
    } else {
        show_interfaces(ui, snap, list_h);
    }
}

/// 监听表 / 连接明细 之间的可拖拽分隔条高度
const SPLIT_H: f32 = 7.0;
/// 监听表 8 列所需的最短监控栏宽（小于此名称列会被挤成两三个字符）
pub const NET_MIN_WIDTH: f32 = 520.0;

/// 固定列宽单元格：先分配精确宽度，再在格内画文字。
///
/// 不能用 `Ui::add_sized`——它在内容比请求宽度更宽时会撑开 frame
/// （`Layout::next_frame_ignore_wrap` 里 `frame_size.x = max(内容宽, 可用宽)`），
/// 后续列会被整行顶偏，表现为「列没对齐」。
fn cell(ui: &mut Ui, w: f32, h: f32, text: &str, monospace: bool, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
    if ui.is_rect_visible(rect) {
        let mut rt = RichText::new(text).small().color(color);
        if monospace {
            rt = rt.monospace();
        }
        let mut c = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        c.set_clip_rect(rect);
        c.style_mut().interaction.selectable_labels = false;
        c.add(egui::Label::new(rt).truncate());
    }
    resp
}

/// 网络监听表：PID / 名称 / 监听IP / 端口 / IP数 / 连接数 / 上传 / 下载
/// 选中一行后下方显示该行的连接明细（位置 / IP / 端口 / 上传 / 下载）。
fn show_listeners(ui: &mut Ui, tab: &mut Tab, snap: &MonitorSnapshot, list_h: f32) {
    if snap.listeners.is_empty() {
        ui.horizontal(|ui| { ui.spinner(); ui.label("采集监听数据…"); });
        ui.label(RichText::new("需要 ss 或 netstat；均无时回退 /proc/net/tcp").small().color(Color32::GRAY));
        return;
    }
    // 选中的行若已消失（进程退出 / 端口关闭），清掉选中态，避免留一块空白
    if let Some(k) = tab.listen_selected {
        if !snap.listeners.iter().any(|r| r.key() == k) {
            tab.listen_selected = None;
        }
    }
    let has_detail = tab.listen_selected.is_some();
    // 上表 / 下明细 高度分配：整块只扣一次分隔条，标题区由各子函数自己扣
    let usable = (list_h - SPLIT_H).max(120.0);
    let (table_h, detail_h) = if has_detail {
        let split = tab.listen_split.clamp(0.25, 0.8);
        let th = (usable * split).max(60.0);
        (th, (usable - th).max(60.0))
    } else {
        (list_h.max(80.0), 0.0)
    };

    show_listen_table(ui, tab, snap, table_h);
    if !has_detail {
        return;
    }

    // 可拖拽分隔条：下拖 → 监听表变高；上拖 → 连接明细变高
    let sep_w = ui.available_width();
    let sep = ui.allocate_response(egui::vec2(sep_w, SPLIT_H), Sense::click_and_drag());
    if sep.hovered() || sep.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let stroke = crate::ui::app::drag_stroke(ui, &sep);
    ui.painter().hline(sep.rect.x_range(), sep.rect.center().y, stroke);
    if sep.dragged() {
        let delta = ui.input(|i| i.pointer.delta().y);
        tab.listen_split = (tab.listen_split + delta / usable).clamp(0.25, 0.8);
    }

    show_conn_detail(ui, tab, snap, detail_h);
}

/// 监听表本体
fn show_listen_table(ui: &mut Ui, tab: &mut Tab, snap: &MonitorSnapshot, list_h: f32) {
    let mut rows = snap.listeners.clone();
    let col = tab.listen_sort_col;
    let asc = tab.listen_sort_asc;
    rows.sort_by(|a, b| {
        let ord = match col {
            0 => a.pid.cmp(&b.pid),
            1 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            2 => a.listen_ip.cmp(&b.listen_ip),
            4 => a.peer_ips.cmp(&b.peer_ips),
            5 => a.connections.cmp(&b.connections),
            6 => a.tx_rate.partial_cmp(&b.tx_rate).unwrap_or(std::cmp::Ordering::Equal),
            7 => a.rx_rate.partial_cmp(&b.rx_rate).unwrap_or(std::cmp::Ordering::Equal),
            _ => a.port.cmp(&b.port),
        };
        let ord = if asc { ord } else { ord.reverse() };
        // 按端口排序（默认）时：有监听端口的行始终在前，"-" 行沉底（对齐 Java 版观感）
        if col == 3 {
            (a.port == 0).cmp(&(b.port == 0)).then(ord)
        } else {
            ord
        }
    });

    // 表头短标签，避免窄栏挤压；完整含义放 tooltip
    let heads = ["PID", "名称", "监听IP", "端口", "IP", "连接", "上传", "下载"];
    let tips = ["进程 ID", "进程名", "监听地址", "监听端口", "对端 IP 数", "已建立连接数", "上传速率", "下载速率"];
    let avail = ui.available_width();
    // 8 列紧凑排布：固定列尽量小，名称吃剩余空间
    let widths = [42.0_f32, 0.0, 72.0, 40.0, 24.0, 34.0, 52.0, 52.0];
    let gap = 2.0;
    let fixed: f32 = widths.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, w)| w).sum();
    // 预留滚动条与内边距，保证最后一列不被裁掉
    let w_name = (avail - fixed - gap * 7.0 - 22.0).max(46.0);

    let mut new_sel = None;
    let mut clear_sel = false;
    let sel_bg = ui.visuals().selection.bg_fill;
    let hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;

    // ── 固定表头：放在滚动区外，滚动数据行时表头始终可见（先画底色，再画文字）
    let head_h = 18.0;
    let (hrect, _) = ui.allocate_exact_size(egui::vec2(avail, head_h), Sense::hover());
    ui.painter().rect_filled(hrect, 2.0, ui.visuals().faint_bg_color);
    {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(hrect.shrink2(egui::vec2(2.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(hrect);
        child.spacing_mut().item_spacing.x = gap;
        child.style_mut().interaction.selectable_labels = false;
        for (i, h) in heads.iter().enumerate() {
            let w = if i == 1 { w_name } else { widths[i] };
            let arrow = if col == i { if asc { "▲" } else { "▼" } } else { "" };
            // 固定列宽 + 格内截断，列位置不受文字长度影响
            let (crect, r) = child.allocate_exact_size(egui::vec2(w, head_h), Sense::click());
            let mut hc = child.new_child(
                egui::UiBuilder::new()
                    .max_rect(crect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            hc.set_clip_rect(crect);
            hc.style_mut().interaction.selectable_labels = false;
            hc.add(egui::Label::new(RichText::new(format!("{h}{arrow}")).strong().small()).truncate());
            let _ = r.clone().on_hover_text(format!("{}\n点击排序", tips[i]));
            if r.clicked() {
                if col == i {
                    tab.listen_sort_asc = !asc;
                } else {
                    tab.listen_sort_col = i;
                    tab.listen_sort_asc = matches!(i, 0 | 1 | 2 | 3);
                }
            }
        }
    }
    let head_used = ui.cursor().top();
    ui.separator();
    let head_used = ui.cursor().top() - head_used;

    // ── 数据行：只有这一段滚动
    egui::ScrollArea::vertical()
        .id_salt("listen_scroll")
        .max_height((list_h - head_used).max(40.0))
        .auto_shrink([false, false])
        .show(ui, |ui| {
        // 数据行：整行可点选，底色先画后写字（不遮挡文字）
        for r in &rows {
            let key = r.key();
            let is_sel = tab.listen_selected == Some(key);
            let pid = r.pid;
            let name = if r.name.is_empty() { "?".to_string() } else { r.name.clone() };
            let listen_ip = r.listen_ip.clone();
            let port_txt = if r.port == 0 { "-".to_string() } else { format!("{}", r.port) };
            let ipn = format!("{}", r.peer_ips);
            let cnt = format!("{}", r.connections);
            let tx = rate_cell(r.tx_rate);
            let rx = rate_cell(r.rx_rate);
            let ipv6 = r.ipv6;
            let nconn = r.conns.len();

            let row_w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(row_w, 19.0), Sense::click());
            if ui.is_rect_visible(rect) {
                if is_sel {
                    ui.painter().rect_filled(rect, 2.0, sel_bg);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 2.0, hover_bg);
                }
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.shrink2(egui::vec2(2.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                child.set_clip_rect(rect);
                child.spacing_mut().item_spacing.x = gap;
                // 关掉标签可选：否则行内 Label 自带 click+drag 感应且在行矩形之上，
                // 命中测试会把悬停/点击判给文字而不是整行（表现为点不中行）
                child.style_mut().interaction.selectable_labels = false;
                let fg = if is_sel { Color32::WHITE } else { Color32::from_rgb(0xd4, 0xd4, 0xd4) };
                cell(&mut child, widths[0], 18.0, &if pid > 0 { format!("{pid}") } else { "-".into() }, true, fg);
                // 名称列：图标 + 进程名，同样固定宽度
                let (nrect, _) = child.allocate_exact_size(egui::vec2(w_name, 18.0), Sense::hover());
                let mut nc = child.new_child(
                    egui::UiBuilder::new()
                        .max_rect(nrect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                nc.set_clip_rect(nrect);
                nc.spacing_mut().item_spacing.x = 2.0;
                nc.style_mut().interaction.selectable_labels = false;
                crate::ui::proc_icon::show(&mut nc, &name);
                nc.add(egui::Label::new(RichText::new(&name).small().color(fg)).truncate());
                cell(&mut child, widths[2], 18.0, &listen_ip, true, fg);
                cell(&mut child, widths[3], 18.0, &port_txt, true, fg);
                cell(&mut child, widths[4], 18.0, &ipn, true, fg);
                let cnt_color = if r.connections > 0 { Color32::from_rgb(0x23, 0xd1, 0x8b) } else { Color32::GRAY };
                cell(&mut child, widths[5], 18.0, &cnt, true, cnt_color);
                cell(&mut child, widths[6], 18.0, &tx, true, Color32::from_rgb(0xe5, 0xc0, 0x7b));
                cell(&mut child, widths[7], 18.0, &rx, true, Color32::from_rgb(0x23, 0xd1, 0x8b));
            }
            let _ = resp.clone().on_hover_text(format!(
                "{} (PID {})\n监听 {}{}\n{} 条连接\n单击查看连接明细",
                name, pid, listen_ip,
                if r.port > 0 { format!(":{}{}", r.port, if ipv6 { " [IPv6]" } else { "" }) } else { "（无监听端口）".into() },
                nconn,
            ));
            if resp.clicked() {
                if is_sel {
                    clear_sel = true;
                } else {
                    new_sel = Some(key);
                }
            }
        }
    });
    if clear_sel {
        tab.listen_selected = None;
    }
    if let Some(k) = new_sel {
        tab.listen_selected = Some(k);
    }
}

/// 选中行的连接明细：位置 / IP / 端口 / 上传 / 下载
fn show_conn_detail(ui: &mut Ui, tab: &mut Tab, snap: &MonitorSnapshot, height: f32) {
    let Some(key) = tab.listen_selected else { return };
    let Some(row) = snap.listeners.iter().find(|r| r.key() == key) else {
        tab.listen_selected = None;
        return;
    };
    let col = tab.conn_sort_col;
    let asc = tab.conn_sort_asc;
    // 位置只查一次，与连接绑定后排序
    let mut items: Vec<(crate::monitor::net_listen::ConnDetail, String)> = row
        .conns
        .iter()
        .map(|c| {
            let loc = crate::monitor::ipdb::lookup(&c.peer_ip).display();
            (c.clone(), if loc.is_empty() { "—".to_string() } else { loc })
        })
        .collect();
    items.sort_by(|a, b| {
        let ord = match col {
            0 => a.1.cmp(&b.1),
            1 => a.0.peer_ip.cmp(&b.0.peer_ip),
            3 => a.0.tx_rate.partial_cmp(&b.0.tx_rate).unwrap_or(std::cmp::Ordering::Equal),
            4 => a.0.rx_rate.partial_cmp(&b.0.rx_rate).unwrap_or(std::cmp::Ordering::Equal),
            _ => a.0.peer_port.cmp(&b.0.peer_port),
        };
        if asc { ord } else { ord.reverse() }
    });
    let n = items.len();

    let top = ui.cursor().top();
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!(":::{}", if row.port > 0 { format!("{}", row.port) } else { row.name.clone() })).strong().small()
            .color(Color32::from_rgb(0x3b, 0x8e, 0xea)));
        ui.label(RichText::new(format!("{} (PID {}) · {} 条", row.name, row.pid, n)).small().color(Color32::GRAY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("✕").on_hover_text("关闭明细").clicked() {
                tab.listen_selected = None;
            }
            if !crate::monitor::ipdb::is_loaded() {
                ui.label(RichText::new("未加载 IP 库").small().color(Color32::GRAY));
            }
        });
    });

    let avail = ui.available_width();
    let gap = 3.0;
    // IP 列必须放得下完整 IPv4（最长 15 字符），否则被截成「ip 显示不全」；
    // 实测最宽 IP 文本宽度，再留 8px 余量（比硬编码 116 更稳）
    let ip_font = egui::FontId::monospace(
        ui.style().text_styles.get(&egui::TextStyle::Small).map(|f| f.size).unwrap_or(11.0),
    );
    let longest = items
        .iter()
        .map(|(c, _)| c.peer_ip.chars().count())
        .max()
        .unwrap_or(0)
        .max(15);
    let sample: String = "0".repeat(longest);
    let ip_text_w = ui.fonts_mut(|f| f.layout_no_wrap(sample, ip_font, Color32::WHITE).size().x);
    let w_ip = (ip_text_w + 8.0).max(60.0);
    let w_port = 50.0;
    let w_rate = 52.0;
    let w_loc = (avail - w_ip - w_port - w_rate * 2.0 - gap * 4.0 - 20.0).max(70.0);
    let ws = [w_loc, w_ip, w_port, w_rate, w_rate];
    let heads = ["位置", "IP", "端口", "上传", "下载"];

    // 固定表头（滚动区外），与数据行同一套列宽
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (i, h) in heads.iter().enumerate() {
            let arrow = if col == i { if asc { "▲" } else { "▼" } } else { "" };
            let (crect, hr) = ui.allocate_exact_size(egui::vec2(ws[i], 17.0), Sense::click());
            let mut hc = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(crect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            hc.set_clip_rect(crect);
            hc.style_mut().interaction.selectable_labels = false;
            hc.add(egui::Label::new(RichText::new(format!("{h}{arrow}")).strong().small()).truncate());
            if hr.clicked() {
                if col == i {
                    tab.conn_sort_asc = !asc;
                } else {
                    tab.conn_sort_col = i;
                    tab.conn_sort_asc = matches!(i, 0 | 1 | 2);
                }
            }
        }
    });
    ui.separator();
    let head_used = ui.cursor().top() - top;

    egui::ScrollArea::vertical()
        .id_salt("conn_detail_scroll")
        .max_height((height - head_used).max(40.0))
        .auto_shrink([false, false])
        .show(ui, |ui| {
        if items.is_empty() {
            ui.label(RichText::new("该行暂无已建立连接").small().color(Color32::GRAY));
            return;
        }
        for (c, loc) in &items {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                cell(ui, ws[0], 17.0, loc, false, Color32::from_rgb(0xd4, 0xd4, 0xd4));
                cell(ui, ws[1], 17.0, &c.peer_ip, true, Color32::from_rgb(0xd4, 0xd4, 0xd4));
                cell(ui, ws[2], 17.0, &format!("{}", c.peer_port), true, Color32::from_rgb(0xd4, 0xd4, 0xd4));
                cell(ui, ws[3], 17.0, &rate_cell(c.tx_rate), true, Color32::from_rgb(0xe5, 0xc0, 0x7b));
                cell(ui, ws[4], 17.0, &rate_cell(c.rx_rate), true, Color32::from_rgb(0x23, 0xd1, 0x8b));
            });
        }
    });
}

/// 速率单元格：0 显示 "0"，其余带单位
fn rate_cell(bps: f64) -> String {
    if bps < 1.0 {
        "0".into()
    } else {
        crate::sftp::human_size(bps as u64)
    }
}

/// 网络接口明细
fn show_interfaces(ui: &mut Ui, snap: &MonitorSnapshot, list_h: f32) {
    if snap.interfaces.is_empty() {
        ui.label("等待网卡数据…");
        return;
    }
    egui::ScrollArea::vertical().id_salt("net_scroll").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        for i in &snap.interfaces {
            egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(7, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&i.name).strong());
                        if !i.addr.is_empty() {
                            ui.label(RichText::new(&i.addr).small().color(Color32::GRAY));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("↓ {}", human_rate(i.rx_rate))).small().color(Color32::from_rgb(0x23, 0xd1, 0x8b)));
                        ui.label(RichText::new(format!("↑ {}", human_rate(i.tx_rate))).small().color(Color32::from_rgb(0xe5, 0xc0, 0x7b)));
                    });
                    ui.label(RichText::new(format!(
                        "累计 ↓{} ↑{}",
                        crate::sftp::human_size(i.rx_total), crate::sftp::human_size(i.tx_total),
                    )).small().color(Color32::GRAY));
                    ui.label(RichText::new(format!("包 {} / {}", i.rx_packets, i.tx_packets)).small().color(Color32::GRAY));
                    if i.rx_errors + i.tx_errors + i.rx_dropped + i.tx_dropped > 0 {
                        ui.label(RichText::new(format!(
                            "错误 {}/{}  丢弃 {}/{}", i.rx_errors, i.tx_errors, i.rx_dropped, i.tx_dropped
                        )).small().color(Color32::from_rgb(0xe5, 0xc0, 0x7b)));
                    }
                });
            ui.add_space(3.0);
        }
    });
}

/// 进程详情窗口
/// 进程详情窗口。
///
/// 必须由 `App::render_dialogs` 对所有标签页调用，**不能**放在 `monitor_panel::show` 里：
/// 面板只为「当前活动标签」渲染，一旦切走标签、或关掉监控栏（F3），
/// 弹窗就会跟着消失，切回来才出现（用户反馈的「只有切换到标签才显示」）。
pub fn show_proc_detail(ctx: &egui::Context, tab: &mut Tab) {
    let Some(detail) = &mut tab.proc_detail else { return };
    if let Some(rx) = &detail.rx {
        if let Ok(r) = rx.try_recv() {
            detail.loading = false;
            match r {
                Ok(text) => detail.text = text,
                Err(e) => detail.error = Some(format!("{e:#}")),
            }
            detail.rx = None;
        }
    }

    let pid = detail.pid;
    let mut open = true;
    let mut close = false;
    egui::Window::new(format!("进程详情 PID {pid}"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut open)
        .resizable(true)
        .default_size([640.0, 480.0])
        .show(ctx, |ui| {
            ui.label(RichText::new(format!("{}  (用户 {})", truncate(&detail.command, 80), detail.user)).strong());
            ui.separator();
            if detail.loading {
                ui.horizontal(|ui| { ui.spinner(); ui.label("采集详情中…"); });
            } else if let Some(e) = &detail.error {
                ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), e);
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut detail.text.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(22),
                    );
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("复制").clicked() {
                    ctx.copy_text(detail.text.clone());
                }
                if ui.button("关闭").clicked() {
                    close = true;
                }
            });
        });
    if !open || close {
        tab.proc_detail = None;
    }
}

/// 温度摘要：按 CPU / GPU / 磁盘 / 其他 显示最高温度，悬停查看各传感器明细
fn show_temperatures(ui: &mut Ui, temps: &[crate::monitor::TempSensor]) {
    use crate::monitor::TempKind;
    if temps.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("温度").small().color(Color32::GRAY));
        for kind in [TempKind::Cpu, TempKind::Gpu, TempKind::Disk, TempKind::Other] {
            let items: Vec<&crate::monitor::TempSensor> =
                temps.iter().filter(|t| t.kind == kind).collect();
            if items.is_empty() {
                continue;
            }
            let hottest = items
                .iter()
                .max_by(|a, b| a.temp.partial_cmp(&b.temp).unwrap_or(std::cmp::Ordering::Equal))
                .unwrap();
            let label = match kind {
                TempKind::Cpu => "CPU",
                TempKind::Gpu => "GPU",
                TempKind::Disk => "磁盘",
                TempKind::Other => "其他",
            };
            let text = format!("{label} {:.1}°C", hottest.temp);
            let details = items
                .iter()
                .map(|t| format!("{}: {:.1}°C", t.name, t.temp))
                .collect::<Vec<_>>()
                .join("\n");
            ui.label(RichText::new(text).small().color(temp_color(hottest.temp)))
                .on_hover_text(details);
        }
    });
}

fn temp_color(temp: f64) -> Color32 {
    if temp >= 80.0 {
        Color32::from_rgb(0xf1, 0x4c, 0x4c)
    } else if temp >= 65.0 {
        Color32::from_rgb(0xe5, 0xc0, 0x7b)
    } else {
        Color32::from_rgb(0x23, 0xd1, 0x8b)
    }
}

fn stat_card(ui: &mut Ui, label: &str, value: &str, color: Color32, width: f32) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(5, 3))
        .show(ui, |ui| {
            ui.set_min_width(width - 10.0);
            ui.set_max_width(width - 10.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(label).small().color(Color32::GRAY));
                ui.label(RichText::new(value).strong().color(color).size(13.0));
            });
        });
}

fn pct_color(pct: f64) -> Color32 {
    if pct >= 90.0 {
        Color32::from_rgb(0xf1, 0x4c, 0x4c)
    } else if pct >= 70.0 {
        Color32::from_rgb(0xe5, 0xc0, 0x7b)
    } else {
        Color32::from_rgb(0x23, 0xd1, 0x8b)
    }
}

fn human_rate(bps: f64) -> String {
    format!("{}/s", crate::sftp::human_size(bps as u64))
}

fn human_uptime(secs: f64) -> String {
    let s = secs as u64;
    let days = s / 86400;
    let hours = (s % 86400) / 3600;
    let mins = (s % 3600) / 60;
    if days > 0 {
        format!("{days}天{hours}时")
    } else if hours > 0 {
        format!("{hours}时{mins}分")
    } else {
        format!("{mins}分")
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        s.chars().take(n).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}
