//! 服务器监控面板 UI：曲线图 + 进程/磁盘列表。

use crate::monitor::MonitorSample;
use crate::ui::tab::{Tab, TabKind};
use egui::{Color32, RichText, Ui};
use egui_plot::{Line, Plot, PlotPoints};

pub fn show(ui: &mut Ui, tab: &mut Tab) {
    let collector = match &tab.kind {
        TabKind::Ssh { monitor: Some(m), .. } => m.clone(),
        _ => {
            ui.label("监控未启动（连接成功后自动开始）");
            return;
        }
    };

    // 尝试非阻塞获取快照
    let snapshot = collector.try_lock().ok().map(|c| MonitorSnapshot {
        samples: c.history.samples.iter().cloned().collect(),
        processes: c.history.processes.clone(),
        disks: c.history.disks.clone(),
        hostname: c.history.hostname.clone(),
        os: c.history.os.clone(),
        kernel: c.history.kernel.clone(),
        cpu_model: c.history.cpu_model.clone(),
        cores: c.history.cpu_cores_count,
        error: c.history.last_error.clone(),
    });

    let Some(snap) = snapshot else {
        ui.spinner();
        ui.label("采集数据中…");
        return;
    };

    if let Some(e) = &snap.error {
        ui.colored_label(Color32::from_rgb(0xf1, 0x4c, 0x4c), format!("采集错误: {e}"));
    }

    // 系统信息
    ui.horizontal_wrapped(|ui| {
        if !snap.hostname.is_empty() {
            ui.label(RichText::new(&snap.hostname).strong());
        }
        if !snap.os.is_empty() {
            ui.label(RichText::new(&snap.os).small().color(Color32::GRAY));
        }
        if !snap.kernel.is_empty() {
            ui.label(RichText::new(format!("内核 {}", snap.kernel)).small().color(Color32::GRAY));
        }
    });
    if !snap.cpu_model.is_empty() {
        ui.label(RichText::new(format!("{} ({} 核)", snap.cpu_model, snap.cores)).small().color(Color32::GRAY));
    }
    ui.separator();

    let latest = snap.samples.last().cloned().unwrap_or_default();

    // 概览卡片
    ui.horizontal(|ui| {
        stat_card(ui, "CPU", &format!("{:.1}%", latest.cpu), pct_color(latest.cpu));
        stat_card(ui, "内存", &format!("{:.1}%", latest.mem), pct_color(latest.mem));
        stat_card(ui, "负载", &format!("{:.2}", latest.load1), Color32::from_rgb(0x3b, 0x8e, 0xea));
        stat_card(ui, "进程", &format!("{}", latest.proc_count), Color32::from_rgb(0x3b, 0x8e, 0xea));
    });
    ui.horizontal(|ui| {
        stat_card(ui, "↓ 下行", &human_rate(latest.net_rx), Color32::from_rgb(0x23, 0xd1, 0x8b));
        stat_card(ui, "↑ 上行", &human_rate(latest.net_tx), Color32::from_rgb(0xe5, 0xc0, 0x7b));
        stat_card(ui, "磁盘读", &human_rate(latest.disk_read), Color32::from_rgb(0x3b, 0x8e, 0xea));
        stat_card(ui, "磁盘写", &human_rate(latest.disk_write), Color32::from_rgb(0xc6, 0x78, 0xdd));
    });
    if latest.mem_total > 0 {
        ui.label(RichText::new(format!(
            "内存: {} / {}   TCP 连接: {}   运行: {}",
            crate::sftp::human_size(latest.mem_used),
            crate::sftp::human_size(latest.mem_total),
            latest.tcp_count,
            human_uptime(latest.uptime),
        )).small().color(Color32::GRAY));
    }
    ui.separator();

    // 曲线图
    let plot_h = 90.0;
    if snap.samples.len() >= 2 {
        let t0 = snap.samples[0].time;
        let cpu_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.cpu]).collect();
        let mem_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.mem]).collect();
        Plot::new("cpu_mem_plot")
            .height(plot_h)
            .allow_zoom(false)
            .include_y(0.0)
            .include_y(100.0)
            .show(ui, |plot_ui| {
                plot_ui.line(Line::new("CPU %", cpu_pts).color(Color32::from_rgb(0x3b, 0x8e, 0xea)).width(1.5));
                plot_ui.line(Line::new("内存 %", mem_pts).color(Color32::from_rgb(0x23, 0xd1, 0x8b)).width(1.5));
            });

        let rx_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.net_rx]).collect();
        let tx_pts: PlotPoints = snap.samples.iter().map(|s| [s.time - t0, s.net_tx]).collect();
        Plot::new("net_plot")
            .height(plot_h)
            .allow_zoom(false)
            .include_y(0.0)
            .show(ui, |plot_ui| {
                plot_ui.line(Line::new("下行 B/s", rx_pts).color(Color32::from_rgb(0x23, 0xd1, 0x8b)).width(1.5));
                plot_ui.line(Line::new("上行 B/s", tx_pts).color(Color32::from_rgb(0xe5, 0xc0, 0x7b)).width(1.5));
            });
    } else {
        ui.label("等待采样数据…");
    }

    ui.separator();

    // 进程 / 磁盘 切换
    ui.horizontal(|ui| {
        ui.selectable_value(&mut tab.monitor_tab, 0, "进程 Top");
        ui.selectable_value(&mut tab.monitor_tab, 1, "磁盘分区");
    });

    if tab.monitor_tab == 0 {
        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
            egui::Grid::new("proc_grid").num_columns(6).striped(true).show(ui, |ui| {
                ui.label(RichText::new("PID").strong());
                ui.label(RichText::new("用户").strong());
                ui.label(RichText::new("CPU%").strong());
                ui.label(RichText::new("内存%").strong());
                ui.label(RichText::new("RSS").strong());
                ui.label(RichText::new("命令").strong());
                ui.end_row();
                for p in snap.processes.iter().take(30) {
                    ui.label(RichText::new(format!("{}", p.pid)).monospace().small());
                    ui.label(RichText::new(&p.user).small());
                    ui.label(RichText::new(format!("{:.1}", p.cpu)).monospace().small().color(pct_color(p.cpu)));
                    ui.label(RichText::new(format!("{:.1}", p.mem)).monospace().small());
                    ui.label(RichText::new(crate::sftp::human_size(p.rss)).monospace().small());
                    ui.label(RichText::new(truncate(&p.command, 40)).monospace().small());
                    ui.end_row();
                }
            });
        });
        // kill 进程
        ui.horizontal(|ui| {
            ui.label("结束进程 PID:");
            ui.add(egui::TextEdit::singleline(&mut tab.kill_pid).desired_width(80.0));
            if ui.button("kill -9").clicked() {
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
    } else {
        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
            egui::Grid::new("disk_grid").num_columns(5).striped(true).show(ui, |ui| {
                ui.label(RichText::new("文件系统").strong());
                ui.label(RichText::new("挂载点").strong());
                ui.label(RichText::new("容量").strong());
                ui.label(RichText::new("已用").strong());
                ui.label(RichText::new("使用率").strong());
                ui.end_row();
                for d in &snap.disks {
                    ui.label(RichText::new(truncate(&d.filesystem, 20)).monospace().small());
                    ui.label(RichText::new(&d.mount).monospace().small());
                    ui.label(RichText::new(crate::sftp::human_size(d.total)).monospace().small());
                    ui.label(RichText::new(crate::sftp::human_size(d.used)).monospace().small());
                    ui.add(egui::ProgressBar::new(d.percent as f32 / 100.0).desired_width(80.0).text(format!("{:.0}%", d.percent)));
                    ui.end_row();
                }
            });
        });
    }
}

struct MonitorSnapshot {
    samples: Vec<MonitorSample>,
    processes: Vec<crate::monitor::ProcessInfo>,
    disks: Vec<crate::monitor::DiskInfo>,
    hostname: String,
    os: String,
    kernel: String,
    cpu_model: String,
    cores: usize,
    error: Option<String>,
}

fn stat_card(ui: &mut Ui, label: &str, value: &str, color: Color32) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(label).small().color(Color32::GRAY));
                ui.label(RichText::new(value).strong().color(color).size(15.0));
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
