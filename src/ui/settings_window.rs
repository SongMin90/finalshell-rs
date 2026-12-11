//! 全局设置窗口。

use crate::config::{AppTheme, CursorStyle, Settings};

pub fn show(ctx: &egui::Context, settings: &mut Settings, open: &mut bool, changed: &mut bool) {
    let mut save = false;
    egui::Window::new("设置")
        .open(open)
        .collapsible(false)
        .resizable(true)
        .default_width(480.0)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
                ui.heading("外观");
                egui::Grid::new("set_appearance").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("主题:");
                    ui.horizontal(|ui| {
                        if ui.selectable_value(&mut settings.theme, AppTheme::Dark, "深色").changed() { *changed = true; }
                        if ui.selectable_value(&mut settings.theme, AppTheme::Light, "浅色").changed() { *changed = true; }
                    });
                    ui.end_row();

                    ui.label("终端配色:");
                    egui::ComboBox::from_id_salt("set_scheme")
                        .selected_text(&settings.color_scheme)
                        .show_ui(ui, |ui| {
                            for s in crate::term::colors::all() {
                                if ui.selectable_value(&mut settings.color_scheme, s.name.to_string(), s.name).changed() {
                                    *changed = true;
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("终端字号:");
                    if ui.add(egui::Slider::new(&mut settings.term_font_size, 8.0..=32.0)).changed() { *changed = true; }
                    ui.end_row();

                    ui.label("界面字号:");
                    if ui.add(egui::Slider::new(&mut settings.ui_font_size, 10.0..=24.0)).changed() { *changed = true; }
                    ui.end_row();

                    ui.label("等宽字体:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut settings.mono_font_path).desired_width(220.0).hint_text("自动"));
                        if ui.button("…").clicked() {
                            if let Some(f) = rfd::FileDialog::new().add_filter("字体", &["ttf", "otf", "ttc"]).pick_file() {
                                settings.mono_font_path = f.to_string_lossy().into_owned();
                                *changed = true;
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("中文字体:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut settings.cjk_font_path).desired_width(220.0).hint_text("自动"));
                        if ui.button("…").clicked() {
                            if let Some(f) = rfd::FileDialog::new().add_filter("字体", &["ttf", "otf", "ttc"]).pick_file() {
                                settings.cjk_font_path = f.to_string_lossy().into_owned();
                                *changed = true;
                            }
                        }
                    });
                    ui.end_row();
                });

                ui.separator();
                ui.heading("终端");
                egui::Grid::new("set_term").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("回滚行数:");
                    if ui.add(egui::DragValue::new(&mut settings.scrollback).range(100..=1000000).speed(100)).changed() { *changed = true; }
                    ui.end_row();

                    ui.label("光标样式:");
                    egui::ComboBox::from_id_salt("set_cursor")
                        .selected_text(match settings.cursor_style {
                            CursorStyle::Block => "块状",
                            CursorStyle::Underline => "下划线",
                            CursorStyle::Bar => "竖线",
                        })
                        .show_ui(ui, |ui| {
                            if ui.selectable_value(&mut settings.cursor_style, CursorStyle::Block, "块状").changed() { *changed = true; }
                            if ui.selectable_value(&mut settings.cursor_style, CursorStyle::Underline, "下划线").changed() { *changed = true; }
                            if ui.selectable_value(&mut settings.cursor_style, CursorStyle::Bar, "竖线").changed() { *changed = true; }
                        });
                    ui.end_row();
                });
                if ui.checkbox(&mut settings.cursor_blink, "光标闪烁").changed() { *changed = true; }
                if ui.checkbox(&mut settings.copy_on_select, "选中即复制").changed() { *changed = true; }
                if ui.checkbox(&mut settings.right_click_paste, "右键粘贴").changed() { *changed = true; }
                if ui.checkbox(&mut settings.audible_bell, "响铃提示").changed() { *changed = true; }

                ui.separator();
                ui.heading("连接");
                egui::Grid::new("set_conn").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("保活间隔(秒):");
                    if ui.add(egui::DragValue::new(&mut settings.keepalive_secs).range(0..=3600)).changed() { *changed = true; }
                    ui.end_row();

                    ui.label("监控间隔(秒):");
                    if ui.add(egui::DragValue::new(&mut settings.monitor_interval_secs).range(1..=60)).changed() { *changed = true; }
                    ui.end_row();

                    ui.label("监控采样点数:");
                    if ui.add(egui::DragValue::new(&mut settings.monitor_history).range(30..=1000)).changed() { *changed = true; }
                    ui.end_row();
                });
                if ui.checkbox(&mut settings.auto_reconnect, "断线自动重连").changed() { *changed = true; }
                if ui.checkbox(&mut settings.log_enabled_default, "默认记录会话日志").changed() { *changed = true; }

                ui.separator();
                ui.heading("文件传输");
                if ui.checkbox(&mut settings.sftp_show_hidden, "显示隐藏文件").changed() { *changed = true; }
                ui.horizontal(|ui| {
                    ui.label("下载目录:");
                    ui.add(egui::TextEdit::singleline(&mut settings.download_dir).desired_width(250.0).hint_text("系统下载目录"));
                    if ui.button("…").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            settings.download_dir = d.to_string_lossy().into_owned();
                            *changed = true;
                        }
                    }
                });

                ui.separator();
                ui.heading("界面");
                if ui.checkbox(&mut settings.show_sidebar, "显示侧边栏").changed() { *changed = true; }
                if ui.checkbox(&mut settings.show_statusbar, "显示状态栏").changed() { *changed = true; }
                if ui.checkbox(&mut settings.confirm_close, "关闭标签页时确认").changed() { *changed = true; }
                if ui.checkbox(&mut settings.confirm_delete, "删除文件时确认").changed() { *changed = true; }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("⎙ 保存设置").clicked() {
                        save = true;
                    }
                    ui.label("字体修改需重启生效");
                });
            });
        });
    if save {
        *changed = true;
        *open = false;
    }
}
