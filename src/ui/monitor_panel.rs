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
            hostname: c.history.hostname.clone(),
            os: c.history.os.clone(),
            kernel: c.history.kernel.clone(),
            cpu_model: c.history.cpu_model.clone(),
            cores: c.history.cpu_cores_count,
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
    if !snap.hostname.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&snap.hostname).strong());
            if !snap.os.is_empty() {
                ui.label(RichText::new(&snap.os).small().color(Color32::GRAY));
            }
        });
    }
    if !snap.kernel.is_empty() {
        ui.label(RichText::new(format!("内核 {}", snap.kernel)).small().color(Color32::GRAY));
    }
    if !snap.cpu_model.is_empty() {
        ui.label(RichText::new(format!("{} ({} 核)", snap.cpu_model, snap.cores)).small().color(Color32::GRAY));
    }
    ui.separator();

    let latest = snap.samples.last().cloned().unwrap_or_default();

    // ── 概览：按栏宽自适应列数，避免窄栏挤压
    let avail = ui.available_width();
    let per_row = if avail >= 380.0 { 4 } else if avail >= 260.0 { 3 } else { 2 };
    let cards: [(&str, String, Color32); 8] = [
        ("CPU", format!("{:.1}%", latest.cpu), pct_color(latest.cpu)),
        ("内存", format!("{:.1}%", latest.mem), pct_color(latest.mem)),
        ("负载", format!("{:.2}", latest.load1), Color32::from_rgb(0x3b, 0x8e, 0xea)),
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
        ui.label(RichText::new(format!(
            "TCP {}  ·  运行 {}", latest.tcp_count, human_uptime(latest.uptime)
        )).small().color(Color32::GRAY));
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
        ui.selectable_value(&mut tab.monitor_tab, 0, "进程");
        ui.selectable_value(&mut tab.monitor_tab, 1, "磁盘");
        ui.selectable_value(&mut tab.monitor_tab, 2, "网络");
    });
    ui.add_space(2.0);

    let list_h = (ui.available_height() - 34.0).max(140.0);
    match tab.monitor_tab {
        0 => show_processes(ui, tab, &snap, list_h),
        1 => show_disks(ui, &snap, list_h),
        _ => show_interfaces(ui, &snap, list_h),
    }

    show_proc_detail(ui, tab);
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

    egui::ScrollArea::both().id_salt("proc_scroll").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("proc_grid").num_columns(6).striped(true).spacing([8.0, 2.0]).show(ui, |ui| {
            for (i, h) in ["PID", "用户", "CPU%", "内存%", "RSS", "命令"].iter().enumerate() {
                let arrow = if tab.proc_sort_col == i { if asc { " ▲" } else { " ▼" } } else { "" };
                let lbl = egui::Label::new(RichText::new(format!("{h}{arrow}")).strong().small()).sense(Sense::click());
                if ui.add(lbl).clicked() {
                    if tab.proc_sort_col == i {
                        tab.proc_sort_asc = !tab.proc_sort_asc;
                    } else {
                        tab.proc_sort_col = i;
                        tab.proc_sort_asc = matches!(i, 1 | 5);
                    }
                }
            }
            ui.end_row();

            for p in procs.iter().take(60) {
                ui.label(RichText::new(format!("{}", p.pid)).monospace().small());
                ui.label(RichText::new(&p.user).small());
                ui.label(RichText::new(format!("{:.1}", p.cpu)).monospace().small().color(pct_color(p.cpu)));
                ui.label(RichText::new(format!("{:.1}", p.mem)).monospace().small());
                ui.label(RichText::new(crate::sftp::human_size(p.rss)).monospace().small());
                let resp = ui.add(
                    egui::Label::new(RichText::new(truncate(&p.command, 40)).monospace().small()).sense(Sense::click()),
                );
                let resp = resp.on_hover_text(format!("{}\n双击查看详情", p.command));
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
        let rx = if let (TabKind::Ssh { session, .. }, Some(rt)) = (&tab.kind, &tab.async_runtime) {
            let (tx, rx) = std::sync::mpsc::channel();
            let sess = session.clone();
            rt.spawn(async move {
                let r = crate::monitor::collect_process_detail(&sess, pid).await;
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

/// 网络接口明细（对齐 Java 版网络监控）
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
fn show_proc_detail(ui: &mut Ui, tab: &mut Tab) {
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

    let ctx = ui.ctx().clone();
    let pid = detail.pid;
    let mut open = true;
    let mut close = false;
    egui::Window::new(format!("进程详情 PID {pid}"))
        .open(&mut open)
        .resizable(true)
        .default_size([640.0, 480.0])
        .show(&ctx, |ui| {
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
